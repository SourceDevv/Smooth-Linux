//! To dos and calendar entries, in one small text file of our own.
use crate::date::Date;
use std::path::{Path, PathBuf};
use std::{fs, io};

const HEADER: &str = "smooth-linux 1";

#[derive(Clone, Debug, PartialEq)]
pub struct Todo {
    pub done: bool,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub day: Date,
    /// Minutes after midnight.
    pub at: Option<u32>,
    pub title: String,
}

#[derive(Debug, Default, PartialEq)]
pub struct Data {
    pub todos: Vec<Todo>,
    pub events: Vec<Event>,
}

#[derive(Debug, Default)]
pub struct Store {
    pub data: Data,
    /// The file held something not understood; it is copied aside before it is replaced.
    damaged: bool,
    /// The file as last read or written, to notice a change made by someone else.
    seen: Option<Vec<u8>>,
    /// The file is there but cannot be read, so it is never replaced.
    pub locked: bool,
    path: PathBuf,
}

/// `XDG_DATA_HOME/smooth-linux/home.txt`, or under `~/.local/share`.
pub fn path() -> Option<PathBuf> {
    let set = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
    let base = set.or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share")))?;
    Some(base.join("smooth-linux/home.txt"))
}

fn parse(text: &str) -> (Data, bool) {
    let mut data = Data::default();
    let mut lines = text.lines();
    let mut clean = lines.next().is_none_or(|l| l == HEADER);
    for line in lines {
        let fields: Vec<&str> = line.splitn(4, '\t').collect();
        match fields[..] {
            ["todo", done @ ("0" | "1"), text] => data.todos.push(Todo { done: done == "1", text: text.to_string() }),
            ["event", day, at, title] => match (Date::parse(day), at.parse::<u32>().ok().filter(|&m| m < 24 * 60)) {
                (Some(day), minutes) if minutes.is_some() || at == "-" => data.events.push(Event { day, at: minutes, title: title.to_string() }),
                _ => clean = false,
            },
            [""] => {}
            _ => clean = false,
        }
    }
    (data, clean)
}

fn text(data: &Data) -> String {
    // A line holds one entry, so nothing in it may break the line.
    let flat = |s: &str| s.replace(['\t', '\n', '\r'], " ");
    let todos = data.todos.iter().map(|t| format!("todo\t{}\t{}\n", u8::from(t.done), flat(&t.text)));
    let events = data.events.iter().map(|e| {
        let at = e.at.map_or("-".to_string(), |m| m.to_string());
        format!("event\t{}\t{at}\t{}\n", e.day.key(), flat(&e.title))
    });
    std::iter::once(format!("{HEADER}\n")).chain(todos).chain(events).collect()
}

impl Store {
    pub fn load(path: &Path) -> Store {
        let path = path.to_path_buf();
        match fs::read(&path) {
            Ok(bytes) => {
                let (data, clean) = parse(&String::from_utf8_lossy(&bytes));
                let clean = clean && std::str::from_utf8(&bytes).is_ok();
                Store { data, damaged: !clean, seen: Some(bytes), locked: false, path }
            }
            Err(e) => Store { locked: e.kind() != io::ErrorKind::NotFound, path, ..Default::default() },
        }
    }

    /// Replace the file in one step.
    pub fn save(&mut self) -> io::Result<()> {
        if self.locked {
            return Err(io::Error::other("the file could not be read, so it is not replaced"));
        }
        if let Some(dir) = self.path.parent() {
            fs::create_dir_all(dir)?;
        }
        let on_disk = match fs::read(&self.path) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        // Damaged, or changed since we saw it: whoever wrote it keeps a copy.
        if on_disk.is_some() && (self.damaged || on_disk != self.seen) {
            // A name not yet taken, so an earlier copy stays.
            let aside = (0..).map(|n| self.path.with_extension(format!("bak{n}"))).find(|p| !p.exists()).unwrap_or_default();
            fs::copy(&self.path, aside)?;
            self.damaged = false;
        }
        let text = text(&self.data).into_bytes();
        let temporary = self.path.with_extension("tmp");
        fs::write(&temporary, &text)?;
        fs::rename(temporary, &self.path)?;
        self.seen = Some(text);
        Ok(())
    }
}

impl Data {
    /// The indices of a day's entries, by time; those without one come last.
    pub fn on(&self, day: Date) -> Vec<usize> {
        let mut found: Vec<usize> = (0..self.events.len()).filter(|&i| self.events[i].day == day).collect();
        found.sort_by_key(|&i| self.events[i].at.unwrap_or(u32::MAX));
        found
    }
}

/// `13`, `13:00`, `13h30`, `3pm`, `3:30 p.m.` as minutes after midnight. A bare number only
/// counts when something else says it is a time (`sure`).
fn time(word: &str, sure: bool) -> Option<u32> {
    let word = word.trim_end_matches([',', ';']).to_lowercase().replace("a.m.", "am").replace("p.m.", "pm").replace('.', ":");
    let (word, pm) = match (word.strip_suffix("am"), word.strip_suffix("pm")) {
        (Some(w), _) => (w, Some(false)),
        (_, Some(w)) => (w, Some(true)),
        _ => (word.as_str(), None),
    };
    let (hour, minute, marked) = match word.split_once([':', 'h']) {
        Some((h, m)) => (h, if m.is_empty() { "00" } else { m }, true),
        None => (word, "00", false),
    };
    if minute.len() != 2 || hour.is_empty() || hour.len() > 2 || !(sure || marked || pm.is_some()) {
        return None;
    }
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit()).then(|| s.parse::<u32>().ok()).flatten();
    let (mut hour, minute) = (digits(hour)?, digits(minute)?);
    if let Some(pm) = pm {
        if !(1..=12).contains(&hour) {
            return None;
        }
        hour = hour % 12 + if pm { 12 } else { 0 };
    }
    (hour < 24 && minute < 60).then_some(hour * 60 + minute)
}

/// "lunch 13:00" is lunch at one. The first time found is taken out of the title, with an "at" or
/// "a las" before it.
pub fn quick_add(input: &str) -> (String, Option<u32>) {
    let mut words: Vec<&str> = input.split_whitespace().collect();
    let found = (0..words.len()).find_map(|i| {
        let after_at = i > 0 && ["at", "las", "la"].contains(&words[i - 1].to_lowercase().as_str());
        let suffix = words.get(i + 1).filter(|w| ["am", "pm", "a.m.", "p.m."].contains(&w.to_lowercase().as_str()));
        let joined = suffix.map_or_else(|| words[i].to_string(), |s| format!("{}{s}", words[i]));
        time(&joined, after_at || suffix.is_some()).map(|at| (i, 1 + usize::from(suffix.is_some()), at))
    });
    let Some((start, count, at)) = found else { return (words.join(" "), None) };
    words.drain(start..start + count);
    let mut start = start;
    while start > 0 && ["at", "a", "las", "la"].contains(&words[start - 1].to_lowercase().as_str()) {
        words.remove(start - 1);
        start -= 1;
    }
    (words.join(" "), Some(at))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launcher::pins::scratch;

    #[test]
    fn quick_add_finds_the_time() {
        let add = |s: &str| quick_add(s);
        assert_eq!(add("lunch 13:00"), ("lunch".into(), Some(13 * 60)));
        assert_eq!(add("3pm dentist"), ("dentist".into(), Some(15 * 60)));
        assert_eq!(add("call Ana at 9"), ("call Ana".into(), Some(9 * 60)));
        assert_eq!(add("reunión mañana a las 15h30"), ("reunión mañana".into(), Some(15 * 60 + 30)));
        assert_eq!(add("standup 9:15 a.m."), ("standup".into(), Some(9 * 60 + 15)));
        assert_eq!(add("cena 12 pm"), ("cena".into(), Some(12 * 60)));
        assert_eq!(add("buy 2 apples"), ("buy 2 apples".into(), None));
        assert_eq!(add("room 25:00"), ("room 25:00".into(), None));
    }

    #[test]
    fn stores_and_reads_back_and_never_loses_a_damaged_file() {
        let dir = scratch("store");
        let path = dir.join("smooth-linux/home.txt");
        let mut store = Store::load(&path);
        assert_eq!(store.data, Data::default());
        store.data.todos.push(Todo { done: true, text: "a\tb".into() });
        store.data.events.push(Event { day: Date::new(2026, 12, 28), at: None, title: "reunión mañana".into() });
        store.data.events.push(Event { day: Date::new(2026, 12, 28), at: Some(780), title: "lunch".into() });
        store.save().unwrap();
        let again = Store::load(&path);
        assert_eq!(again.data.todos, [Todo { done: true, text: "a b".into() }]);
        assert_eq!(again.data.events, store.data.events);
        assert_eq!(again.data.on(Date::new(2026, 12, 28)), [1, 0]);
        let damaged = "smooth-linux 1\ntodo\t0\tkept\nrubbish\n";
        fs::write(&path, damaged).unwrap();
        let mut store = Store::load(&path);
        assert_eq!(store.data.todos.len(), 1);
        store.save().unwrap();
        assert_eq!(fs::read_to_string(path.with_extension("bak0")).unwrap(), damaged);
        assert_eq!(fs::read_to_string(&path).unwrap(), "smooth-linux 1\ntodo\t0\tkept\n");
        // Changed by hand since it was read: the next save keeps a copy of that too.
        let edited = "smooth-linux 1\ntodo\t0\tby hand\n";
        fs::write(&path, edited).unwrap();
        store.save().unwrap();
        assert_eq!(fs::read_to_string(path.with_extension("bak1")).unwrap(), edited);
        store.save().unwrap();
        assert!(!path.with_extension("bak2").exists(), "our own writes are not outside changes");
        // A directory in its place cannot be read, and is left alone.
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        let mut store = Store::load(&path);
        assert!(store.locked && store.save().is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}

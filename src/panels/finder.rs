//! What Start shows and finds: the installed apps, the recent files, its own pins and the search
//! over all of them. No Wayland here.
use crate::launcher::apps::Catalog;
use crate::{panels::calc, launcher::exec, launcher::pinfile, launcher::pins, paint::theme};
use std::collections::{HashMap, HashSet};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use std::{env, fs, io, thread};

// ---- apps ----

/// An installed app, or a System Settings page.
pub struct Entry {
    /// The desktop file id, as in the pin `applications:<id>`.
    pub id: String,
    pub path: PathBuf,
    pub name: String,
    pub generic: String,
    pub keywords: Vec<String>,
    /// A name or a path, as the file says.
    pub icon: Option<String>,
    pub settings_page: bool,
    /// The extra actions of the file, such as a new private window.
    pub actions: Vec<Action>,
}

pub struct Action {
    pub name: String,
    pub run: Act,
}

/// What choosing something does.
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    Run { args: Vec<String>, dir: Option<PathBuf> },
    Copy(String),
}

impl Act {
    fn run<const N: usize>(args: [&str; N]) -> Act {
        Act::Run { args: args.map(str::to_string).to_vec(), dir: None }
    }

    /// The program to start; `None` for what is not one.
    pub fn command(&self) -> Option<Command> {
        let Act::Run { args, dir } = self else { return None };
        let (program, rest) = args.split_first()?;
        let mut command = Command::new(program);
        command.args(rest);
        if let Some(dir) = dir {
            command.current_dir(dir);
        }
        Some(command)
    }
}

/// Opening an app, as the pill does.
pub fn launch(path: &Path) -> Act {
    Act::run(["kioclient", "exec", &path.to_string_lossy()])
}

/// The locale of messages, such as `es_ES.UTF-8@euro`.
pub fn locale() -> String {
    ["LC_ALL", "LC_MESSAGES", "LANG"].iter().find_map(|n| env::var(n).ok().filter(|v| !v.is_empty())).unwrap_or_default()
}

/// The keys a localised value may have, best first.
fn localised(locale: &str) -> Vec<String> {
    let (rest, modifier) = locale.split_once('@').map_or((locale, None), |(a, b)| (a, Some(b)));
    let rest = rest.split('.').next().unwrap_or_default();
    let (lang, country) = rest.split_once('_').map_or((rest, None), |(a, b)| (a, Some(b)));
    if lang.is_empty() {
        return Vec::new();
    }
    let mut keys = Vec::new();
    if let (Some(c), Some(m)) = (country, modifier) {
        keys.push(format!("{lang}_{c}@{m}"));
    }
    keys.extend(country.map(|c| format!("{lang}_{c}")));
    keys.extend(modifier.map(|m| format!("{lang}@{m}")));
    keys.push(lang.to_string());
    keys
}

type Group<'a> = HashMap<&'a str, &'a str>;

fn groups(text: &str) -> HashMap<&str, Group<'_>> {
    let mut groups: HashMap<&str, Group> = HashMap::new();
    let mut group = "";
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            group = name;
        } else if let Some((key, value)) = line.split_once('=').filter(|_| !line.starts_with('#')) {
            groups.entry(group).or_default().entry(key.trim_end()).or_insert(value.trim_start());
        }
    }
    groups
}

fn list(value: &str) -> impl Iterator<Item = &str> {
    value.split(';').filter(|v| !v.is_empty())
}

fn can_run(program: &str) -> Option<PathBuf> {
    let runs = |p: &PathBuf| p.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    if program.contains('/') {
        return Some(PathBuf::from(program)).filter(runs);
    }
    env::split_paths(&env::var_os("PATH")?).map(|d| d.join(program)).find(runs)
}

fn entry(id: String, path: PathBuf, text: &str, keys: &[String], desktop: &str) -> Option<Entry> {
    let groups = groups(text);
    let main = groups.get("Desktop Entry")?;
    let value = |group: &Group, name: &str| group.get(name).copied().filter(|v| !v.is_empty()).map(str::to_string);
    let local = |group: &Group, name: &str| keys.iter().find_map(|k| value(group, &format!("{name}[{k}]"))).or_else(|| value(group, name));
    let get = |name: &str| value(main, name).unwrap_or_default();
    let is = |name: &str| get(name) == "true";
    let among = |name: &str| list(&get(name)).any(|d| desktop.split(':').any(|c| c == d));

    // System Settings modules are all NoDisplay: they are for search only.
    let settings_page = id.starts_with("kcm_");
    let platforms = get("X-KDE-OnlyShowOnQtPlatforms");
    if get("Type") != "Application"
        || is("Hidden")
        || is("NoDisplay") && !settings_page
        || !platforms.is_empty() && !list(&platforms).any(|p| p == "wayland")
        || !get("OnlyShowIn").is_empty() && !among("OnlyShowIn")
        || among("NotShowIn")
        || value(main, "TryExec").is_some_and(|p| can_run(&p).is_none())
    {
        return None;
    }
    let name = local(main, "Name")?;
    let icon = value(main, "Icon");
    let file = path.to_string_lossy();
    let fields = exec::Fields { name: &name, icon: icon.as_deref().unwrap_or_default(), file: &file };
    let dir = value(main, "Path").map(PathBuf::from);
    let actions = list(&get("Actions"))
        .filter_map(|a| {
            let group = groups.get(format!("Desktop Action {a}").as_str())?;
            let args = exec::parse(group.get("Exec")?, &fields)?;
            Some(Action { name: local(group, "Name")?, run: Act::Run { args, dir: dir.clone() } })
        })
        .collect();
    Some(Entry {
        generic: local(main, "GenericName").unwrap_or_default(),
        keywords: list(&local(main, "Keywords").unwrap_or_default()).map(str::to_string).collect(),
        id,
        path,
        name,
        icon,
        settings_page,
        actions,
    })
}

fn desktop_files(dir: &Path, prefix: &str, depth: u8, out: &mut Vec<(String, PathBuf)>) {
    let mut here: Vec<_> = fs::read_dir(dir).into_iter().flatten().flatten().collect();
    here.sort_by_key(|e| e.file_name());
    for e in here {
        let (path, name) = (e.path(), format!("{prefix}{}", e.file_name().to_string_lossy()));
        if path.is_dir() {
            // The limit is against links that lead back.
            if depth < 4 {
                desktop_files(&path, &format!("{name}-"), depth + 1, out);
            }
        } else if name.ends_with(".desktop") {
            out.push((name, path));
        }
    }
}

/// The apps and settings pages in the application directories, by name. For one id the first
/// directory wins, also when its file says not to show it. `desktop` is `XDG_CURRENT_DESKTOP`.
pub fn apps(dirs: &[PathBuf], locale: &str, desktop: &str) -> Vec<Entry> {
    let keys = localised(locale);
    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    for dir in dirs {
        let mut files = Vec::new();
        desktop_files(dir, "", 0, &mut files);
        for (id, path) in files {
            if seen.contains(&id) {
                continue;
            }
            let Ok(bytes) = fs::read(&path) else { continue };
            seen.insert(id.clone());
            entries.extend(entry(id, path, &String::from_utf8_lossy(&bytes), &keys, desktop));
        }
    }
    entries.sort_by_cached_key(|e| order(&e.name));
    entries
}

/// The apps of this session.
pub fn installed(catalog: &Catalog) -> Vec<Entry> {
    apps(catalog.applications(), &locale(), &env::var("XDG_CURRENT_DESKTOP").unwrap_or_default())
}

/// Digits and symbols first, then letters, case and accents ignored.
fn order(name: &str) -> (bool, String) {
    let plain = plain(name);
    (plain.starts_with(char::is_alphabetic), plain)
}

/// Where each letter begins in a list sorted as `apps` sorts it; `#` is for digits and symbols.
pub fn letters<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<(char, usize)> {
    let mut found: Vec<(char, usize)> = Vec::new();
    for (i, name) in names.into_iter().enumerate() {
        let first = plain(name).chars().next().filter(|c| c.is_alphabetic());
        let letter = first.and_then(|c| c.to_uppercase().next()).unwrap_or('#');
        if !found.iter().any(|f| f.0 == letter) {
            found.push((letter, i));
        }
    }
    found
}

// ---- recent files ----

pub struct Recent {
    pub name: String,
    pub path: PathBuf,
    /// Icon names to try, best first.
    pub icon: Vec<String>,
}

/// The list GTK and KDE keep of the files that were opened.
pub fn recent_file() -> Option<PathBuf> {
    let set = env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
    let data = set.or_else(|| Some(PathBuf::from(env::var_os("HOME")?).join(".local/share")))?;
    Some(data.join("recently-used.xbel"))
}

fn entities(s: &str) -> String {
    let mut parts = s.split('&');
    let mut out = parts.next().unwrap_or_default().to_string();
    for part in parts {
        let decoded = part.split_once(';').and_then(|(name, rest)| {
            let c = match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                _ => {
                    let number = name.strip_prefix('#')?;
                    let code = match number.strip_prefix('x') {
                        Some(hex) => u32::from_str_radix(hex, 16),
                        None => number.parse(),
                    };
                    char::from_u32(code.ok()?)?
                }
            };
            Some((c, rest))
        });
        match decoded {
            Some((c, rest)) => {
                out.push(c);
                out.push_str(rest);
            }
            None => {
                out.push('&');
                out.push_str(part);
            }
        }
    }
    out
}

fn attribute(tag: &str, name: &str) -> Option<String> {
    let (at, _) = tag.match_indices(name).find(|(i, _)| tag[..*i].ends_with(char::is_whitespace) && tag[i + name.len()..].starts_with('='))?;
    let value = &tag[at + name.len() + 1..];
    let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let (value, _) = value[1..].split_once(quote)?;
    Some(entities(value))
}

/// The newest `most` files of a `recently-used.xbel` that are still there.
pub fn recent(xbel: &str, most: usize) -> Vec<Recent> {
    // A scanner, not an XML parser: it takes what it needs and skips what is broken.
    let mut marks: Vec<(String, PathBuf, &str)> = xbel
        .split("<bookmark")
        .filter(|chunk| chunk.starts_with(char::is_whitespace))
        .filter_map(|chunk| {
            let (tag, body) = chunk.split_once('>')?;
            let href = attribute(tag, "href")?;
            let path = PathBuf::from(pins::percent_decode(href.strip_prefix("file://")?));
            // Both writers give UTC in one format, so the text sorts as the time does.
            let time = ["modified", "visited"].iter().filter_map(|n| attribute(tag, n)).max().unwrap_or_default();
            Some((time, path, body))
        })
        .collect();
    marks.sort_by(|a, b| b.0.cmp(&a.0));
    let mut seen = HashSet::new();
    marks
        .into_iter()
        .filter(|(_, path, _)| seen.insert(path.clone()) && path.is_file())
        .filter_map(|(_, path, body)| {
            let name = path.file_name()?.to_string_lossy().into_owned();
            let of = |tag: &str, key: &str| body.split_once(tag).and_then(|(_, rest)| attribute(rest.split('>').next()?, key));
            let mime = of("<mime:mime-type", "type").unwrap_or_default();
            let mut icon: Vec<String> = of("<bookmark:icon", "name").into_iter().collect();
            if let Some((kind, _)) = mime.split_once('/') {
                icon.extend([mime.replace('/', "-"), format!("{kind}-x-generic")]);
            }
            icon.push("text-x-generic".to_string());
            Some(Recent { name, path, icon })
        })
        .take(most)
        .collect()
}

// ---- Start's pins ----

/// Start's own list, beside the pill's `pins`.
pub fn start_pin_file(pins: &Path) -> PathBuf {
    pins.with_file_name("start-pins")
}

/// The entries Start shows: its own, or the pill's while it has none.
pub fn start_pins(file: &Path, bar: &[String]) -> Vec<String> {
    pinfile::shown(&pinfile::read(file), bar)
}

/// Pin the app of the .desktop file `desktop` to Start, or unpin it.
pub fn pin_to_start(catalog: &Catalog, file: &Path, bar: &[String], pin: bool, desktop: &Path) -> io::Result<()> {
    let entry = catalog.entry_for(desktop);
    let list = pinfile::change(&pinfile::read(file), bar, pin, &entry, desktop, |e| catalog.resolve(e));
    let list = list.ok_or_else(|| io::Error::other(format!("cannot read {}", file.display())))?;
    pinfile::write(file, &list)
}

// ---- matching ----
// Folding, word starts and the slip are ported from Smooth (crates/core/src/search.rs, by fursonek,
// GPL-3.0).

fn fold(c: char) -> char {
    match c.to_lowercase().next().unwrap_or(c) {
        'ą' | 'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' | 'ă' | 'ā' => 'a',
        'ć' | 'ç' | 'č' => 'c',
        'ď' | 'đ' => 'd',
        'ę' | 'é' | 'è' | 'ê' | 'ë' | 'ě' | 'ē' | 'ė' => 'e',
        'ğ' | 'ģ' => 'g',
        'í' | 'ì' | 'î' | 'ï' | 'ı' | 'ī' | 'į' => 'i',
        'ķ' => 'k',
        'ł' | 'ľ' | 'ĺ' | 'ļ' => 'l',
        'ń' | 'ñ' | 'ň' | 'ņ' => 'n',
        'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'ø' | 'ő' => 'o',
        'ř' | 'ŕ' => 'r',
        'ś' | 'š' | 'ș' | 'ş' => 's',
        'ť' | 'ț' | 'ţ' => 't',
        'ú' | 'ù' | 'û' | 'ü' | 'ů' | 'ű' | 'ū' | 'ų' => 'u',
        'ź' | 'ż' | 'ž' => 'z',
        'ý' | 'ÿ' => 'y',
        c => c,
    }
}

/// The letters of a text, without the accents that are characters of their own.
fn spelled(text: &str) -> Vec<char> {
    let mut out = Vec::with_capacity(text.len());
    for c in text.chars().filter(|c| !matches!(c, '\u{300}'..='\u{36f}')) {
        match c {
            'ß' | 'ẞ' => out.extend(['s', 's']),
            'æ' | 'Æ' => out.extend(['a', 'e']),
            'œ' | 'Œ' => out.extend(['o', 'e']),
            c => out.push(c),
        }
    }
    out
}

/// A text the way it is compared: small letters without accents.
fn plain(text: &str) -> String {
    spelled(text).into_iter().map(fold).collect()
}

struct Text {
    low: Vec<char>,
    /// Where the words begin.
    starts: Vec<usize>,
}

impl Text {
    fn new(text: &str) -> Text {
        let name = spelled(text);
        let low: Vec<char> = name.iter().map(|&c| fold(c)).collect();
        let starts = (0..low.len())
            .filter(|&i| low[i].is_alphanumeric())
            .filter(|&i| i == 0 || !low[i - 1].is_alphanumeric() || name[i].is_uppercase() && name[i - 1].is_lowercase() || low[i].is_ascii_digit() && !low[i - 1].is_ascii_digit())
            .collect();
        Text { low, starts }
    }

    fn begins_a_word(&self, q: &[char]) -> bool {
        self.starts.iter().any(|&i| self.low[i..].starts_with(q))
    }

    /// How `q` is in the name: at its start, at a word's, inside one, or as the initials.
    fn place(&self, q: &[char]) -> Option<u8> {
        if self.low.starts_with(q) {
            Some(0)
        } else if self.begins_a_word(q) {
            Some(1)
        } else if self.low.windows(q.len()).any(|w| w == q) {
            Some(2)
        } else {
            let initials: Vec<char> = self.starts.iter().map(|&i| self.low[i]).collect();
            (q.len() >= 2 && initials.starts_with(q)).then_some(3)
        }
    }

    /// The first letter has to be right, and short words are taken at their word.
    fn slipped(&self, q: &[char]) -> bool {
        q.len() >= 4 && self.starts.iter().any(|&i| self.low[i] == q[0] && slip(&q[1..], &self.low[i + 1..], true))
    }
}

/// Whether `q` begins `name` but for one slip, if there is one to `spare`: a wrong letter, one too
/// many, one left out, or two the wrong way round.
fn slip(q: &[char], name: &[char], spare: bool) -> bool {
    match (q, name) {
        ([], _) => true,
        ([_], []) => spare,
        (_, []) => false,
        ([a, q @ ..], [b, name @ ..]) if a == b => slip(q, name, spare),
        _ if !spare => false,
        _ => {
            slip(&q[1..], &name[1..], false)
                || slip(&q[1..], name, false)
                || slip(q, &name[1..], false)
                || q.len() > 1 && name.len() > 1 && q[0] == name[1] && q[1] == name[0] && slip(&q[2..], &name[2..], false)
        }
    }
}

/// How well `query` matches, lower is better; `None` when a word of it is nowhere. `others` are the
/// generic name and the keywords.
fn rank<'a>(query: &str, name: &str, others: impl Iterator<Item = &'a str>) -> Option<u8> {
    let name = Text::new(name);
    let words: Vec<Vec<char>> = plain(query).split_whitespace().map(|w| w.chars().collect()).collect();
    let whole: Vec<char> = plain(query.trim()).chars().collect();
    if words.is_empty() {
        return None;
    }
    if let Some(tier) = name.place(&whole) {
        return Some(tier);
    }
    let others: Vec<Text> = others.map(Text::new).collect();
    let mut worst = 0;
    for word in &words {
        let tier = name
            .place(word)
            .or_else(|| others.iter().any(|o| o.begins_a_word(word)).then_some(4))
            .or_else(|| name.slipped(word).then_some(5))?;
        worst = worst.max(tier);
    }
    Some(worst)
}

// ---- what was chosen before ----

/// How often each entry was chosen for the same letters, newest first.
#[derive(Default)]
pub struct Chosen(Vec<(String, String, u32)>);

const REMEMBERED: usize = 200;

/// `$XDG_STATE_HOME/smooth-linux/chosen`.
pub fn chosen_file() -> Option<PathBuf> {
    let set = env::var_os("XDG_STATE_HOME").map(PathBuf::from).filter(|p| p.is_absolute());
    let state = set.or_else(|| Some(PathBuf::from(env::var_os("HOME")?).join(".local/state")))?;
    Some(state.join("smooth-linux/chosen"))
}

fn letters_of(query: &str) -> String {
    plain(query).split_whitespace().collect::<Vec<_>>().join(" ").chars().take(40).collect()
}

impl Chosen {
    pub fn load(path: &Path) -> Chosen {
        // A broken byte costs its line, not all that was learnt.
        let text = String::from_utf8_lossy(&fs::read(path).unwrap_or_default()).into_owned();
        let line = |l: &str| {
            let mut parts = l.split('\t');
            let count = parts.next()?.parse().ok()?;
            Some((parts.next()?.to_string(), parts.next()?.to_string(), count))
        };
        Chosen(text.lines().filter_map(line).take(REMEMBERED).collect())
    }

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let lines: Vec<String> = self.0.iter().map(|(q, id, n)| format!("{n}\t{q}\t{id}")).collect();
        pinfile::write(path, &lines)
    }

    pub fn add(&mut self, query: &str, id: &str) {
        let query = letters_of(query);
        if query.is_empty() || id.contains(['\t', '\n']) {
            return;
        }
        let count = self.count(&query, id);
        self.0.retain(|(q, i, _)| (q.as_str(), i.as_str()) != (query.as_str(), id));
        self.0.insert(0, (query, id.to_string(), count.saturating_add(1)));
        self.0.truncate(REMEMBERED);
    }

    fn count(&self, query: &str, id: &str) -> u32 {
        let query = letters_of(query);
        self.0.iter().find(|(q, i, _)| *q == query && i == id).map_or(0, |c| c.2)
    }
}

// ---- results ----

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    App,
    Settings,
    File,
    Calculator,
    Web,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::App => "App",
            Kind::Settings => "Settings",
            Kind::File => "File",
            Kind::Calculator => "Calculator",
            Kind::Web => "Web",
        }
    }
}

pub struct Hit {
    pub kind: Kind,
    pub title: String,
    pub subtitle: String,
    /// Icon names or a path to try, best first.
    pub icon: Vec<String>,
    /// What Enter does.
    pub act: Act,
    /// The further actions of the result card.
    pub more: Vec<(String, Act)>,
    /// The .desktop file of an app or page, and the id `Chosen` remembers it by.
    pub entry: Option<(PathBuf, String)>,
}

/// What a search looks through.
pub struct Sources<'a> {
    pub entries: &'a [Entry],
    pub recent: &'a [Recent],
    /// What `Search` answered; `None` without it. The recent files are searched too.
    pub files: Option<&'a [PathBuf]>,
    pub chosen: &'a Chosen,
    /// The web search's place in [`ENGINES`].
    pub engine: usize,
}

const SHOWN: usize = 7;

/// The web searches to choose from, by name and what the words follow; the first is the default.
pub const ENGINES: [(&str, &str); 6] = [
    ("DuckDuckGo", "https://duckduckgo.com/?q="),
    ("Google", "https://www.google.com/search?q="),
    ("Bing", "https://www.bing.com/search?q="),
    ("Brave Search", "https://search.brave.com/search?q="),
    ("Startpage", "https://www.startpage.com/do/search?q="),
    ("Ecosia", "https://www.ecosia.org/search?q="),
];

fn app_hit(e: &Entry) -> Hit {
    let (kind, subtitle) = if e.settings_page { (Kind::Settings, "System Settings".to_string()) } else { (Kind::App, e.generic.clone()) };
    Hit {
        kind,
        title: e.name.clone(),
        subtitle,
        icon: e.icon.iter().cloned().collect(),
        act: launch(&e.path),
        more: e.actions.iter().map(|a| (a.name.clone(), a.run.clone())).collect(),
        entry: Some((e.path.clone(), e.id.clone())),
    }
}

fn file_hit(path: &Path, icon: Vec<String>) -> Hit {
    let text = |p: Option<&std::ffi::OsStr>| p.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let folder = path.parent().unwrap_or(Path::new("/"));
    let (file, dir) = (path.to_string_lossy(), folder.to_string_lossy());
    Hit {
        kind: Kind::File,
        title: text(path.file_name()),
        subtitle: dir.to_string(),
        icon,
        act: Act::run(["xdg-open", &file]),
        more: vec![("Open folder".to_string(), Act::run(["xdg-open", &dir])), ("Copy path".to_string(), Act::Copy(file.to_string()))],
        entry: None,
    }
}

fn encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// Always the last result. Nothing is sent anywhere before it is chosen.
fn web_hit(query: &str, engine: usize) -> Hit {
    let (name, prefix) = ENGINES.get(engine).copied().unwrap_or(ENGINES[0]);
    let url = format!("{prefix}{}", encode(query));
    Hit {
        kind: Kind::Web,
        title: query.to_string(),
        subtitle: format!("Search with {name}"),
        icon: vec!["internet-web-browser".to_string()],
        act: Act::run(["xdg-open", &url]),
        more: Vec::new(),
        entry: None,
    }
}

/// A sum first when there is one, then apps and settings pages, files and the web.
pub fn results(query: &str, sources: &Sources) -> Vec<Hit> {
    let query = query.trim();
    if query.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    if let Some(result) = calc::sum(query) {
        hits.push(Hit {
            kind: Kind::Calculator,
            title: result.clone(),
            subtitle: query.to_string(),
            icon: vec!["accessories-calculator".to_string()],
            act: Act::Copy(result),
            more: Vec::new(),
            entry: None,
        });
    }
    let mut found: Vec<(u8, u32, &Entry)> = sources
        .entries
        .iter()
        .filter_map(|e| {
            let others = std::iter::once(e.generic.as_str()).chain(e.keywords.iter().map(String::as_str));
            Some((rank(query, &e.name, others)?, sources.chosen.count(query, &e.id), e))
        })
        .collect();
    found.sort_by_cached_key(|(tier, count, e)| (*tier, u32::MAX - count, order(&e.name)));
    hits.extend(found.into_iter().take(SHOWN).map(|(_, _, e)| app_hit(e)));
    let files = sources.files.unwrap_or_default();
    hits.extend(files.iter().map(|path| file_hit(path, vec!["text-x-generic".to_string()])));
    // The index may not cover where a recent file is.
    let matching = sources.recent.iter().filter(|r| !files.contains(&r.path) && rank(query, &r.name, std::iter::empty()).is_some());
    hits.extend(matching.take(FILES).map(|r| file_hit(&r.path, r.icon.clone())));
    hits.truncate(SHOWN - 1);
    hits.push(web_hit(query, sources.engine));
    hits
}

// ---- files ----

const FILES: usize = 6;
const DEBOUNCE: Duration = Duration::from_millis(120);
const LIMIT: Duration = Duration::from_secs(2);

/// Files by name through `baloosearch6`, on a thread of its own.
pub struct Search {
    ask: Sender<String>,
    answers: Receiver<(String, Vec<PathBuf>)>,
    wake: OwnedFd,
    asked: String,
}

/// `baloosearch6`, when it is installed and indexing was not turned off.
fn baloo() -> Option<PathBuf> {
    let settings = theme::config_dir().map(|d| d.join("baloofilerc"));
    let off = settings.and_then(|p| pins::group_value(&p, "Basic Settings", "Indexing-Enabled")).is_some_and(|v| v == "false");
    (!off).then(|| can_run("baloosearch6")).flatten()
}

impl Search {
    /// `None` without a file index.
    pub fn new() -> Option<Search> {
        Search::with(baloo()?).map_err(|e| eprintln!("smooth-linux: no file search: {e}")).ok()
    }

    fn with(program: PathBuf) -> io::Result<Search> {
        let (wake, woken) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC | rustix::pipe::PipeFlags::NONBLOCK)?;
        let (ask, queries) = mpsc::channel();
        let (send, answers) = mpsc::channel();
        thread::Builder::new().name("files".to_string()).spawn(move || work(&program, &queries, &send, &woken))?;
        Ok(Search { ask, answers, wake, asked: String::new() })
    }

    /// Look for `query` instead of whatever was asked before; an empty one only stops.
    pub fn ask(&mut self, query: &str) {
        self.asked = query.trim().to_string();
        let _ = self.ask.send(self.asked.clone());
    }

    /// Readable when an answer is there.
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.wake.as_fd()
    }

    /// The files of the last query, once they are found.
    pub fn answer(&mut self) -> Option<Vec<PathBuf>> {
        let mut bytes = [0_u8; 64];
        while rustix::io::read(&self.wake, &mut bytes).is_ok_and(|n| n > 0) {}
        self.answers.try_iter().filter(|(query, _)| *query == self.asked).last().map(|(_, files)| files)
    }
}

/// Sleeps until asked; ends when the `Search` is gone.
fn work(program: &Path, queries: &Receiver<String>, answers: &Sender<(String, Vec<PathBuf>)>, woken: &OwnedFd) {
    let mut next = None;
    loop {
        let Some(mut query) = next.take().or_else(|| queries.recv().ok()) else { return };
        // Wait for the typing to stop.
        loop {
            match queries.recv_timeout(DEBOUNCE) {
                Ok(newer) => query = newer,
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        if query.is_empty() {
            continue;
        }
        let child = Command::new(program)
            // After `--` a query is never an option. It is one argument and no shell sees it.
            .args(["-l", &FILES.to_string(), "--", &by_name(&query)])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = child else { continue };
        let started = Instant::now();
        // A few paths fit in the pipe, so the child can end before they are read.
        let output = loop {
            if !matches!(child.try_wait(), Ok(None)) {
                break read(&mut child);
            }
            match queries.recv_timeout(Duration::from_millis(10)) {
                Ok(newer) => next = Some(newer),
                Err(RecvTimeoutError::Timeout) if started.elapsed() < LIMIT => continue,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    stop(&mut child);
                    return;
                }
            }
            stop(&mut child);
            break None;
        };
        if let Some(output) = output
            && answers.send((query, paths(&output))).is_ok()
        {
            let _ = rustix::io::write(woken, &[1]);
        }
    }
}

fn read(child: &mut Child) -> Option<String> {
    let mut out = Vec::new();
    io::Read::read_to_end(&mut child.stdout.take()?, &mut out).ok()?;
    Some(String::from_utf8_lossy(&out).into_owned())
}

fn stop(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Each word in the file's name, not in its contents.
fn by_name(query: &str) -> String {
    let words = query.split_whitespace().map(|w| w.replace('"', ""));
    words.filter(|w| !w.is_empty()).map(|w| format!("filename:\"{w}\"")).collect::<Vec<_>>().join(" ")
}

/// The files among the lines of the output, without its colours and its timing.
fn paths(output: &str) -> Vec<PathBuf> {
    let plain = |line: &str| {
        let mut parts = line.split('\x1b');
        let first = parts.next().unwrap_or_default().to_string();
        parts.fold(first, |all, part| all + part.split_once('m').map_or(part, |(_, rest)| rest))
    };
    output.lines().map(plain).filter(|l| l.starts_with('/')).map(PathBuf::from).filter(|p| p.is_file()).take(FILES).collect()
}

// ---- the user ----

/// The picture of the user, when there is one.
pub fn face(home: &Path, user: &str) -> Option<PathBuf> {
    let service = Path::new("/var/lib/AccountsService/icons").join(user);
    let service = (!user.is_empty() && !user.contains(['/', '.'])).then_some(service);
    [home.join(".face.icon"), home.join(".face")].into_iter().chain(service).find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launcher::pins::scratch;

    fn write(root: &Path, file: &str, text: &str) -> PathBuf {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    fn desktop(dir: &Path, file: &str, lines: &str) -> PathBuf {
        write(dir, file, &format!("[Desktop Entry]\nType=Application\n{lines}"))
    }

    fn made(name: &str, generic: &str, keywords: &str, settings_page: bool) -> Entry {
        Entry {
            id: format!("{name}.desktop"),
            path: format!("/a/{name}.desktop").into(),
            name: name.to_string(),
            generic: generic.to_string(),
            keywords: list(keywords).map(str::to_string).collect(),
            icon: None,
            settings_page,
            actions: Vec::new(),
        }
    }

    fn titles(query: &str, entries: &[Entry], chosen: &Chosen) -> Vec<String> {
        let hits = results(query, &Sources { entries, recent: &[], files: None, chosen, engine: 0 });
        hits.into_iter().filter(|h| h.kind != Kind::Web).map(|h| h.title).collect()
    }

    #[test]
    fn the_first_directory_wins_and_hidden_hides() {
        let root = scratch("finder-dirs");
        let (mine, system) = (root.join("mine"), root.join("system"));
        desktop(&mine, "a.desktop", "Name=Mine\n");
        desktop(&system, "a.desktop", "Name=System\n");
        desktop(&mine, "b.desktop", "Hidden=true\n");
        desktop(&system, "b.desktop", "Name=Gone\n");
        desktop(&system, "vendor/tool.desktop", "Name=Nested\n");
        let found = apps(&[mine, system], "", "KDE");
        assert_eq!(found.iter().map(|e| (e.id.as_str(), e.name.as_str())).collect::<Vec<_>>(), [("a.desktop", "Mine"), ("vendor-tool.desktop", "Nested")]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn shows_only_what_the_file_allows() {
        let dir = scratch("finder-allowed");
        for (name, lines) in [
            ("yes", ""),
            ("only-here", "OnlyShowIn=GNOME;KDE;\n"),
            ("can-run", "TryExec=sh\n"),
            ("hidden", "NoDisplay=true\n"),
            ("elsewhere", "OnlyShowIn=GNOME;\n"),
            ("not-here", "NotShowIn=KDE;\n"),
            ("cannot-run", "TryExec=/no/such/program\n"),
            ("kcm_page", "NoDisplay=true\n"),
            ("kcm_x11", "NoDisplay=true\nX-KDE-OnlyShowOnQtPlatforms=xcb;\n"),
        ] {
            desktop(&dir, &format!("{name}.desktop"), &format!("Name={name}\n{lines}"));
        }
        write(&dir, "link.desktop", "[Desktop Entry]\nType=Link\nName=link\n");
        write(&dir, "broken.desktop", "\u{0}[[[");
        let found = apps(std::slice::from_ref(&dir), "", "KDE");
        let names: Vec<_> = found.iter().map(|e| (e.name.as_str(), e.settings_page)).collect();
        assert_eq!(names, [("can-run", false), ("kcm_page", true), ("only-here", false), ("yes", false)]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn takes_the_texts_of_the_locale_in_the_specs_order() {
        assert_eq!(localised("sr_RS.UTF-8@latin"), ["sr_RS@latin", "sr_RS", "sr@latin", "sr"]);
        assert_eq!(localised("es_ES.UTF-8"), ["es_ES", "es"]);
        assert!(localised("").is_empty());
        let dir = scratch("finder-locale");
        desktop(
            &dir,
            "a.desktop",
            "Name=Editor\nName[es]=Redactor\nName[es_AR]=Otro\nGenericName=Text\nGenericName[es_ES]=Texto\nKeywords=a;b;\nKeywords[es]=uno;dos;\nActions=new;gone;\nPath=/tmp\n\n\
[Desktop Action new]\nName=New window\nName[es]=Ventana nueva\nExec=editor --new %U\n",
        );
        let found = apps(std::slice::from_ref(&dir), "es_ES.UTF-8", "");
        let e = &found[0];
        assert_eq!((e.name.as_str(), e.generic.as_str(), &e.keywords[..]), ("Redactor", "Texto", &["uno".to_string(), "dos".to_string()][..]));
        assert_eq!(e.actions.len(), 1, "an action without a group is skipped");
        assert_eq!(e.actions[0].name, "Ventana nueva");
        let command = e.actions[0].run.command().unwrap();
        assert_eq!((command.get_program().to_str(), command.get_args().collect::<Vec<_>>()), (Some("editor"), vec!["--new".as_ref()]));
        assert_eq!(command.get_current_dir(), Some(Path::new("/tmp")));
        assert_eq!(launch(&e.path), Act::run(["kioclient", "exec", e.path.to_str().unwrap()]));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sorts_and_indexes_by_letter_without_accents() {
        let mut names = ["beta", "Árbol", "3D View", "apple", "~tool", "Zed"];
        names.sort_by_cached_key(|n| order(n));
        assert_eq!(names, ["3D View", "~tool", "apple", "Árbol", "beta", "Zed"]);
        assert_eq!(letters(names), [('#', 0), ('A', 2), ('B', 4), ('Z', 5)]);
    }

    #[test]
    fn recent_files_newest_first_and_only_those_there() {
        let root = scratch("finder-recent");
        let old = write(&root, "old.txt", "");
        let new = write(&root, "a & b é.pdf", "");
        fs::create_dir_all(root.join("folder")).unwrap();
        let mark = |name: &str, modified: &str, visited: &str| {
            format!(
                "<bookmark href=\"file://{}/{name}\" added=\"2000\" modified=\"{modified}\" visited=\"{visited}\"><info><metadata>\
<mime:mime-type type=\"application/pdf\"/><bookmark:applications><bookmark:application name=\"x\" modified=\"9999\"/></bookmark:applications></metadata></info></bookmark>\n",
                root.display()
            )
        };
        let xbel = format!(
            "<?xml version=\"1.0\"?><xbel>{}{}{}{}{}<bookmark href=\"https://example.com/\" modified=\"2030\"></bookmark></xbel>",
            mark("old.txt", "2001", "2001"),
            mark("a%20&amp;%20b%20%C3%A9.pdf", "2000", "2005"),
            mark("gone.txt", "2009", "2009"),
            mark("folder", "2008", "2008"),
            mark("old.txt", "1999", "1999"),
        );
        let found = recent(&xbel, 10);
        assert_eq!(found.iter().map(|r| r.path.clone()).collect::<Vec<_>>(), [new, old]);
        assert_eq!(found[0].name, "a & b é.pdf");
        assert_eq!(found[0].icon, ["application-pdf", "application-x-generic", "text-x-generic"]);
        assert_eq!(recent(&xbel, 1).len(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_broken_recent_list_is_no_trouble() {
        for bad in ["", "<bookmark", "<bookmark >", "<bookmark href=>", "<bookmark href=\">", "<bookmark href='file://%zz%'>", "<bookmark href=\"file:///é&#xffffffff;&\">", "<bookmark éhref=é>"] {
            assert!(recent(bad, 5).is_empty(), "{bad}");
        }
        assert_eq!(entities("&lt;&#65;&#x42;&nope;&"), "<AB&nope;&");
    }

    #[test]
    fn start_has_the_pills_pins_until_its_own_change() {
        let root = scratch("finder-pins");
        let catalog = Catalog::new("").unwrap();
        let file = start_pin_file(&root.join("pins"));
        assert_eq!(file, root.join("start-pins"));
        let (a, b) = (desktop(&root, "a.desktop", ""), desktop(&root, "b.desktop", ""));
        let bar = vec![catalog.entry_for(&a)];
        assert_eq!(start_pins(&file, &bar), bar);
        pin_to_start(&catalog, &file, &bar, true, &b).unwrap();
        assert_eq!(start_pins(&file, &bar), [catalog.entry_for(&a), catalog.entry_for(&b)]);
        pin_to_start(&catalog, &file, &bar, false, &a).unwrap();
        assert_eq!(start_pins(&file, &bar), [catalog.entry_for(&b)]);
        assert!(!root.join("pins").exists(), "the pill's list is not touched");
        fs::write(&file, [0xff]).unwrap();
        assert!(pin_to_start(&catalog, &file, &bar, true, &a).is_err());
        assert_eq!(fs::read(&file).unwrap(), [0xff]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_better_place_in_the_name_comes_first() {
        let entries = [
            made("Zulu", "", "codex;", false),
            made("Visual Studio Code", "", "", false),
            made("Decoder", "", "", false),
            made("Codes", "", "", false),
            made("Very Small Cat", "", "", false),
        ];
        let none = Chosen::default();
        assert_eq!(titles("code", &entries, &none), ["Codes", "Visual Studio Code", "Decoder", "Zulu"]);
        assert_eq!(titles("vsc", &entries, &none), ["Very Small Cat", "Visual Studio Code"]);
        assert_eq!(titles("visual co", &entries, &none), ["Visual Studio Code"]);
        assert_eq!(titles("CÓDES", &entries, &none), ["Codes", "Visual Studio Code"], "one letter too many comes last");
    }

    #[test]
    fn generic_names_and_keywords_count_and_one_typo_is_forgiven() {
        let entries = [made("Falkon", "Web Browser", "internet;", false), made("Kate", "", "", false), made("Printers", "", "", true)];
        let none = Chosen::default();
        assert_eq!(titles("brows", &entries, &none), ["Falkon"]);
        assert_eq!(titles("inter", &entries, &none), ["Printers", "Falkon"]);
        for typo in ["flakon", "falkom", "falon", "faalkon"] {
            assert_eq!(titles(typo, &entries, &none), ["Falkon"], "{typo}");
        }
        assert_eq!(titles("ktae", &entries, &none), ["Kate"]);
        for no in ["ktq", "kqqe", "xalkon", "falxxn"] {
            assert!(titles(no, &entries, &none).is_empty(), "{no}");
        }
    }

    #[test]
    fn what_was_chosen_for_the_same_letters_comes_first() {
        let entries = [made("Alpha", "", "", false), made("Alps", "", "", false)];
        let root = scratch("finder-chosen");
        let file = root.join("state/chosen");
        let mut chosen = Chosen::load(&file);
        chosen.add("Al", "Alps.desktop");
        chosen.add("al ", "Alps.desktop");
        chosen.save(&file).unwrap();
        let chosen = Chosen::load(&file);
        assert_eq!(chosen.count("al", "Alps.desktop"), 2);
        assert_eq!(titles("al", &entries, &chosen), ["Alps", "Alpha"]);
        assert_eq!(titles("alp", &entries, &chosen), ["Alpha", "Alps"], "other letters");
        fs::write(&file, b"3\tal\tAlps.desktop\n1\t\xff\tx\n").unwrap();
        assert_eq!(Chosen::load(&file).count("al", "Alps.desktop"), 3, "a broken line costs only itself");
        let mut many = Chosen::default();
        (0..REMEMBERED + 5).for_each(|i| many.add(&format!("q{i}"), "x"));
        assert_eq!((many.0.len(), many.count("q0", "x"), many.count(&format!("q{}", REMEMBERED + 4), "x")), (REMEMBERED, 0, 1));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_sum_comes_first_and_the_web_is_always_last_of_seven() {
        let entries: Vec<Entry> = (0..9).map(|i| made(&format!("2+2 app{i}"), "", "", i == 0)).collect();
        let none = Chosen::default();
        let sources = Sources { entries: &entries, recent: &[], files: None, chosen: &none, engine: 0 };
        let hits = results("2+2", &sources);
        assert_eq!(hits.len(), 7);
        assert_eq!((hits[0].kind, hits[0].title.as_str(), &hits[0].act), (Kind::Calculator, "4", &Act::Copy("4".into())));
        assert_eq!((hits[1].kind, hits[2].kind, hits[6].kind), (Kind::Settings, Kind::App, Kind::Web));
        assert_eq!(hits[6].act, Act::run(["xdg-open", "https://duckduckgo.com/?q=2%2B2"]));
        assert_eq!(results("a b&é", &sources).pop().unwrap().act, Act::run(["xdg-open", "https://duckduckgo.com/?q=a%20b%26%C3%A9"]));
        assert!(results("  ", &sources).is_empty());
        let web = |engine| results("a b", &Sources { engine, ..sources }).pop().unwrap();
        for (engine, (name, url)) in ENGINES.iter().enumerate() {
            let hit = web(engine);
            assert_eq!((hit.subtitle, hit.act), (format!("Search with {name}"), Act::run(["xdg-open", &format!("{url}a%20b")])));
        }
        assert_eq!(web(ENGINES.len()).subtitle, "Search with DuckDuckGo", "out of range");
        assert_eq!(crate::config::Key::SearchEngine.spec().max as usize, ENGINES.len() - 1);
    }

    #[test]
    fn files_come_from_the_index_then_from_the_recent_list_once() {
        let recent = [Recent { name: "report.pdf".into(), path: "/a/report.pdf".into(), icon: Vec::new() }];
        let none = Chosen::default();
        let of = |files| results("rep", &Sources { entries: &[], recent: &recent, files, chosen: &none, engine: 0 });
        assert_eq!(of(None)[0].title, "report.pdf");
        let index = [PathBuf::from("/b/reply.txt")];
        let hits = of(Some(&index));
        assert_eq!((hits.len(), hits[0].title.as_str(), hits[0].subtitle.as_str()), (3, "reply.txt", "/b"));
        assert_eq!(hits[1].title, "report.pdf", "outside the index");
        assert_eq!(of(Some(&[PathBuf::from("/a/report.pdf")])).len(), 2, "not twice");
        assert_eq!(hits[0].more[1].1, Act::Copy("/b/reply.txt".into()));
    }

    #[test]
    fn reads_the_paths_out_of_the_indexs_output() {
        let dir = scratch("finder-output");
        let file = write(&dir, "a.txt", "");
        let output = format!("\x1b[0;32m{}\x1b[0;0m\n{}\n/no/such\nElapsed: 1 msecs\n", file.display(), dir.display());
        assert_eq!(paths(&output), [file]);
        assert_eq!(by_name("-a  \"b\" \""), "filename:\"-a\" filename:\"b\"");
        fs::remove_dir_all(dir).unwrap();
    }

    fn wait(search: &mut Search, limit: Duration) -> Option<Vec<PathBuf>> {
        let end = Instant::now() + limit;
        while Instant::now() < end {
            if let Some(found) = search.answer() {
                return Some(found);
            }
            thread::sleep(Duration::from_millis(10));
        }
        None
    }

    fn alive(pid: &str) -> bool {
        Path::new("/proc").join(pid.trim()).exists()
    }

    #[test]
    fn the_newest_query_wins_and_no_child_stays() {
        let dir = scratch("finder-worker");
        let found = write(&dir, "found.txt", "");
        // Logs its pid and arguments; a query with "slow" never ends.
        let script = format!(
            "#!/bin/sh\necho \"$$ $*\" >> '{0}/log'\ncase \"$*\" in *slow*) exec sleep 30;; esac\necho '{1}'\necho 'Elapsed: 1 msecs'\n",
            dir.display(),
            found.display()
        );
        let program = write(&dir, "baloosearch6", &script);
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let log = || fs::read_to_string(dir.join("log")).unwrap_or_default();
        let started = |n: usize| {
            let end = Instant::now() + Duration::from_secs(5);
            while log().lines().count() < n && Instant::now() < end {
                thread::sleep(Duration::from_millis(10));
            }
            log().lines().nth(n - 1).unwrap().split(' ').next().unwrap().to_string()
        };

        let mut search = Search::with(program).unwrap();
        search.ask("fir");
        search.ask("-slow");
        let slow = started(1);
        assert!(log().contains("-l 6 -- filename:\"-slow\""), "typed on: only the last is run");
        search.ask("next");
        assert_eq!(wait(&mut search, Duration::from_secs(5)), Some(vec![found]));
        assert!(!alive(&slow), "the older child is killed and reaped");
        assert_eq!(log().lines().count(), 2);

        search.ask("slow again");
        let slow = started(3);
        assert_eq!(wait(&mut search, LIMIT + Duration::from_millis(500)), None);
        assert!(!alive(&slow), "the limit ends it");

        search.ask("slow last");
        let slow = started(4);
        drop(search);
        thread::sleep(Duration::from_millis(200));
        assert!(!alive(&slow), "so does the end of the search");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn finds_the_picture_of_the_user() {
        let home = scratch("finder-face");
        assert_eq!(face(&home, "../x"), None);
        let second = write(&home, ".face", "");
        assert_eq!(face(&home, ""), Some(second));
        let first = write(&home, ".face.icon", "");
        assert_eq!(face(&home, ""), Some(first));
        fs::remove_dir_all(home).unwrap();
    }
}

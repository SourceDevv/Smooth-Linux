//! Our own list of pins, one launcher entry per line in Plasma's syntax. Plasma's list is only
//! read: it is what shows until the first change here.
use std::path::{Path, PathBuf};
use std::{fs, io};

/// What our file says.
#[derive(Debug, PartialEq)]
pub enum Stored {
    /// Nothing was pinned or unpinned yet.
    Missing,
    /// It is there but cannot be read, so it must not be replaced.
    Unreadable,
    List(Vec<String>),
}

pub fn read(path: &Path) -> Stored {
    match fs::read_to_string(path) {
        Ok(text) => Stored::List(text.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Stored::Missing,
        Err(_) => Stored::Unreadable,
    }
}

/// The entries to show.
pub fn shown(stored: &Stored, plasma: &[String]) -> Vec<String> {
    match stored {
        Stored::List(list) => list.clone(),
        _ => plasma.to_vec(),
    }
}

/// What to write to add or remove the app of the .desktop file `file`; `None` when nothing may be
/// written. `entry` is how to name it, `resolve` finds the file behind an entry.
pub fn change(
    stored: &Stored,
    plasma: &[String],
    pin: bool,
    entry: &str,
    file: &Path,
    resolve: impl Fn(&str) -> Option<PathBuf>,
) -> Option<Vec<String>> {
    if *stored == Stored::Unreadable {
        return None;
    }
    let mut list = shown(stored, plasma);
    let same = |e: &String| e == entry || resolve(e).as_deref() == Some(file);
    if !pin {
        list.retain(|e| !same(e));
    } else if !list.iter().any(same) {
        list.push(entry.to_string());
    }
    Some(list)
}

/// The list with the app of `file` moved, or added, before the one of `before`, or at the end. Its
/// entry keeps the words it had, and every other entry keeps its place.
pub fn place(
    stored: &Stored,
    plasma: &[String],
    entry: &str,
    file: &Path,
    before: Option<&Path>,
    resolve: impl Fn(&str) -> Option<PathBuf>,
) -> Option<Vec<String>> {
    if *stored == Stored::Unreadable {
        return None;
    }
    let mut list = shown(stored, plasma);
    let is = |e: &String, file: &Path| resolve(e).as_deref() == Some(file);
    let moved = list.iter().find(|e| *e == entry || is(e, file)).cloned().unwrap_or_else(|| entry.to_string());
    list.retain(|e| *e != moved && !is(e, file));
    let at = before.and_then(|b| list.iter().position(|e| is(e, b))).unwrap_or(list.len());
    list.insert(at, moved);
    Some(list)
}

pub fn write(path: &Path, list: &[String]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, list.iter().map(|e| format!("{e}\n")).collect::<String>())?;
    fs::rename(temporary, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launcher::pins::scratch;

    fn list(entries: &[&str]) -> Vec<String> {
        entries.iter().map(|s| s.to_string()).collect()
    }

    fn resolve(entry: &str) -> Option<PathBuf> {
        match entry {
            "preferred://browser" | "applications:zen.desktop" => Some("/a/zen.desktop".into()),
            "applications:code.desktop" => Some("/a/code.desktop".into()),
            "applications:term.desktop" => Some("/a/term.desktop".into()),
            _ => None,
        }
    }

    fn apply(stored: &Stored, plasma: &[String], pin: bool, name: &str) -> Option<Vec<String>> {
        let file = PathBuf::from(format!("/a/{name}.desktop"));
        change(stored, plasma, pin, &format!("applications:{name}.desktop"), &file, resolve)
    }

    #[test]
    fn the_first_change_copies_plasmas_list() {
        let plasma = list(&["preferred://browser", "applications:gone.desktop", "applications:code.desktop"]);
        assert_eq!(shown(&Stored::Missing, &plasma), plasma);
        let pinned = apply(&Stored::Missing, &plasma, true, "term").unwrap();
        assert_eq!(pinned, list(&["preferred://browser", "applications:gone.desktop", "applications:code.desktop", "applications:term.desktop"]));
        let unpinned = apply(&Stored::Missing, &plasma, false, "code").unwrap();
        assert_eq!(unpinned, list(&["preferred://browser", "applications:gone.desktop"]), "unresolved entries are kept");
        assert_eq!(shown(&Stored::List(unpinned.clone()), &plasma), unpinned, "then our file is the source");
    }

    #[test]
    fn pinning_twice_and_unpinning_by_what_an_entry_stands_for() {
        let stored = Stored::List(list(&["preferred://browser", "applications:zen.desktop", "applications:code.desktop"]));
        assert_eq!(apply(&stored, &[], true, "zen"), Some(list(&["preferred://browser", "applications:zen.desktop", "applications:code.desktop"])), "no duplicate");
        assert_eq!(apply(&stored, &[], false, "zen"), Some(list(&["applications:code.desktop"])), "every entry that is this app");
        let empty = Stored::List(Vec::new());
        assert_eq!(shown(&empty, &list(&["applications:code.desktop"])), list(&[]), "empty means no pins");
        assert_eq!(apply(&empty, &list(&["applications:code.desktop"]), true, "term"), Some(list(&["applications:term.desktop"])));
    }

    #[test]
    fn reordering_keeps_what_each_entry_says_and_where_the_others_are() {
        let stored = Stored::List(list(&["preferred://browser", "applications:gone.desktop", "applications:code.desktop"]));
        let placed = |name: &str, before: Option<&str>| {
            let file = PathBuf::from(format!("/a/{name}.desktop"));
            let before = before.map(|b| PathBuf::from(format!("/a/{b}.desktop")));
            place(&stored, &[], &format!("applications:{name}.desktop"), &file, before.as_deref(), resolve)
        };
        assert_eq!(placed("code", Some("zen")), Some(list(&["applications:code.desktop", "preferred://browser", "applications:gone.desktop"])));
        assert_eq!(placed("zen", None), Some(list(&["applications:gone.desktop", "applications:code.desktop", "preferred://browser"])), "as it was written");
        assert_eq!(placed("term", Some("code")), Some(list(&["preferred://browser", "applications:gone.desktop", "applications:term.desktop", "applications:code.desktop"])), "pinned by the drag");
        assert_eq!(place(&Stored::Unreadable, &[], "x", Path::new("/x"), None, resolve), None);
    }

    #[test]
    fn a_missing_file_is_not_an_unreadable_one() {
        let dir = scratch("pinfile");
        let path = dir.join("pins");
        assert_eq!(read(&path), Stored::Missing);
        write(&path, &list(&["applications:a.desktop", "preferred://browser"])).unwrap();
        assert_eq!(read(&path), Stored::List(list(&["applications:a.desktop", "preferred://browser"])));
        assert!(!dir.join("pins.tmp").exists());
        write(&path, &[]).unwrap();
        assert_eq!(read(&path), Stored::List(Vec::new()));
        fs::write(&path, [0xff, 0xfe]).unwrap();
        assert_eq!(read(&path), Stored::Unreadable);
        assert_eq!(shown(&Stored::Unreadable, &list(&["x"])), list(&["x"]));
        assert_eq!(apply(&Stored::Unreadable, &[], true, "term"), None, "never overwritten");
        fs::remove_dir_all(dir).unwrap();
    }
}

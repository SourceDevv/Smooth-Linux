//! Pinned launchers from Plasma's applet config, resolved to .desktop files. Read only.
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const TASK_MANAGERS: [&str; 2] = ["org.kde.plasma.icontasks", "org.kde.plasma.taskmanager"];

/// The `launchers=` entries of the task manager on screen 0, else of the first one that has any.
pub fn launchers(appletsrc: &str) -> Vec<String> {
    let mut groups: HashMap<&str, HashMap<&str, &str>> = HashMap::new();
    let mut applets = Vec::new();
    let mut group = "";
    for line in appletsrc.lines().map(str::trim) {
        if line.starts_with('[') {
            group = line;
        } else if let Some((key, value)) = line.split_once('=') {
            groups.entry(group).or_default().insert(key, value);
            if key == "plugin" && TASK_MANAGERS.contains(&value) {
                applets.push(group);
            }
        }
    }
    let get = |group: &str, key: &str| groups.get(group).and_then(|g| g.get(key)).copied();

    let mut first = None;
    for applet in applets {
        let Some(list) = get(&format!("{applet}[Configuration][General]"), "launchers") else {
            continue;
        };
        let list: Vec<String> = list.split(',').filter(|e| !e.is_empty()).map(str::to_string).collect();
        if list.is_empty() {
            continue;
        }
        let containment = applet.split_once("[Applets]").map_or(applet, |(c, _)| c);
        if get(containment, "lastScreen") == Some("0") {
            return list;
        }
        first.get_or_insert(list);
    }
    first.unwrap_or_default()
}

/// The .desktop file behind one launcher entry. `default` maps a MIME type to a desktop file name.
pub fn resolve(entry: &str, dirs: &[PathBuf], default: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let by_name = |name: &str| dirs.iter().map(|d| d.join(name)).find(|p| p.is_file());
    if let Some(name) = entry.strip_prefix("applications:") {
        by_name(name)
    } else if entry == "preferred://filemanager" {
        by_name(&default("inode/directory")?)
    } else if entry == "preferred://browser" {
        by_name(&default("x-scheme-handler/https")?)
    } else {
        let path = PathBuf::from(percent_decode(entry.strip_prefix("file://")?));
        path.is_file().then_some(path)
    }
}

pub fn percent_decode(s: &str) -> String {
    let mut parts = s.split('%');
    let mut out = parts.next().unwrap_or_default().as_bytes().to_vec();
    for part in parts {
        match part.get(..2).and_then(|h| u8::from_str_radix(h, 16).ok()) {
            Some(byte) => {
                out.push(byte);
                out.extend_from_slice(&part.as_bytes()[2..]);
            }
            None => {
                out.push(b'%');
                out.extend_from_slice(part.as_bytes());
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A key of the main group of a .desktop file.
pub fn desktop_value(desktop: &Path, name: &str) -> Option<String> {
    group_value(desktop, "Desktop Entry", name)
}

/// A key of any group, such as `Desktop Action new-window`.
pub fn group_value(desktop: &Path, group: &str, name: &str) -> Option<String> {
    let text = std::fs::read_to_string(desktop).ok()?;
    let header = format!("[{group}]");
    text.lines()
        .skip_while(|l| l.trim() != header)
        .skip(1)
        .take_while(|l| !l.starts_with('['))
        .filter_map(|l| l.split_once('='))
        .find(|(key, _)| key.trim() == name)
        .map(|(_, value)| value.trim().to_string())
        .filter(|v| !v.is_empty())
}

#[cfg(test)]
pub fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("smooth-linux-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    const RC: &str = "[Containments][101]\nlastScreen=1\n\n[Containments][101][Applets][105]\nplugin=org.kde.plasma.icontasks\n\n\
[Containments][101][Applets][105][Configuration][General]\nlaunchers=applications:other.desktop\n\n\
[Containments][23]\nlastScreen=0\n\n[Containments][23][Applets][26]\nplugin=org.kde.plasma.taskmanager\n\n\
[Containments][23][Applets][26][Configuration][General]\nlaunchers=applications:a.desktop,preferred://filemanager\n";

    #[test]
    fn prefers_the_panel_on_screen_zero() {
        assert_eq!(launchers(RC), ["applications:a.desktop", "preferred://filemanager"]);
    }

    #[test]
    fn falls_back_to_the_first_panel_with_launchers() {
        assert_eq!(launchers(&RC.replace("lastScreen=0", "lastScreen=2")), ["applications:other.desktop"]);
        assert!(launchers("[Containments][1]\nlastScreen=0\n").is_empty());
    }

    #[test]
    fn resolves_entries_in_directory_order() {
        let root = scratch("pins");
        let (first, second) = (root.join("first"), root.join("second"));
        for d in [&first, &second] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(first.join("a.desktop"), "[Desktop Entry]\nIcon=a-icon\n[Desktop Action x]\nIcon=no\n").unwrap();
        std::fs::write(second.join("a.desktop"), "").unwrap();
        std::fs::write(second.join("my fm.desktop"), "").unwrap();
        let dirs = [first.clone(), second.clone()];
        let mime = |m: &str| match m {
            "inode/directory" => Some("my fm.desktop".to_string()),
            "x-scheme-handler/https" => Some("a.desktop".to_string()),
            _ => None,
        };

        assert_eq!(resolve("applications:a.desktop", &dirs, mime), Some(first.join("a.desktop")));
        assert_eq!(resolve("preferred://filemanager", &dirs, mime), Some(second.join("my fm.desktop")));
        assert_eq!(resolve("preferred://browser", &dirs, mime), Some(first.join("a.desktop")));
        let url = format!("file://{}", second.join("my%20fm.desktop").display());
        assert_eq!(resolve(&url, &dirs, mime), Some(second.join("my fm.desktop")));
        assert_eq!(resolve("applications:missing.desktop", &dirs, mime), None);
        assert_eq!(resolve("file:///nope.desktop", &dirs, mime), None);
        assert_eq!(desktop_value(&first.join("a.desktop"), "Icon").as_deref(), Some("a-icon"));
        std::fs::remove_dir_all(root).unwrap();
    }
}

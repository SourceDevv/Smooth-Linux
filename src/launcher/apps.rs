//! The entries of the pill: the Plasma pins, then the open apps that match none of them.
use crate::paint::draw::{Item, Sprite};
use crate::{launcher::exec, paint::icons, launcher::pins, paint::theme, services::windows};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{env, error::Error, fs};

pub struct App {
    /// What survives the list changing: all state about an app is kept by this.
    pub key: String,
    pub path: Option<PathBuf>,
    pub names: windows::Names,
    pub icon: Option<PathBuf>,
    pub sprite: Option<Sprite>,
    /// What is on screen right now.
    pub item: Item,
}

impl App {
    fn new(key: String, path: Option<PathBuf>, icon: Option<PathBuf>) -> App {
        let value = |name| path.as_deref().and_then(|p| pins::desktop_value(p, name));
        let names = windows::Names {
            stem: path.as_deref().and_then(Path::file_stem).map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(),
            wm_class: value("StartupWMClass"),
            exec: value("Exec").and_then(|e| windows::exec_name(&e)),
        };
        App { key, path, names, icon, sprite: None, item: Item::REST }
    }

    /// The command of the .desktop file's new-window action, when it has one.
    pub fn new_window(&self) -> Option<Command> {
        let path = self.path.as_deref()?;
        let actions = pins::desktop_value(path, "Actions")?;
        let group = format!("Desktop Action {}", exec::new_window_action(&actions)?);
        let entry = |name| pins::desktop_value(path, name).unwrap_or_default();
        let (name, icon, file) = (entry("Name"), entry("Icon"), path.to_string_lossy());
        let args = exec::parse(&pins::group_value(path, &group, "Exec")?, &exec::Fields { name: &name, icon: &icon, file: &file })?;
        let mut command = Command::new(&args[0]);
        command.args(&args[1..]);
        if let Some(dir) = pins::desktop_value(path, "Path") {
            command.current_dir(dir);
        }
        Some(command)
    }
}

/// Where applications and their icons are looked up.
#[derive(Clone)]
pub struct Catalog {
    applications: Vec<PathBuf>,
    icon_dirs: Vec<PathBuf>,
    pixmaps: Vec<PathBuf>,
    theme: String,
}

fn env_paths(name: &str, default: &str) -> Vec<PathBuf> {
    let paths = |v: &str| env::split_paths(v).filter(|p| p.is_absolute()).collect::<Vec<_>>();
    let set = env::var(name).map(|v| paths(&v)).unwrap_or_default();
    if set.is_empty() { paths(default) } else { set }
}

fn default_app(mime: &str) -> Option<String> {
    let out = Command::new("xdg-mime").args(["query", "default", mime]).output().ok()?;
    let name = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (!name.is_empty()).then_some(name)
}

impl Catalog {
    pub fn new(icon_theme: &str) -> Result<Catalog, Box<dyn Error>> {
        let home = PathBuf::from(env::var_os("HOME").ok_or("HOME is not set")?);
        let data_home = env_paths("XDG_DATA_HOME", &home.join(".local/share").to_string_lossy()).remove(0);
        let mut data = vec![data_home.clone()];
        data.extend(env_paths("XDG_DATA_DIRS", "/usr/local/share:/usr/share"));
        for flatpak in [data_home.join("flatpak/exports/share"), "/var/lib/flatpak/exports/share".into()] {
            if !data.contains(&flatpak) {
                data.push(flatpak);
            }
        }
        let applications = data.iter().map(|d| d.join("applications")).collect();
        let mut icon_dirs: Vec<PathBuf> = data.iter().map(|d| d.join("icons")).collect();
        icon_dirs.insert(1, home.join(".icons"));
        let pixmaps = data.iter().map(|d| d.join("pixmaps")).collect();
        Ok(Catalog { applications, icon_dirs, pixmaps, theme: icon_theme.to_string() })
    }

    pub fn icon(&self, name: &str) -> Option<PathBuf> {
        // Big enough for the largest sizes at scale 2, so the file is looked up once.
        icons::find(name, &self.theme, &self.icon_dirs, &self.pixmaps, 160)
    }

    pub fn applications(&self) -> &[PathBuf] {
        &self.applications
    }

    /// The launcher entries of the Plasma task manager. Read only.
    pub fn plasma(&self) -> Result<Vec<String>, Box<dyn Error>> {
        let config = theme::config_dir().ok_or("no config directory")?;
        let rc = config.join("plasma-org.kde.plasma.desktop-appletsrc");
        let rc = match fs::read_to_string(&rc) {
            // Plasma's shell has never run: no pins, but still a shell.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            read => read.map_err(|e| format!("cannot read {}: {e}", rc.display()))?,
        };
        Ok(pins::launchers(&rc))
    }

    /// The .desktop file behind a launcher entry.
    pub fn resolve(&self, entry: &str) -> Option<PathBuf> {
        pins::resolve(entry, &self.applications, default_app)
    }

    /// The launcher entry that names a .desktop file.
    pub fn entry_for(&self, path: &Path) -> String {
        match path.file_name() {
            Some(name) if self.applications.iter().any(|d| path.parent() == Some(d.as_path())) => format!("applications:{}", name.to_string_lossy()),
            _ => format!("file://{}", path.to_string_lossy().replace('%', "%25").replace(' ', "%20").replace(',', "%2C")),
        }
    }

    /// The pinned apps for these entries; those without a .desktop file right now are skipped.
    pub fn pins(&self, entries: &[String]) -> Vec<App> {
        let mut apps: Vec<App> = Vec::new();
        for entry in entries {
            let Some(path) = self.resolve(entry) else {
                eprintln!("smooth-linux: skipping {entry}: no .desktop file found");
                continue;
            };
            if apps.iter().any(|a| a.path.as_ref() == Some(&path)) {
                continue;
            }
            let icon = pins::desktop_value(&path, "Icon").and_then(|n| self.icon(&n));
            match &icon {
                Some(icon) => eprintln!("smooth-linux: {entry} -> {}", icon.display()),
                None => eprintln!("smooth-linux: {entry}: no icon found"),
            }
            apps.push(App::new(path.to_string_lossy().into_owned(), Some(path), icon));
        }
        apps
    }

    /// The .desktop file of a window.
    pub fn find(&self, app_id: &str, resource: &str) -> Option<PathBuf> {
        find_desktop(app_id, &self.applications).or_else(|| find_desktop(resource, &self.applications))
    }

    /// The entry of an app that is open but not pinned. `themed` is the icon name its window gives.
    pub fn unpinned(&self, key: &str, app_id: &str, resource: &str, themed: &str) -> App {
        let path = self.find(app_id, resource);
        // Our own window has no .desktop file.
        let own: &[&str] = if app_id == crate::settings::APP_ID { &["preferences-system", "systemsettings", "configure"] } else { &[] };
        let from_file = path.as_deref().and_then(|p| pins::desktop_value(p, "Icon"));
        let names = own.iter().copied().chain(from_file.as_deref()).chain([themed, app_id]);
        let icon = names.filter(|n| !n.is_empty()).find_map(|n| self.icon(n));
        App::new(key.to_string(), path, icon)
    }
}

/// The .desktop file of a window's app id: by file name, then ignoring case, then by
/// `StartupWMClass`, then by the last dotted part of either name.
pub fn find_desktop(app_id: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    if app_id.is_empty() || app_id.contains('/') {
        return None;
    }
    if let Some(exact) = dirs.iter().map(|d| d.join(format!("{app_id}.desktop"))).find(|p| p.is_file()) {
        return Some(exact);
    }
    let mut files = Vec::new();
    for dir in dirs {
        let mut here: Vec<PathBuf> = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
        here.retain(|p| p.extension().is_some_and(|x| x == "desktop"));
        here.sort();
        files.extend(here);
    }
    let stem = |p: &Path| p.file_stem().map(|s| s.to_string_lossy().to_lowercase()).unwrap_or_default();
    let last = |s: &str| s.rsplit('.').next().unwrap_or_default().to_string();
    let id = app_id.to_lowercase();
    let found = files
        .iter()
        .find(|p| stem(p) == id)
        .or_else(|| files.iter().find(|p| pins::desktop_value(p, "StartupWMClass").is_some_and(|c| c.to_lowercase() == id)))
        .or_else(|| files.iter().find(|p| last(&stem(p)) == id))
        .or_else(|| files.iter().find(|p| stem(p) == last(&id)));
    found.cloned()
}

/// Make the entries after the first `pins` follow the open unpinned apps: gone ones leave, new
/// ones join at the end, the others stay as they are. Returns whether the list changed.
pub fn sync<T>(list: &mut Vec<T>, pins: usize, open: &[String], key: impl Fn(&T) -> &str, mut make: impl FnMut(&str) -> T) -> bool {
    let before = list.len();
    let mut i = 0;
    list.retain(|entry| {
        i += 1;
        i <= pins || open.iter().any(|k| k == key(entry))
    });
    let mut changed = list.len() != before;
    for k in open {
        if !list[pins..].iter().any(|e| key(e) == k) {
            list.push(make(k));
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_desktop_file_of_a_window() {
        let dir = pins::scratch("apps");
        for (name, extra) in [("org.kde.konsole", ""), ("Alacritty", ""), ("vendor-ide", "StartupWMClass=jetbrains-ide\n")] {
            fs::write(dir.join(format!("{name}.desktop")), format!("[Desktop Entry]\n{extra}")).unwrap();
        }
        let find = |id: &str| find_desktop(id, std::slice::from_ref(&dir)).map(|p| p.file_stem().unwrap().to_string_lossy().into_owned());
        assert_eq!(find("Alacritty").as_deref(), Some("Alacritty"));
        assert_eq!(find("alacritty").as_deref(), Some("Alacritty"));
        assert_eq!(find("JetBrains-IDE").as_deref(), Some("vendor-ide"));
        assert_eq!(find("konsole").as_deref(), Some("org.kde.konsole"));
        assert_eq!(find("com.example.alacritty").as_deref(), Some("Alacritty"));
        assert_eq!(find("nothing"), None);
        assert_eq!(find(""), None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn names_a_desktop_file_so_that_it_resolves_back() {
        let root = pins::scratch("entries");
        let (apps, other) = (root.join("applications"), root.join("my things"));
        let catalog = Catalog { applications: vec![apps.clone()], icon_dirs: Vec::new(), pixmaps: Vec::new(), theme: String::new() };
        for (dir, entry) in [(&apps, "applications:a.desktop".to_string()), (&other, format!("file://{}/my%20things/a.desktop", root.display()))] {
            fs::create_dir_all(dir).unwrap();
            let path = dir.join("a.desktop");
            fs::write(&path, "[Desktop Entry]\n").unwrap();
            assert_eq!(catalog.entry_for(&path), entry);
            assert_eq!(catalog.resolve(&entry), Some(path));
        }
        assert_eq!(catalog.pins(&["applications:a.desktop".into(), "applications:a.desktop".into(), "applications:gone.desktop".into()]).len(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn state_stays_with_its_app_as_entries_come_and_go() {
        let mut list: Vec<(String, u8)> = vec![("pin".into(), 1)];
        let keys = |k: &[&str]| k.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let apply = |list: &mut Vec<(String, u8)>, open: &[&str]| sync(list, 1, &keys(open), |e| &e.0, |k| (k.into(), 0));
        assert!(apply(&mut list, &["a", "b"]));
        list[2].1 = 9;
        assert!(apply(&mut list, &["c", "b"]), "a leaves, c joins after b");
        assert_eq!(list, [("pin".to_string(), 1), ("b".to_string(), 9), ("c".to_string(), 0)]);
        assert!(!apply(&mut list, &["b", "c"]), "the order first opened stays");
        assert!(apply(&mut list, &[]));
        assert_eq!(list, [("pin".to_string(), 1)], "pins stay without windows");
    }
}

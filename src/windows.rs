//! The open windows, through Plasma's window management protocol.
//! Window titles are private: they are only drawn in the preview, never logged or reported.
use smithay_client_toolkit::dispatch2::Dispatch2;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, globals::GlobalList};
use wayland_protocols_plasma::plasma_window_management::client::{
    org_kde_plasma_window::{self, OrgKdePlasmaWindow},
    org_kde_plasma_window_management::{self, OrgKdePlasmaWindowManagement, State},
};

/// What a pinned app may be called by its windows.
pub struct Names {
    /// File name of its .desktop file without the extension.
    pub stem: String,
    pub wm_class: Option<String>,
    /// Program its `Exec=` line runs, for apps whose windows are named after the binary.
    pub exec: Option<String>,
}

/// The pin a window belongs to: by .desktop file name first, then `StartupWMClass`, then by the
/// window's resource name.
pub fn pin_of<'a>(pins: impl Iterator<Item = &'a Names> + Clone, app_id: &str, resource: &str) -> Option<usize> {
    let find = |name: &str| {
        if name.is_empty() {
            return None;
        }
        let stem = pins.clone().position(|p| p.stem.eq_ignore_ascii_case(name));
        stem.or_else(|| pins.clone().position(|p| p.wm_class.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(name))))
    };
    let binary = |name: &str| pins.clone().position(|p| p.exec.as_deref().is_some_and(|e| e.eq_ignore_ascii_case(name)));
    find(app_id).or_else(|| find(resource)).or_else(|| binary(app_id))
}

/// The program name of an `Exec=` line, unless it is only a wrapper around another one.
pub fn exec_name(line: &str) -> Option<String> {
    let program = line.split_whitespace().next()?.trim_matches('"');
    let name = program.rsplit('/').next()?;
    let wrapper = ["env", "flatpak", "sh", "bash", "python", "python3", "java", "wine", "xdg-open", "kioclient"];
    (!name.is_empty() && !wrapper.contains(&name)).then(|| name.to_string())
}

#[derive(Debug, PartialEq)]
pub enum Click {
    Launch,
    Activate(usize),
    Minimize(usize),
}

/// What a left click does, given `(active, last used)` for each window of the app, oldest first.
pub fn click(windows: &[(bool, u64)]) -> Click {
    let active = windows.iter().position(|w| w.0);
    match (active, windows.len()) {
        (_, 0) => Click::Launch,
        (Some(_), 1) => Click::Minimize(0),
        (Some(i), n) => Click::Activate((i + 1) % n),
        (None, _) => Click::Activate((0..windows.len()).max_by_key(|&i| windows[i].1).unwrap_or(0)),
    }
}

#[derive(Default)]
pub struct Window {
    handle: Option<OrgKdePlasmaWindow>,
    pub uuid: String,
    pub title: String,
    /// Icon name the window asks for.
    pub icon_name: String,
    pub app_id: String,
    pub resource: String,
    pub active: bool,
    pub minimized: bool,
    pub attention: bool,
    skip_taskbar: bool,
    /// Everything about it has arrived.
    ready: bool,
    /// When it was last active; larger is more recent.
    pub used: u64,
}

impl Window {
    pub fn shown(&self) -> bool {
        self.ready && !self.skip_taskbar
    }

    /// Bring it to the front, unminimising it.
    pub fn activate(&self) {
        let (active, minimized) = (State::Active as u32, State::Minimized as u32);
        if let Some(handle) = &self.handle {
            handle.set_state(active | minimized, active);
        }
    }

    /// Ask it to close, as its own close button would, so it can still offer to save.
    pub fn close(&self) {
        if let Some(handle) = &self.handle {
            handle.close();
        }
    }

    pub fn minimize(&self) {
        let minimized = State::Minimized as u32;
        if let Some(handle) = &self.handle {
            handle.set_state(minimized, minimized);
        }
    }
}

/// Every window the compositor reports, oldest first.
#[derive(Default)]
pub struct Windows {
    _manager: Option<OrgKdePlasmaWindowManagement>,
    pub list: Vec<Window>,
    clock: u64,
}

pub trait WindowsHandler: Sized + 'static {
    fn windows(&mut self) -> &mut Windows;
    fn windows_changed(&mut self);
}

pub struct ManagerData;
pub struct WindowData;

impl Windows {
    /// Empty, and it stays so, when the compositor does not offer the protocol to us.
    pub fn bind<D: Dispatch<OrgKdePlasmaWindowManagement, ManagerData> + 'static>(globals: &GlobalList, qh: &QueueHandle<D>) -> Self {
        // Version 13 announces windows by uuid; 16 adds the resource name.
        let manager = globals.bind(qh, 13..=16, ManagerData).ok();
        if manager.is_none() {
            eprintln!("smooth-linux: no org_kde_plasma_window_management; running as a launcher only");
        }
        Self { _manager: manager, ..Default::default() }
    }

    fn find(&mut self, handle: &OrgKdePlasmaWindow) -> Option<&mut Window> {
        self.list.iter_mut().find(|w| w.handle.as_ref() == Some(handle))
    }
}

impl<D> Dispatch2<OrgKdePlasmaWindowManagement, D> for ManagerData
where
    D: WindowsHandler + Dispatch<OrgKdePlasmaWindow, WindowData>,
{
    fn event(
        &self,
        state: &mut D,
        manager: &OrgKdePlasmaWindowManagement,
        event: org_kde_plasma_window_management::Event,
        _: &Connection,
        qh: &QueueHandle<D>,
    ) {
        if let org_kde_plasma_window_management::Event::WindowWithUuid { uuid, .. } = event {
            let handle = manager.get_window_by_uuid(uuid.clone(), qh, WindowData);
            state.windows().list.push(Window { handle: Some(handle), uuid, ..Default::default() });
        }
    }
}

impl<D: WindowsHandler> Dispatch2<OrgKdePlasmaWindow, D> for WindowData {
    fn event(&self, state: &mut D, handle: &OrgKdePlasmaWindow, event: org_kde_plasma_window::Event, _: &Connection, _: &QueueHandle<D>) {
        use org_kde_plasma_window::Event;
        let windows = state.windows();
        if let Event::Unmapped = event {
            windows.list.retain(|w| w.handle.as_ref() != Some(handle));
            if handle.version() >= 4 {
                handle.destroy();
            }
        } else {
            windows.clock += 1;
            let now = windows.clock;
            let Some(window) = windows.find(handle) else { return };
            match event {
                Event::InitialState => window.ready = true,
                Event::TitleChanged { title } => window.title = title,
                Event::ThemedIconNameChanged { name } => window.icon_name = name,
                Event::AppIdChanged { app_id } => window.app_id = app_id,
                Event::ResourceNameChanged { resource_name } => window.resource = resource_name,
                Event::StateChanged { flags } => {
                    let has = |s: State| flags & s as u32 != 0;
                    if has(State::Active) && !window.active {
                        window.used = now;
                    }
                    window.active = has(State::Active);
                    window.minimized = has(State::Minimized);
                    window.attention = has(State::DemandsAttention);
                    window.skip_taskbar = has(State::Skiptaskbar);
                }
                _ => return,
            }
        }
        state.windows_changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pins() -> Vec<Names> {
        let pin = |stem: &str, class: Option<&str>| Names { stem: stem.into(), wm_class: class.map(Into::into), exec: (stem == "com.microsoft.VSCode").then(|| "code".into()) };
        vec![pin("zen", None), pin("com.microsoft.VSCode", Some("com.microsoft.VSCode")), pin("steam", Some("Steam")), pin("org.vinegarhq.Sober", None), pin("vendor-app", Some("zen"))]
    }

    #[test]
    fn matches_windows_to_pins() {
        let p = pins();
        assert_eq!(pin_of(p.iter(), "zen", ""), Some(0), "the file name wins over another pin's class");
        assert_eq!(pin_of(p.iter(), "code", ""), Some(1));
        assert_eq!(pin_of(p.iter(), "com.microsoft.vscode", ""), Some(1));
        assert_eq!(pin_of(p.iter(), "Steam", ""), Some(2));
        assert_eq!(pin_of(p.iter(), "org.vinegarhq.Sober", "sober"), Some(3));
        assert_eq!(pin_of(p.iter(), "unknown", "steam"), Some(2), "the resource name comes last");
        assert_eq!(pin_of(p.iter(), "konsole", "konsole"), None);
        assert_eq!(pin_of(p.iter(), "", ""), None);
        assert_eq!(exec_name("/usr/bin/code %F").as_deref(), Some("code"));
        assert_eq!(exec_name("flatpak run x.y.Z"), None);
    }

    #[test]
    fn decides_what_a_click_does() {
        assert_eq!(click(&[]), Click::Launch);
        assert_eq!(click(&[(false, 3)]), Click::Activate(0));
        assert_eq!(click(&[(true, 3)]), Click::Minimize(0));
        assert_eq!(click(&[(false, 2), (false, 9), (false, 4)]), Click::Activate(1), "the most recent");
        assert_eq!(click(&[(false, 2), (true, 9), (false, 4)]), Click::Activate(2), "the next one");
        assert_eq!(click(&[(false, 2), (false, 9), (true, 4)]), Click::Activate(0), "around the end");
    }
}

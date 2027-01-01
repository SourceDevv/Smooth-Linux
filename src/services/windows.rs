//! The open windows, through Plasma's window management protocol.
//! Window titles are private: they are only drawn in the preview, never logged or reported.
use crate::protocols::plasma_virtual_desktop::{
    org_kde_plasma_virtual_desktop::{self, OrgKdePlasmaVirtualDesktop},
    org_kde_plasma_virtual_desktop_management::{self, OrgKdePlasmaVirtualDesktopManagement},
};
use smithay_client_toolkit::dispatch2::Dispatch2;
use std::collections::HashMap;
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, globals::GlobalList, protocol::wl_output::WlOutput};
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
    /// Of the program that made it; 0 until told.
    pub pid: u32,
    pub active: bool,
    pub minimized: bool,
    pub attention: bool,
    skip_taskbar: bool,
    /// Where it is on all the screens together, `[x, y, w, h]`.
    rect: [i32; 4],
    /// The virtual desktops it is on; none means all of them.
    desktops: Vec<String>,
    /// Everything about it has arrived.
    ready: bool,
    /// When it was last active; larger is more recent.
    pub used: u64,
}

impl Window {
    pub fn shown(&self) -> bool {
        self.ready && !self.skip_taskbar
    }

    /// Whether it is seen over some of `rect` on the desktop `current`; on any while that is
    /// unknown. Plasma's desktop and panels stay out of the taskbar, so they never count.
    // shortcut: activities are not looked at, so a window of another one still counts; follow
    // activity_entered and activity_left when someone uses them.
    fn covers(&self, current: Option<&str>, [x, y, w, h]: [i32; 4]) -> bool {
        let [wx, wy, ww, wh] = self.rect;
        self.shown()
            && !self.minimized
            && current.is_none_or(|c| self.desktops.is_empty() || self.desktops.iter().any(|d| d == c))
            && w > 0 && h > 0 && ww > 0 && wh > 0
            && wx < x + w && x < wx + ww && wy < y + h && y < wy + wh
    }

    /// Whether its centre is on the screen at `[x, y, w, h]`.
    fn on(&self, [x, y, w, h]: [i32; 4]) -> bool {
        let [wx, wy, ww, wh] = self.rect;
        (x..x + w).contains(&(wx + ww / 2)) && (y..y + h).contains(&(wy + wh / 2))
    }

    /// Take its new place; whether that put it on or off `screen`.
    fn moved(&mut self, rect: [i32; 4], screen: Option<[i32; 4]>) -> bool {
        let was = screen.map(|s| self.on(s));
        self.rect = rect;
        was != screen.map(|s| self.on(s))
    }

    /// Bring it to the front, unminimising it.
    pub fn activate(&self) {
        let (active, minimized) = (State::Active as u32, State::Minimized as u32);
        if let Some(handle) = &self.handle {
            handle.set_state(active | minimized, active);
        }
    }

    /// Where it is on all the screens together, `[x, y, w, h]`.
    pub fn rect(&self) -> [i32; 4] {
        self.rect
    }

    /// Bring it to `desktop`, off its others, and to `output` when given. Ask before activating it,
    /// or KWin goes to the desktop it was on.
    pub fn bring(&self, desktop: Option<&str>, output: Option<&WlOutput>) {
        let Some(handle) = &self.handle else { return };
        let (enter, leave) = moves(&self.desktops, desktop);
        if let Some(enter) = enter {
            handle.request_enter_virtual_desktop(enter.into());
        }
        for left in leave {
            handle.request_leave_virtual_desktop(left.into());
        }
        if let Some(output) = output.filter(|_| handle.version() >= 15) {
            handle.send_to_output(output);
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

/// The desktop a window on the desktops `on` is to enter, and those it is to leave, to be on `to`
/// only. One that is on all of them, or on `to` already, is left so.
fn moves<'a>(on: &'a [String], to: Option<&'a str>) -> (Option<&'a str>, &'a [String]) {
    match to {
        Some(to) if !on.is_empty() && !on.iter().any(|d| d == to) => (Some(to), on),
        _ => (None, &[]),
    }
}

/// Every window the compositor reports, oldest first.
#[derive(Default)]
pub struct Windows {
    _manager: Option<OrgKdePlasmaWindowManagement>,
    management: Option<OrgKdePlasmaVirtualDesktopManagement>,
    pub list: Vec<Window>,
    /// The virtual desktops, in their order.
    pub desktops: Vec<Desktop>,
    /// The virtual desktop last activated, once told.
    desktop: Option<String>,
    /// The desktop each screen shows, by connector name; told from version 4.
    outputs: HashMap<String, String>,
    /// KWin's separate desktops per screen are on.
    per_screen: bool,
    /// The screen whose windows count as on a desktop then, `[x, y, w, h]`.
    pub screen: Option<[i32; 4]>,
    clock: u64,
}

pub struct Desktop {
    handle: OrgKdePlasmaVirtualDesktop,
    pub id: String,
    pub name: String,
}

pub trait WindowsHandler: Sized + 'static {
    fn windows(&mut self) -> &mut Windows;
    fn windows_changed(&mut self);
}

pub struct ManagerData;
pub struct WindowData;
pub struct DesktopsData;
pub struct DesktopData(String);

impl Windows {
    /// Empty, and it stays so, when the compositor does not offer the protocol to us.
    pub fn bind<D>(globals: &GlobalList, qh: &QueueHandle<D>) -> Self
    where
        D: Dispatch<OrgKdePlasmaWindowManagement, ManagerData> + Dispatch<OrgKdePlasmaVirtualDesktopManagement, DesktopsData> + 'static,
    {
        // Version 13 announces windows by uuid; 16 adds the resource name.
        let manager = globals.bind(qh, 13..=16, ManagerData).ok();
        if manager.is_none() {
            eprintln!("smooth-linux: no org_kde_plasma_window_management; running as a launcher only");
        }
        Self { _manager: manager, management: globals.bind(qh, 1..=4, DesktopsData).ok(), ..Default::default() }
    }

    /// Whether everything that is open is known: both protocols, and all about every window.
    pub fn complete(&self) -> bool {
        self._manager.is_some() && self.management.is_some() && self.list.iter().all(|w| w.ready)
    }

    /// The virtual desktop on the screen `output`; the one last activated while that is unknown.
    pub fn current(&self, output: Option<&str>) -> Option<&str> {
        output.and_then(|o| self.outputs.get(o)).or(self.desktop.as_ref()).map(String::as_str)
    }

    /// The desktops on any of these screens, sorted.
    pub fn shown_desktops(&self, outputs: &[String]) -> Vec<&str> {
        let mut shown: Vec<&str> = outputs.iter().filter_map(|o| self.outputs.get(o)).map(String::as_str).collect();
        if shown.is_empty() {
            shown.extend(self.current(None));
        }
        shown.sort_unstable();
        shown.dedup();
        shown
    }

    /// The screen that tells windows apart, if any does.
    fn own_screen(&self) -> Option<[i32; 4]> {
        self.screen.filter(|_| self.per_screen)
    }

    /// Whether a window of its own is on this desktop, minimised or not; one that is on all of
    /// them does not count. With separate desktops per screen, only on [`Self::screen`].
    pub fn occupied(&self, desktop: &str) -> bool {
        let screen = self.own_screen();
        self.list.iter().any(|w| w.shown() && screen.is_none_or(|s| w.on(s)) && w.desktops.iter().any(|d| d == desktop))
    }

    /// Show this desktop on `output`; KWin does so on all of them while they share one.
    pub fn activate_desktop(&self, id: &str, output: Option<&str>) {
        if let Some(desktop) = self.desktops.iter().find(|d| d.id == id) {
            match output.filter(|_| desktop.handle.version() >= 4) {
                Some(output) => desktop.handle.request_enter_output(output.into()),
                None => desktop.handle.request_activate(),
            }
        }
    }

    fn forget_desktop(&mut self, id: &str) {
        self.desktops.retain(|d| d.id != id);
        self.desktop.take_if(|d| *d == id);
        self.outputs.retain(|_, d| d != id);
    }

    pub fn create_desktop(&self, name: String, position: u32) {
        if let Some(management) = &self.management {
            management.request_create_virtual_desktop(name, position);
        }
    }

    pub fn remove_desktop(&self, id: String) {
        if let Some(management) = &self.management {
            management.request_remove_virtual_desktop(id);
        }
    }

    /// Whether a window is seen over some of `rect`, in the coordinates of all screens, on the
    /// desktop `output` shows.
    pub fn cover(&self, rect: [i32; 4], output: Option<&str>) -> bool {
        self.list.iter().any(|w| w.covers(self.current(output), rect))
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
            let screen = windows.own_screen();
            windows.clock += 1;
            let now = windows.clock;
            let Some(window) = windows.find(handle) else { return };
            match event {
                Event::InitialState => window.ready = true,
                Event::TitleChanged { title } => window.title = title,
                Event::ThemedIconNameChanged { name } => window.icon_name = name,
                Event::AppIdChanged { app_id } => window.app_id = app_id,
                Event::ResourceNameChanged { resource_name } => window.resource = resource_name,
                Event::PidChanged { pid } => window.pid = pid,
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
                // Nothing the bar shows unless it changes screen: the loop's next turn looks at
                // what is covered. A window being moved sends these all the time.
                Event::Geometry { x, y, width, height } => {
                    if !window.moved([x, y, width as i32, height as i32], screen) {
                        return;
                    }
                }
                Event::VirtualDesktopEntered { id } => {
                    if !window.desktops.contains(&id) {
                        window.desktops.push(id);
                    }
                }
                Event::VirtualDesktopLeft { is } => window.desktops.retain(|d| *d != is),
                _ => return,
            }
        }
        state.windows_changed();
    }
}

impl<D> Dispatch2<OrgKdePlasmaVirtualDesktopManagement, D> for DesktopsData
where
    D: WindowsHandler + Dispatch<OrgKdePlasmaVirtualDesktop, DesktopData>,
{
    fn event(
        &self,
        state: &mut D,
        manager: &OrgKdePlasmaVirtualDesktopManagement,
        event: org_kde_plasma_virtual_desktop_management::Event,
        _: &Connection,
        qh: &QueueHandle<D>,
    ) {
        use org_kde_plasma_virtual_desktop_management::Event;
        let windows = state.windows();
        match event {
            Event::DesktopCreated { desktop_id: id, position } => {
                // It says when it is the one on screen, and its name.
                let handle = manager.get_virtual_desktop(id.clone(), qh, DesktopData(id.clone()));
                let list = &mut windows.desktops;
                list.retain(|d| d.id != id);
                list.insert((position as usize).min(list.len()), Desktop { handle, id, name: String::new() });
            }
            Event::DesktopRemoved { desktop_id } => windows.forget_desktop(&desktop_id),
            _ => return,
        }
        state.windows_changed();
    }
}

impl<D: WindowsHandler> Dispatch2<OrgKdePlasmaVirtualDesktop, D> for DesktopData {
    fn event(&self, state: &mut D, _: &OrgKdePlasmaVirtualDesktop, event: org_kde_plasma_virtual_desktop::Event, _: &Connection, _: &QueueHandle<D>) {
        use org_kde_plasma_virtual_desktop::Event;
        let windows = state.windows();
        match event {
            Event::Activated => windows.desktop = Some(self.0.clone()),
            Event::OutputEntered { output_name } => {
                windows.outputs.insert(output_name, self.0.clone());
                // KWin says nothing when the option changes; a switch is when it matters.
                windows.per_screen = crate::paint::theme::kwin_per_screen();
            }
            Event::Removed => windows.forget_desktop(&self.0),
            Event::Name { name } => {
                if let Some(desktop) = windows.desktops.iter_mut().find(|d| d.id == self.0) {
                    desktop.name = name;
                }
                return;
            }
            _ => return,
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
    fn a_window_covers_what_it_overlaps_on_this_desktop() {
        let pill = [100, 1000, 200, 40];
        let window = |rect| Window { ready: true, rect, ..Default::default() };
        assert!(window([0, 0, 1920, 1080]).covers(None, pill));
        assert!(window([299, 1039, 50, 50]).covers(None, pill), "one pixel");
        for beside in [[300, 1000, 50, 40], [100, 960, 200, 40], [0, 0, 100, 1080], [0, 0, 1920, 1000]] {
            assert!(!window(beside).covers(None, pill), "{beside:?}");
        }
        assert!(!window([0, 0, 1920, 1080]).covers(None, [100, 1000, 0, 40]), "no pill");
        let under = [0, 0, 1920, 1080];
        assert!(!Window { minimized: true, ..window(under) }.covers(None, pill));
        assert!(!Window { skip_taskbar: true, ..window(under) }.covers(None, pill), "the desktop and panels");
        assert!(!Window { ready: false, ..window(under) }.covers(None, pill));
        let second = Window { desktops: vec!["two".into()], ..window(under) };
        assert!(!second.covers(Some("one"), pill) && second.covers(Some("two"), pill));
        assert!(second.covers(None, pill), "an unknown desktop counts all");
        assert!(window(under).covers(Some("one"), pill), "on every desktop");
    }

    fn id(s: &str) -> Option<&str> {
        Some(s)
    }

    /// The first desktop activated, each screen told its own.
    fn told(outputs: &[(&str, &str)]) -> Windows {
        let outputs = outputs.iter().map(|&(o, d)| (o.into(), d.into())).collect();
        Windows { desktop: Some("one".into()), outputs, ..Default::default() }
    }

    #[test]
    fn a_screen_shows_the_desktop_it_was_told_until_that_goes() {
        let mut windows = told(&[("A", "two")]);
        assert_eq!((windows.current(id("A")), windows.current(id("B")), windows.current(None)), (id("two"), id("one"), id("one")));
        windows.forget_desktop("two");
        assert_eq!(windows.current(id("A")), id("one"));
    }

    #[test]
    fn every_desktop_on_a_screen_that_is_there_is_shown() {
        let windows = told(&[("A", "two"), ("B", "three"), ("gone", "four")]);
        assert_eq!(windows.shown_desktops(&["A".into(), "B".into()]), ["three", "two"]);
        assert_eq!(windows.shown_desktops(&["C".into()]), ["one"], "not told");
        assert!(Windows::default().shown_desktops(&["A".into()]).is_empty());
    }

    #[test]
    fn occupied_counts_this_screens_windows_only_with_separate_desktops() {
        let [left, right] = [[0, 0, 1000, 800], [1000, 0, 1000, 800]];
        let window = Window { ready: true, rect: [900, 100, 400, 300], desktops: vec!["two".into()], ..Default::default() };
        let mut windows = Windows { list: vec![window], screen: Some(left), ..Default::default() };
        assert!(windows.occupied("two"), "shared desktops count every screen");
        windows.per_screen = true;
        assert!(!windows.occupied("two"), "its centre is on the other");
        windows.screen = Some(right);
        assert!(windows.occupied("two"));
        windows.screen = None;
        assert!(windows.occupied("two"), "an unknown screen counts all");
    }

    #[test]
    fn a_moved_window_is_news_only_when_it_changes_screen() {
        let mut window = Window { rect: [100, 100, 200, 200], ..Default::default() };
        let left = Some([0, 0, 1000, 800]);
        assert!(!window.moved([300, 100, 200, 200], left));
        assert!(window.moved([1300, 100, 200, 200], left));
        assert!(!window.moved([1400, 100, 200, 200], left));
        assert!(!window.moved([100, 100, 200, 200], None), "one set of dots for all screens");
    }

    #[test]
    fn a_pill_is_covered_on_its_own_screens_desktop() {
        let mut windows = told(&[("A", "two")]);
        windows.list.push(Window { ready: true, rect: [0, 0, 2000, 800], desktops: vec!["two".into()], ..Default::default() });
        let pill = [100, 700, 200, 40];
        assert!(windows.cover(pill, id("A")) && !windows.cover(pill, id("B")));
    }

    #[test]
    fn a_dragged_window_moves_to_the_desktop_shown() {
        let on = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(moves(&on(&["two"]), Some("one")), (Some("one"), &on(&["two"])[..]));
        assert_eq!(moves(&on(&["two", "three"]), Some("one")), (Some("one"), &on(&["two", "three"])[..]));
        for (there, to) in [(on(&[]), Some("one")), (on(&["one"]), Some("one")), (on(&["two", "one"]), Some("one")), (on(&["two"]), None)] {
            assert_eq!(moves(&there, to), (None, &[][..]), "{there:?} {to:?}");
        }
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

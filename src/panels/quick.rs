//! Quick settings, what the system pill grows into, after Smooth's (crates/shell/src/views/quick.rs
//! and ui.rs, by fursonek, GPL-3.0): wide tiles, sliders, a page each for sound, Wi-Fi, Bluetooth, screen,
//! battery, the phone, drives, keyboard layouts and the weather. Here too is what connects it and the tray flyout to the panels. `Quick` itself and
//! `Layout` know nothing of Wayland.
use crate::Pill;
use crate::launcher::apps::Catalog;
use crate::services::bluetooth::Kind as Device;
use crate::paint::ease::{Move, NOTCH, SWITCH, Scene, Stage};
use crate::panels::edit::Field;
use crate::panels::home::{Effect, Key};
use crate::services::pairing::{self, Stage as Pairing};
use crate::panels::panel::{self, Content, Env, MENU_ZOOM, From, Kind, Pointer, Reply};
use crate::services::phone::{self, Row as PhoneRow};
use crate::pills::place::Place;
use crate::services::system::{self, Command, Display, Failure, Network, Page, Profile, Secret, Session, State};
use crate::paint::text::Font;
use crate::paint::ui::{self, Align, Brush, Icon, TextBox, label, white};
use crate::services::weather::{self, Search};
use crate::{panels::flyout, paint::icons, services::tray};
use resvg::tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform};
use smithay_client_toolkit::activation::RequestData;
use smithay_client_toolkit::seat::pointer::CursorIcon;
use smithay_client_toolkit::shell::WaylandSurface;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::sync::Mutex;

/// Smooth's sizes, at zoom 1.
pub const WIDTH: f32 = 384.0;
const PAD: f32 = 16.0;
const TITLE: f32 = ui::HEAD / MENU_ZOOM;
const TEXT: f32 = ui::TEXT / MENU_ZOOM;
const SMALL: f32 = ui::SMALL / MENU_ZOOM;
/// The tallest a page gets, and the height of the Wi-Fi page, whose list comes and goes.
const TALLEST: f32 = 620.0;
const WIFI_TALL: f32 = 440.0;
/// Under a page's head.
const HEAD: f32 = 64.0;
/// What the warmth slider spans, in kelvin; warmer to the right.
const WARM: (f32, f32) = (6500.0, 1000.0);
/// One step of the wheel or of an arrow on a slider.
const STEP: f32 = 0.05;
/// Text on the accent colour.
pub const INK: [f32; 4] = [0.07, 0.07, 0.11, 0.95];
const WARNING: [f32; 4] = [1.0, 0.71, 0.33, 1.0];
/// Room kept for a password, so that typing does not leave copies of it behind.
const PASSWORD_ROOM: usize = 2048;

/// What the content of these panels asks of the pill, which can block or lives outside it.
#[derive(Debug)]
pub enum Action {
    System(Command),
    Tray(tray::Command),
    /// The calls that say where they were made: `at` is a point of the content.
    Activate { key: String, at: (f32, f32) },
    Secondary { key: String, at: (f32, f32) },
    Menu { key: String, at: (f32, f32) },
    Launch(&'static [&'static str]),
    Close,
}

/// Makes a picture of an icon, `u32` pixels a side.
pub type Pictures<'a> = dyn FnMut(&tray::Icon, u32) -> Option<Arc<Pixmap>> + 'a;

pub fn hash(value: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

pub fn text<I>(rect: [f32; 4], text: impl Into<String>, size: f32, bold: bool, align: Align, color: [f32; 4]) -> ui::El<I> {
    ui::El { rect, label: label(text, size, bold, align, color), ..Default::default() }
}

pub fn plate<I>(rect: [f32; 4], radius: f32, fill: [f32; 4]) -> ui::El<I> {
    ui::El { rect, radius, fill: Some(fill), ..Default::default() }
}

pub fn glyph<I>(rect: [f32; 4], icon: Icon, size: f32, color: [f32; 4]) -> ui::El<I> {
    ui::El { rect, icon: Some((icon, size, color)), ..Default::default() }
}

/// A round button with an icon.
pub fn round<I>(rect: [f32; 4], id: I, icon: Icon, size: f32, color: [f32; 4]) -> ui::El<I> {
    ui::El { rect, radius: rect[3] / 2.0, icon: Some((icon, size, color)), id: Some(id), ..Default::default() }
}

/// The elements of a panel in its own pixels: a head and a foot that stay, and between them a
/// list that scrolls when it is longer than its view.
pub struct Layout<I> {
    pub fixed: Vec<ui::El<I>>,
    /// Where the foot starts in `fixed`, for the order of the keyboard.
    pub foot: usize,
    /// In the pixels of the view, scrolled already.
    pub list: Vec<ui::El<I>>,
    pub view: [f32; 4],
    pub size: (f32, f32),
    /// How far the list is scrolled and how tall it is.
    pub scroll: f32,
    pub tall: f32,
}

impl<I> Default for Layout<I> {
    fn default() -> Layout<I> {
        Layout { fixed: Vec::new(), foot: 0, list: Vec::new(), view: [0.0; 4], size: (0.0, 0.0), scroll: 0.0, tall: 0.0 }
    }
}

impl<I: Copy + PartialEq> Layout<I> {
    /// Make a layout in units of zoom 1 into one at `z`, its list scrolled by `scroll` units,
    /// which is kept inside what there is to scroll. `tall` is the height of the whole list.
    pub fn finish(&mut self, z: f32, scroll: &mut f32, tall: f32) {
        *scroll = scroll.clamp(0.0, (tall - self.view[3]).max(0.0));
        (self.scroll, self.tall) = (*scroll * z, tall * z);
        for el in &mut self.list {
            el.rect[0] -= self.view[0];
        }
        for el in self.fixed.iter_mut().chain(&mut self.list) {
            el.rect = el.rect.map(|v| v * z);
            el.radius *= z;
            if let Some(label) = &mut el.label {
                label.size *= z;
            }
            if let Some(icon) = &mut el.icon {
                icon.1 *= z;
            }
            if let Some(field) = &mut el.field {
                field.size *= z;
            }
        }
        self.view = self.view.map(|v| v * z);
        self.size = (self.size.0 * z, self.size.1 * z);
    }

    fn in_view(&self, x: f32, y: f32) -> bool {
        let [vx, vy, w, h] = self.view;
        (vx..vx + w).contains(&x) && (vy..vy + h).contains(&y)
    }

    fn on_screen(&self, [x, y, w, h]: [f32; 4]) -> [f32; 4] {
        [x + self.view[0], y + self.view[1] - self.scroll, w, h]
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<(I, [f32; 4])> {
        if self.in_view(x, y) {
            return ui::hit(&self.list, x - self.view[0], y - self.view[1] + self.scroll).map(|(id, rect)| (id, self.on_screen(rect)));
        }
        ui::hit(&self.fixed, x, y)
    }

    /// Where the element with this id is now.
    pub fn rect(&self, id: I) -> Option<[f32; 4]> {
        let find = |list: &[ui::El<I>]| list.iter().find(|el| el.id == Some(id)).map(|el| el.rect);
        find(&self.fixed).or_else(|| find(&self.list).map(|rect| self.on_screen(rect)))
    }

    /// Move the focus along the Tab order, `step` places.
    pub fn next(&self, focus: Option<I>, step: isize) -> Option<I> {
        let ids: Vec<I> = self.fixed[..self.foot].iter().chain(&self.list).chain(&self.fixed[self.foot..]).filter(|el| !el.skip).filter_map(|el| el.id).collect();
        let n = ids.len() as isize;
        let at = focus.and_then(|f| ids.iter().position(|&id| id == f));
        let to = match at {
            Some(at) => (at as isize + step).rem_euclid(n.max(1)),
            None if step > 0 => 0,
            None => n - 1,
        };
        ids.get(to as usize).copied()
    }

    /// How far, in pixels, the list has to scroll for this element to be in view.
    pub fn reveal(&self, id: I) -> f32 {
        let Some(el) = self.list.iter().find(|el| el.id == Some(id)) else { return 0.0 };
        let [_, y, _, h] = el.rect;
        let y = y - self.scroll;
        if y < 0.0 { y } else { (y + h - self.view[3]).max(0.0) }
    }

    /// What the stage shows of it.
    pub fn scene(&self, page: (u64, usize)) -> Scene<'_, I> {
        Scene { size: self.size, fixed: &self.fixed, list: &self.list, tall: self.tall, view: self.view, scroll: self.scroll, over: &[], anchor: (0.0, 0.0), page, results: 0, below: 0.0 }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tile {
    Wifi,
    Bluetooth,
    Sound,
    Screen,
    Battery,
    Phone,
    Drives,
    Camera,
    Keyboard,
    Weather,
}

/// What can be clicked, dragged or focused. Rows are known by what they are of, not by their place.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Id {
    Tile(Tile),
    More(Tile),
    Brightness(u64),
    Volume,
    Mute,
    Lock,
    Settings,
    Power,
    Back,
    Switch,
    Output(u64),
    Input(u64),
    Mic,
    MicMute,
    Stream(u32),
    StreamMute(u32),
    Network(u64),
    Password,
    Show,
    Connect,
    Disconnect,
    Forget,
    Keep,
    ForgetNow,
    Refresh,
    NetworkSettings,
    Device(u64),
    /// Not to disconnect after all, and to go on with it.
    Stay,
    DisconnectNow,
    PairNew,
    Found(u64),
    PairYes,
    PairCancel,
    BluetoothSettings,
    Night,
    Warmth,
    DisplaySettings,
    Profile(Profile),
    PowerSettings,
    Session(Session),
    Drive(u64),
    Eject(u64),
    /// What to ask of the device with this hash.
    Phone(phone::Action, u64),
    PhoneApp,
    Layout(u32),
    City,
    /// A city found, by its place in the list.
    CityFound(u32),
    ChangeCity,
}

impl Id {
    fn slides(self) -> bool {
        matches!(self, Id::Brightness(_) | Id::Volume | Id::Mic | Id::Stream(_) | Id::Warmth)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum View {
    Main,
    Sound,
    Wifi,
    Bluetooth,
    /// The search for a new device.
    Pairing,
    Screen,
    Battery,
    Phone,
    Drives,
    Keyboard,
    Weather,
    Leave,
}

impl View {
    fn of(tile: Tile) -> View {
        match tile {
            Tile::Wifi => View::Wifi,
            Tile::Bluetooth => View::Bluetooth,
            Tile::Sound => View::Sound,
            Tile::Screen => View::Screen,
            Tile::Battery => View::Battery,
            Tile::Phone => View::Phone,
            Tile::Drives => View::Drives,
            Tile::Camera => View::Main,
            Tile::Keyboard => View::Keyboard,
            Tile::Weather => View::Weather,
        }
    }

    fn title(self) -> &'static str {
        match self {
            View::Main => "",
            View::Sound => "Sound",
            View::Wifi => "Wi-Fi",
            View::Bluetooth => "Bluetooth",
            View::Pairing => "Pair a new device",
            View::Screen => "Screen",
            View::Battery => "Battery",
            View::Phone => "Phone",
            View::Drives => "Drives",
            View::Keyboard => "Keyboard",
            View::Weather => "Weather",
            View::Leave => "Power",
        }
    }

    fn watched(self) -> Option<Page> {
        match self {
            View::Sound => Some(Page::Sound),
            View::Wifi => Some(Page::Wifi),
            View::Screen => Some(Page::Screen),
            View::Battery => Some(Page::Battery),
            View::Pairing => Some(Page::Pairing),
            View::Drives => Some(Page::Drives),
            View::Weather => Some(Page::Weather),
            View::Main | View::Bluetooth | View::Phone | View::Keyboard | View::Leave => None,
        }
    }
}

/// The network with something open under its row.
struct Row {
    ssid: Vec<u8>,
    /// Asking whether to forget it.
    forget: bool,
}

/// What is asked before a mouse or a keyboard is cut off.
#[derive(PartialEq)]
enum Confirm {
    /// Whether to disconnect the device with this id.
    Device(String),
    /// Whether to turn Bluetooth off.
    Off,
}

fn profile_name(profile: Profile) -> &'static str {
    match profile {
        Profile::PowerSaver => "Power saver",
        Profile::Balanced => "Balanced",
        Profile::Performance => "Performance",
    }
}

/// Minutes as "5h 12m".
fn span(minutes: u32) -> String {
    if minutes < 60 { format!("{minutes}m") } else { format!("{}h {}m", minutes / 60, minutes % 60) }
}

fn percent(value: f32) -> String {
    format!("{}%", (value * 100.0).round() as u32)
}

fn battery_state(battery: &system::Battery) -> &'static str {
    match (battery.charging, battery.full) {
        (true, _) => "Charging",
        (_, true) => "Fully charged",
        _ => "On battery",
    }
}

fn battery_icon(battery: &system::Battery) -> (Icon, [f32; 4]) {
    let low = battery.percent <= 20.0 && !battery.charging;
    (Icon::Battery { level: battery.percent / 100.0, charging: battery.charging }, if low { WARNING } else { white(0.95) })
}

fn signal(strength: u8) -> Icon {
    Icon::Wifi((strength / 25).clamp(1, 3))
}

/// The quick settings: what they show and what was done to them.
pub struct Quick {
    pub state: State,
    view: View,
    pub hover: Option<Id>,
    focus: Option<Id>,
    pressed: Option<Id>,
    /// The focus was given by the pointer: no ring until a key is used.
    quiet: bool,
    pub stage: Stage<Id>,
    /// The slider the pointer holds, and where it holds it: states that arrive do not move it.
    drag: Option<(Id, f32)>,
    row: Option<Row>,
    confirm: Option<Confirm>,
    password: Field,
    show: bool,
    /// The network a password was sent for, so that only then it can be called wrong.
    sent: Option<Vec<u8>>,
    /// What is typed to search for a city.
    city: Field,
    /// Choosing another city than the one there is.
    picking: bool,
    scroll: f32,
    zoom: f32,
    /// The most units of zoom 1 the screen has room for.
    room: f32,
    accent: [f32; 3],
    pub layout: Layout<Id>,
    /// Icons of the programs that play something, by name.
    art: HashMap<String, Option<Arc<Pixmap>>>,
    pub actions: Vec<Action>,
}

impl Drop for Quick {
    fn drop(&mut self) {
        self.forget_password();
    }
}

impl Quick {
    pub fn new(state: State, zoom: f32, room: f32) -> Quick {
        Quick {
            state,
            view: View::Main,
            hover: None,
            focus: None,
            pressed: None,
            quiet: false,
            stage: Stage::new(),
            drag: None,
            row: None,
            confirm: None,
            password: Field::default(),
            show: false,
            sent: None,
            city: Field::default(),
            picking: false,
            scroll: 0.0,
            zoom,
            room,
            accent: [0.6, 0.55, 1.0],
            layout: Layout::default(),
            art: HashMap::new(),
            actions: Vec::new(),
        }
    }

    fn page(&self) -> Option<Page> {
        self.view.watched()
    }

    fn wipe_fields(&mut self) {
        for el in &mut self.layout.list {
            if let Some(field) = &mut el.field {
                field.value.wipe();
            }
        }
    }

    fn forget_password(&mut self) {
        self.password.wipe();
        self.wipe_fields();
        self.show = false;
        self.sent = None;
    }

    fn close_row(&mut self) {
        (self.row, self.confirm) = (None, None);
        self.forget_password();
    }

    fn go(&mut self, view: View) {
        self.close_row();
        self.state.pairing = Default::default();
        self.view = view;
        self.scroll = 0.0;
        (self.hover, self.focus, self.drag, self.pressed) = (None, None, None, None);
        (self.picking, self.city) = (false, Field::default());
        if view == View::Weather && self.state.weather.as_ref().is_some_and(|w| w.city.is_none()) {
            self.focus = Some(Id::City);
        }
    }

    /// Whether the weather page asks for a city.
    fn choosing(&self) -> bool {
        self.picking || self.state.weather.as_ref().is_none_or(|w| w.city.is_none())
    }

    fn search_city(&mut self) {
        let query = self.city.text.trim().to_string();
        if let Some(weather) = &mut self.state.weather
            && !query.is_empty()
        {
            weather.search = Search::Searching;
            self.actions.push(Action::System(Command::SearchCity(query)));
        }
    }

    /// The field that has the keys.
    fn typed(&mut self) -> &mut Field {
        if self.focus == Some(Id::City) { &mut self.city } else { &mut self.password }
    }

    /// The panel turned round, to open or to close.
    pub fn turned(&mut self, open: bool) {
        (self.drag, self.pressed) = (None, None);
        if !open {
            self.close_row();
        }
    }

    /// A state arrived. `pictures` draws the icons of the programs that play.
    pub fn update(&mut self, state: State, pictures: &mut Pictures, scale: u32) {
        let typing = self.entering();
        self.state = state;
        // A code is asked for: the field takes the keys. No longer: what was typed goes.
        if self.view == View::Pairing && typing != self.entering() {
            self.forget_password();
            self.focus = None;
            if self.entering().is_some() {
                self.password.text.reserve(PASSWORD_ROOM);
                self.focus = Some(Id::Password);
            }
        }
        // Paired and connected: it is among the others now.
        if self.view == View::Pairing && self.attempt().is_some_and(|a| a.stage == Pairing::Done) {
            self.go(View::Bluetooth);
        }
        let asked = match &self.confirm {
            Some(Confirm::Device(id)) => self.state.bluetooth.as_ref().is_some_and(|b| b.on && b.devices.iter().any(|d| d.connected && d.id == *id)),
            Some(Confirm::Off) => self.typed_with(),
            None => true,
        };
        if !asked {
            self.confirm = None;
        }
        for stream in self.state.sound.iter().flat_map(|s| &s.streams) {
            if let Some(name) = &stream.icon
                && !self.art.contains_key(name)
            {
                let icon = tray::Icon::Name { name: name.clone(), theme_path: None };
                self.art.insert(name.clone(), pictures(&icon, (24.0 * self.zoom).round() as u32 * scale));
            }
        }
        // Joined: the row has done its work.
        let joined = self.row.as_ref().is_some_and(|row| self.sent.as_deref() == Some(&row.ssid[..]) && self.network(hash(&row.ssid)).is_some_and(|n| n.connected));
        if joined {
            self.close_row();
            self.focus = None;
        }
    }

    /// Whether a mouse or a keyboard is connected over Bluetooth, which turning it off would cut.
    fn typed_with(&self) -> bool {
        self.state.bluetooth.as_ref().is_some_and(|b| b.on && b.devices.iter().any(|d| d.connected && d.kind == Device::Input))
    }

    fn switch_bluetooth(&mut self) {
        if let Some(bluetooth) = &mut self.state.bluetooth {
            (bluetooth.on, bluetooth.failed) = (!bluetooth.on, false);
            let on = bluetooth.on;
            self.actions.push(Action::System(Command::Bluetooth(on)));
        }
    }

    fn attempt(&self) -> Option<&pairing::Attempt> {
        self.state.pairing.attempt.as_ref()
    }

    /// The device a code is asked for, and whether it is digits.
    fn entering(&self) -> Option<(String, bool)> {
        self.attempt().and_then(|a| match a.stage {
            Pairing::Enter { digits } => Some((a.id.clone(), digits)),
            _ => None,
        })
    }

    fn pair(&mut self, id: u64) {
        if self.attempt().is_some_and(|a| a.stage.busy()) {
            return;
        }
        let again = self.attempt().filter(|a| hash(&a.id) == id).map(|a| (a.id.clone(), a.name.clone(), a.kind));
        let Some((id, name, kind)) = self.state.pairing.found.iter().find(|d| hash(&d.id) == id).map(|d| (d.id.clone(), d.name.clone(), d.kind)).or(again) else { return };
        self.state.pairing.attempt = Some(pairing::Attempt { id: id.clone(), name, kind, stage: Pairing::Pairing });
        self.actions.push(Action::System(Command::Pair(id)));
    }

    /// Say yes to what the pairing asks.
    fn answer(&mut self) {
        let code = match self.attempt().map(|a| &a.stage) {
            Some(Pairing::Confirm(_) | Pairing::Authorize) => None,
            Some(&Pairing::Enter { digits }) if pairing::valid(digits, &self.password.text) => Some(Secret::new(self.password.text.clone())),
            _ => return,
        };
        self.forget_password();
        self.focus = None;
        if let Some(attempt) = &mut self.state.pairing.attempt {
            attempt.stage = Pairing::Pairing;
        }
        self.actions.push(Action::System(Command::PairAnswer(code)));
    }

    fn give_up_pairing(&mut self) {
        self.forget_password();
        self.focus = None;
        self.state.pairing.attempt = None;
        self.actions.push(Action::System(Command::PairCancel));
    }

    /// The displays in the order they are shown, the computer's own first.
    fn displays(&self) -> Vec<&Display> {
        let mut displays: Vec<&Display> = self.state.displays.iter().collect();
        displays.sort_by_key(|d| !d.internal);
        displays
    }

    fn network(&self, id: u64) -> Option<&Network> {
        self.state.wifi.as_ref()?.networks.iter().find(|n| hash(&n.id) == id)
    }

    fn joining(&self, ssid: &[u8]) -> bool {
        self.state.wifi.as_ref().is_some_and(|w| w.joining.as_deref() == Some(ssid))
    }

    fn failure(&self, ssid: &[u8]) -> Option<Failure> {
        let failed = self.state.wifi.as_ref()?.failed.as_ref();
        failed.filter(|f| f.0 == ssid && !self.joining(ssid)).map(|f| f.1)
    }

    /// Whether there is something under a network: when it was opened, and when a saved one could
    /// not be joined, whose password may have changed.
    fn opened(&self, network: &Network) -> bool {
        let chosen = self.row.as_ref().is_some_and(|r| r.ssid == network.id);
        let failed = network.known && !network.connected && self.failure(&network.id).is_some();
        (chosen && !(network.connected && self.joining(&network.id))) || failed
    }

    /// What a click on a network does, as Smooth: the one in use is not given up before somebody
    /// has seen what the button says, and one that is being joined is left alone.
    fn choose(&mut self, id: u64) {
        let Some(network) = self.network(id).cloned() else { return };
        if self.joining(&network.id) {
            return;
        }
        let again = self.row.as_ref().is_some_and(|r| r.ssid == network.id);
        self.close_row();
        if network.connected || (!network.known && (network.enterprise || network.secured)) {
            if !again {
                if !network.connected && !network.enterprise {
                    self.password.text.reserve(PASSWORD_ROOM);
                    self.focus = Some(Id::Password);
                }
                self.row = Some(Row { ssid: network.id, forget: false });
            }
        } else {
            self.actions.push(Action::System(Command::Connect { ssid: network.id, password: None }));
        }
    }

    fn join(&mut self) {
        if self.view == View::Pairing {
            return self.answer();
        }
        let Some(row) = &self.row else { return };
        if self.password.text.is_empty() || self.joining(&row.ssid) {
            return;
        }
        let password = Some(Secret::new(self.password.text.clone()));
        self.sent = Some(row.ssid.clone());
        // What was wrong before is not wrong yet this time.
        if let Some(wifi) = &mut self.state.wifi {
            (wifi.failed, wifi.joining) = (None, Some(row.ssid.clone()));
        }
        self.actions.push(Action::System(Command::Connect { ssid: row.ssid.clone(), password }));
    }

    fn value(&self, id: Id) -> Option<f32> {
        if let Some((held, value)) = self.drag
            && held == id
        {
            return Some(value);
        }
        let sound = self.state.sound.as_ref();
        match id {
            Id::Brightness(d) => self.state.displays.iter().find(|x| hash(&x.id) == d).map(|x| x.level),
            Id::Volume => sound.map(|s| if s.muted { 0.0 } else { s.volume }),
            Id::Mic => sound?.mic.map(|m| if m.muted { 0.0 } else { m.volume }),
            Id::Stream(n) => sound?.streams.iter().find(|s| s.id == n).map(|s| if s.muted { 0.0 } else { s.volume }),
            Id::Warmth => self.state.night.map(|n| (WARM.0 - n.temperature as f32) / (WARM.0 - WARM.1)),
            _ => None,
        }
        .map(|v| v.clamp(0.0, 1.0))
    }

    /// Show a new value at once and ask for it.
    fn set(&mut self, id: Id, value: f32) {
        let value = value.clamp(0.0, 1.0);
        let State { sound, displays, night, .. } = &mut self.state;
        let mut ask = |command| self.actions.push(Action::System(command));
        match id {
            Id::Brightness(d) => {
                if let Some(display) = displays.iter_mut().find(|x| hash(&x.id) == d) {
                    display.level = value;
                    ask(Command::Brightness(display.id.clone(), value));
                }
            }
            // Turning a muted one up is heard.
            Id::Volume => {
                if let Some(sound) = sound {
                    if sound.muted && value > 0.0 {
                        sound.muted = false;
                        ask(Command::Mute(false));
                    }
                    sound.volume = value;
                    ask(Command::SetVolume(value));
                }
            }
            Id::Mic => {
                if let Some(mic) = sound.as_mut().and_then(|s| s.mic.as_mut()) {
                    if mic.muted && value > 0.0 {
                        mic.muted = false;
                        ask(Command::MuteMic(false));
                    }
                    mic.volume = value;
                    ask(Command::SetMicVolume(value));
                }
            }
            Id::Stream(n) => {
                if let Some(stream) = sound.iter_mut().flat_map(|s| &mut s.streams).find(|s| s.id == n) {
                    if stream.muted && value > 0.0 {
                        stream.muted = false;
                        ask(Command::StreamMute(n, false));
                    }
                    stream.volume = value;
                    ask(Command::StreamVolume(n, value));
                }
            }
            Id::Warmth => {
                if let Some(night) = night {
                    night.temperature = ((WARM.0 - value * (WARM.0 - WARM.1)) / 100.0).round() as u32 * 100;
                    ask(Command::Warmth(night.temperature));
                }
            }
            _ => {}
        }
    }

    fn step(&mut self, id: Id, way: f32) {
        if let Some(value) = self.value(id) {
            self.set(id, value + way * STEP);
        }
    }

    fn act(&mut self, id: Id) -> Option<Effect> {
        let sound = self.state.sound.as_ref();
        let ask = |command| Action::System(command);
        match id {
            Id::Tile(Tile::Wifi) => match &mut self.state.wifi {
                Some(wifi) if wifi.present => {
                    wifi.enabled = !wifi.enabled;
                    let on = wifi.enabled;
                    self.actions.push(ask(Command::Wifi(on)));
                }
                // Only a cable: there is nothing to switch.
                _ => return self.launch(&["systemsettings", "kcm_networkmanagement"]),
            },
            Id::Tile(Tile::Bluetooth) => {
                if self.typed_with() {
                    let again = self.confirm == Some(Confirm::Off);
                    if self.view == View::Bluetooth {
                        self.close_row();
                    } else {
                        self.go(View::Bluetooth);
                    }
                    self.confirm = (!again).then_some(Confirm::Off);
                } else {
                    self.switch_bluetooth();
                }
            }
            Id::Device(n) => {
                let device = self.state.bluetooth.as_mut().and_then(|b| b.devices.iter_mut().find(|d| hash(&d.id) == n))?;
                if device.connected && device.kind == Device::Input {
                    let asked = Confirm::Device(device.id.clone());
                    let again = self.confirm.as_ref() == Some(&asked);
                    self.confirm = (!again).then_some(asked);
                } else if device.connected {
                    self.actions.push(ask(Command::BluetoothDisconnect(device.id.clone())));
                } else if !device.connecting {
                    (device.connecting, device.failed) = (true, false);
                    self.actions.push(ask(Command::BluetoothConnect(device.id.clone())));
                }
            }
            Id::Stay => self.confirm = None,
            Id::DisconnectNow => match self.confirm.take()? {
                Confirm::Device(id) => self.actions.push(ask(Command::BluetoothDisconnect(id))),
                Confirm::Off => self.switch_bluetooth(),
            },
            Id::PairNew => self.go(View::Pairing),
            Id::Found(n) => self.pair(n),
            Id::PairYes => self.answer(),
            Id::PairCancel => self.give_up_pairing(),
            Id::BluetoothSettings => return self.launch(&["systemsettings", "kcm_bluetooth"]),
            Id::Tile(Tile::Sound) | Id::Mute => {
                if let Some(sound) = &mut self.state.sound {
                    sound.muted = !sound.muted;
                    let muted = sound.muted;
                    self.actions.push(ask(Command::Mute(muted)));
                }
            }
            Id::Tile(Tile::Screen) => match &mut self.state.night {
                Some(night) if night.available => {
                    night.on = !night.on;
                    let on = night.on;
                    self.actions.push(ask(Command::Night(on)));
                }
                _ => self.go(View::Screen),
            },
            Id::Tile(Tile::Battery) => self.go(View::Battery),
            Id::More(tile) => self.go(View::of(tile)),
            Id::Night => return self.act(Id::Tile(Tile::Screen)),
            Id::Switch => return self.act(Id::Tile(if self.view == View::Bluetooth { Tile::Bluetooth } else { Tile::Wifi })),
            Id::Lock => {
                self.actions.push(ask(Command::Session(Session::Lock)));
                return Some(Effect::Close);
            }
            Id::Session(session) => {
                self.actions.push(ask(Command::Session(session)));
                return Some(Effect::Close);
            }
            Id::Settings => return self.launch(&["systemsettings"]),
            Id::NetworkSettings => return self.launch(&["systemsettings", "kcm_networkmanagement"]),
            Id::DisplaySettings => return self.launch(&["systemsettings", "kcm_kscreen"]),
            Id::PowerSettings => return self.launch(&["systemsettings", "kcm_powerdevilprofilesconfig"]),
            Id::Power => self.go(View::Leave),
            Id::Back => self.go(if self.view == View::Pairing { View::Bluetooth } else { View::Main }),
            Id::Output(n) | Id::Input(n) => {
                let sound = sound?;
                let output = matches!(id, Id::Output(_));
                let device = if output { &sound.outputs } else { &sound.inputs }.iter().find(|d| hash(&d.id) == n)?.id.clone();
                self.actions.push(ask(if output { Command::UseOutput(device) } else { Command::UseInput(device) }));
            }
            Id::MicMute => {
                if let Some(mic) = self.state.sound.as_mut().and_then(|s| s.mic.as_mut()) {
                    mic.muted = !mic.muted;
                    let muted = mic.muted;
                    self.actions.push(ask(Command::MuteMic(muted)));
                }
            }
            Id::StreamMute(n) => {
                if let Some(stream) = self.state.sound.iter_mut().flat_map(|s| &mut s.streams).find(|s| s.id == n) {
                    stream.muted = !stream.muted;
                    let muted = stream.muted;
                    self.actions.push(ask(Command::StreamMute(n, muted)));
                }
            }
            Id::Network(n) => self.choose(n),
            Id::Show => self.show = !self.show,
            Id::Connect => self.join(),
            Id::Disconnect => {
                self.close_row();
                self.actions.push(ask(Command::Disconnect));
            }
            Id::Forget | Id::Keep => {
                // Asked from a row that opened by itself after a failure, too.
                let failed = self.state.wifi.as_ref().and_then(|w| w.failed.as_ref()).map(|f| f.0.clone());
                let ssid = self.row.as_ref().map(|r| r.ssid.clone()).or(failed)?;
                self.row = Some(Row { ssid, forget: id == Id::Forget });
            }
            Id::ForgetNow => {
                let row = self.row.take()?;
                self.close_row();
                self.actions.push(ask(Command::Forget(row.ssid)));
            }
            Id::Refresh => self.actions.push(ask(Command::Scan)),
            Id::Profile(profile) => {
                if let Some(power) = &mut self.state.power {
                    power.active = profile;
                    self.actions.push(ask(Command::Profile(profile)));
                }
            }
            Id::Tile(Tile::Phone) => self.go(View::Phone),
            Id::Tile(Tile::Drives) => self.go(View::Drives),
            Id::Tile(Tile::Weather) => self.go(View::Weather),
            // To the next one.
            Id::Tile(Tile::Keyboard) => {
                let keyboard = self.state.keyboard.as_ref()?;
                let next = (keyboard.current + 1) % keyboard.layouts.len();
                return self.act(Id::Layout(next as u32));
            }
            Id::Tile(Tile::Camera) => {}
            Id::Layout(n) => {
                if let Some(keyboard) = &mut self.state.keyboard {
                    keyboard.current = n as usize;
                    self.actions.push(ask(Command::Layout(n)));
                }
            }
            // The worker says at once that it is busy, and drops a second click itself.
            Id::Drive(n) => {
                let drive = self.state.drives.list.iter().find(|d| hash(&d.id) == n)?.id.clone();
                self.actions.push(ask(Command::DriveOpen(drive)));
            }
            Id::Eject(n) => {
                let drive = self.state.drives.list.iter().find(|d| hash(&d.id) == n)?.drive.clone();
                self.actions.push(ask(Command::DriveEject(drive)));
            }
            Id::Phone(action, n) => {
                let device = self.state.phone.as_ref()?.devices.iter().find(|d| hash(&d.id) == n)?.id.clone();
                self.actions.push(ask(Command::Phone(action, device)));
            }
            Id::PhoneApp => return self.launch(&["kdeconnect-app"]),
            Id::ChangeCity => {
                self.picking = true;
                self.scroll = 0.0;
                self.focus = Some(Id::City);
            }
            Id::CityFound(n) => {
                let weather = self.state.weather.as_mut()?;
                let Search::Found(found) = &weather.search else { return None };
                let city = found.get(n as usize)?.clone();
                *weather = weather::Weather { city: Some(city.clone()), ..Default::default() };
                (self.picking, self.city, self.focus, self.scroll) = (false, Field::default(), None, 0.0);
                self.actions.push(ask(Command::City(city)));
            }
            Id::Brightness(_) | Id::Volume | Id::Mic | Id::Stream(_) | Id::Warmth | Id::Password | Id::City => {}
        }
        None
    }

    fn launch(&mut self, command: &'static [&'static str]) -> Option<Effect> {
        self.actions.push(Action::Launch(command));
        Some(Effect::Close)
    }

    pub fn key(&mut self, key: Key, shift: bool) -> Option<Effect> {
        self.quiet = false;
        let slider = self.focus.filter(|f| f.slides());
        let field = matches!(self.focus, Some(Id::Password | Id::City));
        match key {
            Key::Escape => {
                // Back first, then out.
                if self.row.is_some() || self.confirm.is_some() {
                    self.close_row();
                    self.focus = None;
                } else if self.view == View::Pairing {
                    if self.attempt().is_some_and(|a| a.stage.busy()) {
                        self.give_up_pairing();
                    } else {
                        self.go(View::Bluetooth);
                    }
                } else if self.view != View::Main {
                    self.go(View::Main);
                } else {
                    return Some(Effect::Close);
                }
            }
            Key::Tab => self.focus = self.layout.next(self.focus, if shift { -1 } else { 1 }),
            Key::Left | Key::Right if slider.is_some() => self.step(slider?, if key == Key::Left { -1.0 } else { 1.0 }),
            Key::Left | Key::Up if !field => self.focus = self.layout.next(self.focus, -1),
            Key::Right | Key::Down if !field => self.focus = self.layout.next(self.focus, 1),
            Key::Enter if self.focus == Some(Id::City) => self.search_city(),
            Key::Enter if field => self.join(),
            Key::Enter => return self.act(self.focus?),
            Key::Text(" ") if !field => return self.act(self.focus?),
            Key::Paste if field => return Some(Effect::Paste),
            // No copying or cutting out of a password.
            Key::Backspace if field => self.typed().backspace(),
            Key::Delete if field => self.typed().delete(),
            Key::Left if field => self.typed().left(shift),
            Key::Right if field => self.typed().right(shift),
            Key::Home | Key::Up if field => self.typed().home(shift),
            Key::End | Key::Down if field => self.typed().end(shift),
            Key::SelectAll if field => self.typed().select_all(),
            Key::Text(text) if field => self.typed().insert(text),
            _ => {}
        }
        if let Some(focus) = self.focus {
            self.scroll += self.layout.reveal(focus) / self.zoom;
        }
        None
    }

    pub fn paste(&mut self, text: &str) {
        if matches!(self.focus, Some(Id::Password | Id::City)) {
            self.typed().insert(text.trim_end_matches('\n'));
        }
    }

    pub fn pointer(&mut self, event: Pointer, (x, y): (f32, f32), inside: bool, font: Option<&Font>) -> Reply {
        let hit = self.layout.hit(x, y).filter(|_| inside && event != Pointer::Leave);
        let mut click = None;
        let mut dirty = false;
        match event {
            Pointer::Press { blocked } => {
                let hit = hit.filter(|_| !blocked);
                self.pressed = hit.map(|h| h.0);
                dirty = self.pressed.is_some();
                if let Some((id, rect)) = hit.filter(|h| h.0.slides()) {
                    let value = ui::slider_value(x, rect);
                    self.drag = Some((id, value));
                    self.set(id, value);
                    (self.focus, self.quiet) = (Some(id), true);
                }
            }
            Pointer::Move => {
                if let Some((id, old)) = self.drag
                    && let Some(rect) = self.layout.rect(id)
                {
                    let value = ui::slider_value(x, rect);
                    if value != old {
                        self.drag = Some((id, value));
                        self.set(id, value);
                        dirty = true;
                    }
                }
            }
            Pointer::Release => {
                if self.drag.take().is_some() {
                    dirty = true;
                } else if let Some((id, rect)) = hit.filter(|h| self.pressed == Some(h.0)) {
                    if matches!(id, Id::Password | Id::City) {
                        // The box holds what is shown, which may be dots: carry the place over.
                        let caret = font.and_then(|font| {
                            let el = self.layout.list.iter().find(|el| el.id == Some(id))?;
                            let field = el.field.as_ref()?;
                            let at = field.caret_at(x, rect, font);
                            Some(field.value.text[..at].chars().count())
                        });
                        self.focus = Some(id);
                        if let Some(chars) = caret {
                            let field = self.typed();
                            let at = field.text.char_indices().nth(chars).map_or(field.text.len(), |c| c.0);
                            field.place(at);
                        }
                        click = Some(None);
                    } else {
                        // The eye leaves the typing where it is.
                        if !(id == Id::Show && self.focus == Some(Id::Password)) {
                            self.focus = None;
                        }
                        click = Some(self.act(id));
                    }
                }
                dirty |= self.pressed.take().is_some();
            }
            Pointer::Button(_) | Pointer::Leave => {}
        }
        let hover = hit.map(|h| h.0);
        dirty |= self.hover != hover;
        self.hover = hover;
        let cursor = match hover {
            Some(Id::Password | Id::City) => CursorIcon::Text,
            Some(_) => CursorIcon::Pointer,
            None => CursorIcon::Default,
        };
        Reply { click, dirty, cursor }
    }

    /// The wheel over a slider steps it, over a long list scrolls it.
    pub fn wheel(&mut self, x: f32, y: f32, travel: f32) -> Option<bool> {
        if travel == 0.0 {
            return None;
        }
        if let Some((id, _)) = self.layout.hit(x, y).filter(|h| h.0.slides()) {
            self.step(id, -travel.signum());
            return Some(true);
        }
        let before = self.scroll;
        if self.layout.in_view(x, y) {
            self.scroll = (self.scroll + travel * 2.0).clamp(0.0, (self.layout.tall - self.layout.view[3]).max(0.0) / self.zoom);
            if travel.abs() < NOTCH {
                self.stage.follow();
            }
            return Some(self.scroll != before);
        }
        None
    }

    pub fn build(&mut self, accent: [f32; 3]) {
        self.accent = accent;
        self.wipe_fields();
        let mut layout = Layout::default();
        let tall = if self.view == View::Main { self.main(&mut layout) } else { self.sub_page(&mut layout) };
        layout.finish(self.zoom, &mut self.scroll, tall);
        self.layout = layout;
    }

    fn accent(&self, alpha: f32) -> [f32; 4] {
        [self.accent[0], self.accent[1], self.accent[2], alpha]
    }

    /// How far `id` is on its way to being on.
    fn lit(&self, id: Id, on: bool) -> f32 {
        self.stage.eases.toward(Move::Value(id), f32::from(u8::from(on)), SWITCH)
    }

    /// Where the slider of `id` stands: under the pointer at once, else on its way.
    fn level(&self, id: Id) -> f32 {
        let value = self.value(id).unwrap_or(0.0);
        if self.drag.is_some_and(|d| d.0 == id) {
            self.stage.eases.set(Move::Value(id), value);
        }
        self.stage.eases.toward(Move::Value(id), value, SWITCH)
    }

    /// A button with words; `primary` in the accent colour.
    fn button(&self, out: &mut Vec<ui::El<Id>>, rect: [f32; 4], id: Id, name: &str, primary: bool) {
        let (fill, ink) = if primary { (self.accent(1.0), INK) } else { (white(0.11), white(0.95)) };
        let radius = (rect[3] / 2.0).min(12.0);
        out.push(ui::El { rect, radius, fill: Some(fill), label: label(name, TEXT, true, Align::Centre, ink), id: Some(id), ..Default::default() });
    }

    /// A slider with its icon inside and its value at the far end.
    fn slider(&self, out: &mut Vec<ui::El<Id>>, rect: [f32; 4], id: Id, icon: Icon, reading: String) {
        let value = self.level(id);
        let [x, y, w, h] = rect;
        out.push(ui::El { rect, radius: h / 2.0, slider: Some(value), icon: Some((icon, 16.0, INK)), id: Some(id), ..Default::default() });
        // The fill reaches into the reading near the end, which changes its colour there.
        let filled = h + (w - h) * value;
        let ink = if filled > w - 30.0 { INK } else { white(0.92) };
        out.push(text([x + w - 90.0, y, 76.0, h], reading, TEXT, true, Align::Right, ink));
    }

    /// A switch at the right end of `rect`.
    fn switch(&self, out: &mut Vec<ui::El<Id>>, [x, y, w, h]: [f32; 4], id: Id, on: bool) {
        let track = [x + w - 40.0, y + h / 2.0 - 11.0, 40.0, 22.0];
        let t = self.lit(id, on);
        out.push(plate(track, 11.0, mix(white(0.17), self.accent(1.0), t)));
        out.push(plate([track[0] + 3.0 + 18.0 * t, track[1] + 3.0, 16.0, 16.0], 8.0, mix(white(0.92), INK, t)));
        out.push(ui::El { rect: track, radius: 11.0, id: Some(id), ..Default::default() });
    }

    /// The tiles there is something for, in their order.
    fn tiles(&self) -> Vec<(Tile, Icon, &'static str, String, bool, bool)> {
        let mut tiles = Vec::new();
        if let Some(wifi) = self.state.wifi.as_ref().filter(|w| w.present || w.wired) {
            let connected = wifi.networks.iter().find(|n| n.connected);
            let wired = || "Wired connection".to_string();
            let (title, sub, on) = if !wifi.present {
                ("Network", wired(), true)
            } else if !wifi.enabled {
                ("Wi-Fi", if wifi.wired { wired() } else { "Off".into() }, false)
            } else {
                let name = connected.map(|n| n.ssid.clone()).unwrap_or_else(|| if wifi.wired { wired() } else { "Not connected".into() });
                ("Wi-Fi", name, true)
            };
            let icon = match connected {
                _ if !wifi.present => Icon::Wired,
                _ if !wifi.enabled => Icon::WifiOff,
                Some(network) => signal(network.strength),
                None => Icon::Wifi(3),
            };
            tiles.push((Tile::Wifi, icon, title, sub, on, wifi.present));
        }
        if let Some(bluetooth) = &self.state.bluetooth {
            let connected: Vec<_> = bluetooth.devices.iter().filter(|d| d.connected).collect();
            let sub = match connected[..] {
                _ if bluetooth.failed => "Can't turn on".to_string(),
                _ if !bluetooth.on => "Off".into(),
                [] if bluetooth.devices.is_empty() => "On".into(),
                [] => "Not connected".into(),
                [one] => one.name.clone(),
                _ => format!("{} devices", connected.len()),
            };
            let icon = if bluetooth.on { Icon::Bluetooth } else { Icon::BluetoothOff };
            tiles.push((Tile::Bluetooth, icon, "Bluetooth", sub, bluetooth.on, true));
        }
        if let Some(sound) = &self.state.sound {
            let output = sound.outputs.iter().find(|d| d.active);
            let icon = if output.is_some_and(|d| d.headphones) { Icon::Headphones } else { Icon::Speaker };
            let sub = output.map_or("No output".into(), |d| d.description.clone());
            tiles.push((Tile::Sound, icon, "Sound", sub, !sound.muted && output.is_some(), true));
        }
        let night = self.state.night.filter(|n| n.available);
        if night.is_some() || !self.state.displays.is_empty() {
            let sub = match night {
                Some(night) if night.on => "Night light on".to_string(),
                Some(_) => "Night light off".to_string(),
                None => "Brightness".to_string(),
            };
            let icon = if night.is_some() { Icon::Moon } else { Icon::Screen };
            tiles.push((Tile::Screen, icon, "Screen", sub, night.is_some_and(|n| n.on), true));
        }
        let profile = self.state.power.as_ref().map(|p| p.active);
        if self.state.battery.is_some() || profile.is_some() {
            let saver = profile == Some(Profile::PowerSaver);
            let icon = match (&self.state.battery, saver) {
                (_, true) => Icon::Leaf,
                (Some(battery), _) => battery_icon(battery).0,
                _ => Icon::Speed,
            };
            let sub = match (profile, &self.state.battery) {
                (Some(profile), _) => profile_name(profile).to_string(),
                (None, Some(b)) => format!("{}% · {}", b.percent.round(), battery_state(b)),
                _ => String::new(),
            };
            let title = if self.state.battery.is_some() { "Battery" } else { "Power" };
            tiles.push((Tile::Battery, icon, title, sub, saver, true));
        }
        if let Some(phone) = &self.state.phone {
            let connected = phone.connected();
            let sub = connected.map_or("Not connected".into(), |d| match d.battery {
                Some((charge, _)) => format!("{} · {charge}%", d.name),
                None => d.name.clone(),
            });
            tiles.push((Tile::Phone, Icon::Phone, "Phone", sub, connected.is_some(), true));
        }
        let drives = &self.state.drives.list;
        if let Some(first) = drives.first() {
            let sub = if drives.len() == 1 { first.name.clone() } else { format!("{} drives", drives.len()) };
            tiles.push((Tile::Drives, Icon::Usb, "Drives", sub, false, true));
        }
        if !self.state.camera.is_empty() {
            let sub = format!("In use by {}", self.state.camera.join(", "));
            tiles.push((Tile::Camera, Icon::Camera, "Camera", sub, true, false));
        }
        if let Some(keyboard) = &self.state.keyboard {
            let sub = keyboard.layouts.get(keyboard.current).map(|l| l.1.clone()).unwrap_or_default();
            tiles.push((Tile::Keyboard, Icon::Keyboard, "Keyboard", sub, false, true));
        }
        if let Some(weather) = &self.state.weather {
            let (icon, sub) = match (&weather.city, &weather.forecast) {
                (Some(city), Some(now)) => (weather::icon(now.code, now.daylight), format!("{}° {} · {}", now.temperature, weather::sky(now.code), city.name)),
                (Some(city), None) => (Icon::Cloud, city.name.clone()),
                (None, _) => (Icon::Cloud, "Choose a city".into()),
            };
            tiles.push((Tile::Weather, icon, "Weather", sub, false, true));
        }
        tiles
    }

    fn main(&self, layout: &mut Layout<Id>) -> f32 {
        let out = &mut layout.fixed;
        let inner = WIDTH - PAD * 2.0;
        let mut y = PAD;
        let tiles = self.tiles();
        for row in tiles.chunks(2) {
            // One without a neighbour has the row for itself.
            let w = (inner - 8.0 * (row.len() - 1) as f32) / row.len() as f32;
            for (i, (tile, icon, title, sub, on, switches)) in row.iter().enumerate() {
                let x = PAD + i as f32 * (w + 8.0);
                let t = self.lit(Id::Tile(*tile), *on);
                let fill = mix(white(0.07), self.accent(0.24), t);
                // The camera's only says who has it.
                let id = (*tile != Tile::Camera).then_some(Id::Tile(*tile));
                let body = ui::El { rect: [x, y, w, 62.0], radius: 16.0, fill: Some(fill), id, ..Default::default() };
                out.push(body);
                let circle = [x + 11.0, y + 13.0, 36.0, 36.0];
                out.push(plate(circle, 18.0, mix(white(0.13), self.accent(1.0), t)));
                out.push(glyph(circle, *icon, 16.0, mix(white(0.95), INK, t)));
                let more = *switches;
                let wide = w - 57.0 - if more { 35.0 } else { 11.0 };
                out.push(text([x + 57.0, y + 13.0, wide, 18.0], *title, TEXT, true, Align::Left, white(0.96)));
                out.push(text([x + 57.0, y + 32.0, wide, 16.0], sub.clone(), SMALL, false, Align::Left, white(0.62)));
                if more {
                    // One rect for both, as far from the tile's top, end and bottom, its corners
                    // following the tile's.
                    let button = [x + w - 33.0, y + 5.0, 28.0, 52.0];
                    out.push(glyph(button, Icon::Right, 9.0, white(0.6)));
                    out.push(ui::El { rect: button, radius: 11.0, id: Some(Id::More(*tile)), ..Default::default() });
                }
            }
            y += 70.0;
        }
        if !tiles.is_empty() {
            y += 4.0;
        }
        let displays = self.displays();
        // shortcut: the main panel does not scroll; past some five displays, move them to a list.
        for display in &displays {
            if displays.len() > 1 {
                out.push(text([PAD + 4.0, y - 2.0, inner - 8.0, 20.0], display.label.clone(), SMALL, true, Align::Left, white(0.62)));
                y += 20.0;
            }
            let id = Id::Brightness(hash(&display.id));
            self.slider(out, [PAD, y, inner, 38.0], id, Icon::Sun, percent(self.value(id).unwrap_or(0.0)));
            y += 48.0;
        }
        if let Some(sound) = &self.state.sound {
            let value = self.value(Id::Volume).unwrap_or(0.0);
            let (icon, reading) = if sound.muted { (Icon::VolumeMuted, "Muted".to_string()) } else { (volume_icon(value), percent(value)) };
            self.slider(out, [PAD, y, inner, 38.0], Id::Volume, icon, reading);
            y += 48.0;
        }
        layout.foot = out.len();
        if let Some(battery) = &self.state.battery {
            let (icon, color) = battery_icon(battery);
            out.push(glyph([PAD, y, 24.0, 36.0], icon, 18.0, color));
            let left = battery.minutes.map(|m| format!(" · {}", span(m))).unwrap_or_default();
            out.push(text([PAD + 30.0, y, 170.0, 36.0], format!("{}%{left}", battery.percent.round()), TEXT, false, Align::Left, white(0.62)));
        }
        for (i, (id, icon)) in [(Id::Lock, Icon::Lock), (Id::Settings, Icon::Settings), (Id::Power, Icon::Power)].into_iter().enumerate() {
            out.push(round([WIDTH - PAD - 36.0 * (3 - i) as f32, y, 36.0, 36.0], id, icon, 15.0, white(0.68)));
        }
        layout.size = (WIDTH, y + 36.0 + PAD);
        0.0
    }

    /// A page: its head, what is below and its list. Returns the height of the list.
    fn sub_page(&self, layout: &mut Layout<Id>) -> f32 {
        let inner = WIDTH - PAD * 2.0;
        let out = &mut layout.fixed;
        out.push(round([PAD + 1.0, PAD + 2.0, 32.0, 32.0], Id::Back, Icon::Back, 14.0, white(0.68)));
        out.push(text([PAD + 42.0, PAD, inner - 90.0, 36.0], self.view.title(), TITLE, true, Align::Left, white(0.96)));
        let wifi = self.state.wifi.as_ref().filter(|w| w.present);
        if self.view == View::Wifi
            && let Some(wifi) = wifi
        {
            self.switch(out, [PAD, PAD, inner, 36.0], Id::Switch, wifi.enabled);
        }
        if self.view == View::Bluetooth
            && let Some(bluetooth) = &self.state.bluetooth
        {
            self.switch(out, [PAD, PAD, inner, 36.0], Id::Switch, bluetooth.on);
        }
        let mut list = Vec::new();
        let (tall, below) = match self.view {
            View::Sound => (self.sound(&mut list), 0.0),
            View::Wifi => (self.wifi(&mut list), 46.0),
            View::Bluetooth => (self.bluetooth(&mut list), 46.0),
            View::Pairing => (self.pairing(&mut list), 46.0),
            View::Screen => (self.screen(&mut list), 46.0),
            View::Battery => (self.battery(&mut list), 46.0),
            View::Phone => (self.phone(&mut list), if self.state.phone.as_ref().is_some_and(|p| p.app) { 46.0 } else { 0.0 }),
            View::Drives => (self.drives(&mut list), 0.0),
            View::Keyboard => (self.keyboard(&mut list), 0.0),
            View::Weather => (self.weather(&mut list), if self.choosing() { 0.0 } else { 46.0 }),
            View::Leave | View::Main => (self.leave(&mut list), 0.0),
        };
        layout.foot = out.len();
        let cap = TALLEST.min(self.room);
        let most = cap - HEAD - below - PAD;
        let steady = matches!(self.view, View::Wifi | View::Pairing);
        let view = if steady { WIFI_TALL.min(cap) - HEAD - below - PAD } else { tall.min(most) };
        // What is added to the positions below puts the list's own top at the view's.
        for el in &mut list {
            el.rect[1] += HEAD;
        }
        layout.view = [0.0, HEAD, WIDTH, view];
        layout.list = list;
        // `finish` wants them relative to the view.
        for el in &mut layout.list {
            el.rect[1] -= HEAD;
        }
        let y = HEAD + view + 10.0;
        let out = &mut layout.fixed;
        match self.view {
            View::Wifi => {
                let mut left = PAD;
                if wifi.is_some_and(|w| w.enabled) {
                    self.button(out, [PAD, y, 132.0, 36.0], Id::Refresh, "Refresh", false);
                    left += 140.0;
                }
                self.button(out, [left, y, WIDTH - PAD - left, 36.0], Id::NetworkSettings, "Network settings", false);
            }
            View::Bluetooth | View::Pairing => {
                let mut left = PAD;
                if self.view == View::Bluetooth && self.state.bluetooth.as_ref().is_some_and(|b| b.on) {
                    self.button(out, [PAD, y, 172.0, 36.0], Id::PairNew, "Pair a new device", false);
                    left += 180.0;
                }
                self.button(out, [left, y, WIDTH - PAD - left, 36.0], Id::BluetoothSettings, "Bluetooth settings", false);
            }
            View::Screen => self.button(out, [PAD, y, inner, 36.0], Id::DisplaySettings, "Display settings", false),
            View::Battery => self.button(out, [PAD, y, inner, 36.0], Id::PowerSettings, "Power settings", false),
            View::Phone if below > 0.0 => self.button(out, [PAD, y, inner, 36.0], Id::PhoneApp, "Open KDE Connect", false),
            View::Weather if below > 0.0 => self.button(out, [PAD, y, inner, 36.0], Id::ChangeCity, "Change city", false),
            _ => {}
        }
        layout.size = (WIDTH, HEAD + view + below + PAD);
        tall
    }

    fn nothing(list: &mut Vec<ui::El<Id>>, icon: Icon, words: &str, height: f32) -> f32 {
        list.push(glyph([PAD, height / 2.0 - 34.0, WIDTH - PAD * 2.0, 30.0], icon, 26.0, white(0.4)));
        list.push(text([PAD, height / 2.0 + 4.0, WIDTH - PAD * 2.0, 20.0], words, TEXT, false, Align::Centre, white(0.6)));
        height
    }

    /// A row of two lines with an icon.
    fn item(list: &mut Vec<ui::El<Id>>, y: f32, id: Option<Id>, icon: Icon, name: &str, (words, color): (String, [f32; 4]), room: f32) {
        let inner = WIDTH - PAD * 2.0;
        let top = y + 2.0;
        list.push(ui::El { rect: [PAD, top, inner, 44.0], radius: 12.0, fill: Some(white(0.07)), id, ..Default::default() });
        list.push(glyph([PAD + 12.0, top, 20.0, 44.0], icon, 16.0, white(0.95)));
        let (x, w) = (PAD + 44.0, inner - 56.0 - room);
        list.push(text([x, top + 4.0, w, 20.0], name, TEXT, true, Align::Left, white(0.96)));
        list.push(text([x, top + 23.0, w, 16.0], words, SMALL, false, Align::Left, color));
    }

    fn drives(&self, list: &mut Vec<ui::El<Id>>) -> f32 {
        let inner = WIDTH - PAD * 2.0;
        let drives = &self.state.drives;
        let mut y = 0.0;
        if let Some((words, good)) = &drives.notice {
            let color = if *good { white(0.96) } else { WARNING };
            list.push(text([PAD + 4.0, y, inner - 8.0, 28.0], words.clone(), TEXT, true, Align::Left, color));
            y += 34.0;
        } else if drives.list.is_empty() {
            return Self::nothing(list, Icon::Usb, "No drives", 160.0);
        }
        for drive in &drives.list {
            let size = drive.size as f64;
            let size = if size >= 1e12 { format!("{:.1} TB", size / 1e12) } else if size >= 1e9 { format!("{:.1} GB", size / 1e9) } else { format!("{:.0} MB", size / 1e6) };
            let status = if drive.ejecting { "Ejecting…".into() } else if drive.opening { "Opening…".into() } else { size };
            let busy = drive.ejecting || drive.opening;
            let n = hash(&drive.id);
            Self::item(list, y, (!busy).then_some(Id::Drive(n)), Icon::Usb, &drive.name, (status, white(0.62)), 36.0);
            if !busy {
                list.push(round([PAD + inner - 40.0, y + 7.0, 34.0, 34.0], Id::Eject(n), Icon::Eject, 13.0, white(0.85)));
            }
            y += 48.0;
        }
        y
    }

    fn phone(&self, list: &mut Vec<ui::El<Id>>) -> f32 {
        let inner = WIDTH - PAD * 2.0;
        let devices = self.state.phone.as_ref().map(|p| &p.devices[..]).unwrap_or_default();
        if devices.is_empty() {
            return Self::nothing(list, Icon::Phone, "No devices", 160.0);
        }
        let mut y = 0.0;
        for device in devices {
            let row = device.row();
            let charge = device.battery.map(|(c, charging)| format!(" · {c}%{}", if charging { ", charging" } else { "" })).unwrap_or_default();
            let status = match row {
                PhoneRow::Asking => format!("Wants to pair · {}", device.key),
                PhoneRow::Requested => format!("Confirm on the device · {}", device.key),
                PhoneRow::Ready => format!("Connected{charge}"),
                PhoneRow::Away => "Not connected".into(),
                PhoneRow::Unpaired => "Not paired".into(),
            };
            Self::item(list, y, None, Icon::Phone, &device.name, (status, white(0.62)), 0.0);
            y += 50.0;
            use phone::Action::{Accept, Browse, Clipboard, Pair, Reject, Ring};
            let buttons: Vec<(phone::Action, &str)> = match row {
                PhoneRow::Ready => [(device.ring, Ring, "Ring"), (device.browse, Browse, "Browse files"), (device.clipboard, Clipboard, "Send clipboard")].into_iter().filter(|b| b.0).map(|b| (b.1, b.2)).collect(),
                PhoneRow::Asking => vec![(Accept, "Accept"), (Reject, "Reject")],
                PhoneRow::Unpaired => vec![(Pair, "Pair")],
                PhoneRow::Requested | PhoneRow::Away => Vec::new(),
            };
            if buttons.is_empty() {
                continue;
            }
            let w = (inner - 8.0 * (buttons.len() - 1) as f32) / buttons.len() as f32;
            for (i, (action, name)) in buttons.into_iter().enumerate() {
                self.button(list, [PAD + i as f32 * (w + 8.0), y, w, 36.0], Id::Phone(action, hash(&device.id)), name, action == Accept);
            }
            y += 44.0;
        }
        y
    }

    fn keyboard(&self, list: &mut Vec<ui::El<Id>>) -> f32 {
        let inner = WIDTH - PAD * 2.0;
        let Some(keyboard) = &self.state.keyboard else { return Self::nothing(list, Icon::Keyboard, "One layout", 160.0) };
        let mut y = 0.0;
        for (i, (short, long)) in keyboard.layouts.iter().enumerate() {
            let id = Id::Layout(i as u32);
            let active = i == keyboard.current;
            let fill = mix(white(0.07), self.accent(0.22), self.lit(id, active));
            list.push(ui::El { rect: [PAD, y + 2.0, inner, 40.0], radius: 12.0, fill: Some(fill), id: Some(id), ..Default::default() });
            list.push(text([PAD + 12.0, y + 2.0, 32.0, 40.0], short.clone(), TEXT, true, Align::Left, white(0.85)));
            list.push(text([PAD + 48.0, y + 2.0, inner - 86.0, 40.0], long.clone(), TEXT, active, Align::Left, white(0.96)));
            if active {
                list.push(glyph([PAD + inner - 34.0, y + 2.0, 20.0, 40.0], Icon::Check, 12.0, self.accent(1.0)));
            }
            y += 44.0;
        }
        y
    }

    fn weather(&self, list: &mut Vec<ui::El<Id>>) -> f32 {
        let inner = WIDTH - PAD * 2.0;
        let Some(weather) = &self.state.weather else { return Self::nothing(list, Icon::Cloud, "No weather", 160.0) };
        let note = |list: &mut Vec<ui::El<Id>>, y: f32, words: &str| list.push(text([PAD, y, inner, 28.0], words, SMALL, false, Align::Centre, white(0.5)));
        let mut y = 0.0;
        match &weather.city {
            Some(city) if !self.choosing() => {
                list.push(text([PAD + 4.0, y, inner, 22.0], city.name.clone(), TEXT, true, Align::Left, white(0.96)));
                y += 26.0;
                match &weather.forecast {
                    Some(now) => {
                        list.push(glyph([PAD, y, 56.0, 48.0], weather::icon(now.code, now.daylight), 32.0, white(0.95)));
                        list.push(text([PAD + 64.0, y, 90.0, 48.0], format!("{}°", now.temperature), 30.0, true, Align::Left, white(0.97)));
                        list.push(text([PAD + 160.0, y, inner - 164.0, 48.0], weather::sky(now.code), TEXT, false, Align::Right, white(0.62)));
                        y += 56.0;
                        for day in now.days.iter().skip(1) {
                            list.push(text([PAD + 4.0, y, 90.0, 30.0], day.date.weekday_name(), TEXT, false, Align::Left, white(0.96)));
                            list.push(glyph([PAD + 100.0, y, 24.0, 30.0], weather::icon(day.code, true), 15.0, white(0.85)));
                            list.push(text([PAD + 132.0, y, inner - 236.0, 30.0], weather::sky(day.code), SMALL, false, Align::Left, white(0.62)));
                            list.push(text([PAD + inner - 100.0, y, 96.0, 30.0], format!("{}° / {}°", day.high, day.low), TEXT, false, Align::Right, white(0.96)));
                            y += 32.0;
                        }
                    }
                    None => {
                        list.push(text([PAD + 4.0, y, inner, 40.0], "No forecast yet", TEXT, false, Align::Left, white(0.4)));
                        y += 40.0;
                    }
                }
            }
            _ => {
                let field = TextBox { value: self.city.clone(), placeholder: "Search for a city, then Enter".into(), icon: Some(Icon::Search), size: TEXT, mask: false };
                list.push(ui::El { rect: [PAD, y, inner, 36.0], radius: 12.0, fill: Some(white(0.09)), id: Some(Id::City), field: Some(field), ..Default::default() });
                y += 44.0;
                match &weather.search {
                    Search::Idle => {}
                    Search::Searching => {
                        note(list, y, "Searching…");
                        y += 30.0;
                    }
                    Search::Failed => {
                        note(list, y, "Could not search");
                        y += 30.0;
                    }
                    Search::Found(found) => {
                        if found.is_empty() {
                            note(list, y, "No such city");
                            y += 30.0;
                        }
                        for (i, city) in found.iter().enumerate() {
                            Self::item(list, y, Some(Id::CityFound(i as u32)), Icon::Pin, &city.name, (city.place.clone(), white(0.62)), 0.0);
                            y += 48.0;
                        }
                    }
                }
            }
        }
        note(list, y, "Weather data by Open-Meteo.com");
        y + 28.0
    }

    fn sound(&self, list: &mut Vec<ui::El<Id>>) -> f32 {
        let Some(sound) = &self.state.sound else { return Self::nothing(list, Icon::VolumeMuted, "No sound server", 160.0) };
        let inner = WIDTH - PAD * 2.0;
        let mut y = 0.0;
        let heading = |list: &mut Vec<ui::El<Id>>, y: f32, words: &str| list.push(text([PAD + 4.0, y, inner, 28.0], words, SMALL, true, Align::Left, white(0.62)));
        let level = |list: &mut Vec<ui::El<Id>>, y: f32, id: Id, mute: Id, muted: bool, icon: Icon, button: Icon| {
            let value = self.value(id).unwrap_or(0.0);
            self.slider(list, [PAD, y, inner - 44.0, 38.0], id, icon, if muted { "Muted".into() } else { percent(value) });
            let t = self.lit(mute, muted);
            let fill = mix(white(0.09), self.accent(1.0), t);
            let ink = mix(white(0.95), INK, t);
            list.push(ui::El { fill: Some(fill), ..round([PAD + inner - 38.0, y, 38.0, 38.0], mute, button, 16.0, ink) });
        };
        let devices = |list: &mut Vec<ui::El<Id>>, mut y: f32, all: &[system::Device], output: bool| {
            for device in all {
                let id = if output { Id::Output(hash(&device.id)) } else { Id::Input(hash(&device.id)) };
                let fill = mix(white(0.07), self.accent(0.22), self.lit(id, device.active));
                list.push(ui::El { rect: [PAD, y + 2.0, inner, 40.0], radius: 12.0, fill: Some(fill), id: Some(id), ..Default::default() });
                let icon = match (output, device.headphones) {
                    (_, true) => Icon::Headphones,
                    (true, false) => Icon::Speaker,
                    (false, false) => Icon::Mic,
                };
                list.push(glyph([PAD + 12.0, y + 2.0, 20.0, 40.0], icon, 15.0, white(0.85)));
                list.push(text([PAD + 42.0, y + 2.0, inner - 80.0, 40.0], device.description.clone(), TEXT, device.active, Align::Left, white(0.96)));
                if device.active {
                    list.push(glyph([PAD + inner - 34.0, y + 2.0, 20.0, 40.0], Icon::Check, 12.0, self.accent(1.0)));
                }
                y += 44.0;
            }
            y
        };
        let value = self.value(Id::Volume).unwrap_or(0.0);
        let icon = if sound.muted { Icon::VolumeMuted } else { volume_icon(value) };
        level(list, y, Id::Volume, Id::Mute, sound.muted, icon, icon);
        y += 48.0;
        heading(list, y, "Output");
        y = devices(list, y + 28.0, &sound.outputs, true);
        if sound.outputs.is_empty() {
            list.push(text([PAD + 4.0, y, inner, 32.0], "No output devices", TEXT, false, Align::Left, white(0.4)));
            y += 32.0;
        }
        if sound.mic.is_some() || !sound.inputs.is_empty() {
            y += 8.0;
            heading(list, y, "Microphone");
            y += 28.0;
            if let Some(mic) = sound.mic {
                let icon = if mic.muted { Icon::MicMuted } else { Icon::Mic };
                level(list, y, Id::Mic, Id::MicMute, mic.muted, icon, icon);
                y += 44.0;
            }
            y = devices(list, y, &sound.inputs, false);
        }
        y += 8.0;
        heading(list, y, "Apps");
        y += 28.0;
        if sound.streams.is_empty() {
            list.push(text([PAD + 4.0, y, inner, 40.0], "Nothing is playing", TEXT, false, Align::Left, white(0.4)));
            y += 40.0;
        }
        for stream in &sound.streams {
            let id = Id::Stream(stream.id);
            let art = stream.icon.as_ref().and_then(|name| self.art.get(name)).cloned().flatten();
            let spot = [PAD + 2.0, y + 13.0, 30.0, 30.0];
            match art {
                Some(art) => list.push(ui::El { rect: [spot[0] + 3.0, spot[1] + 3.0, 24.0, 24.0], image: Some(art), ..Default::default() }),
                None => list.push(glyph(spot, Icon::Note, 16.0, white(0.7))),
            }
            let fill = stream.muted.then_some(self.accent(0.3));
            list.push(ui::El { rect: spot, radius: 9.0, fill: None, ring: fill, id: Some(Id::StreamMute(stream.id)), ..Default::default() });
            let x = PAD + 44.0;
            let w = inner - 48.0;
            list.push(text([x, y + 6.0, w - 64.0, 20.0], stream.name.clone(), TEXT, true, Align::Left, white(0.96)));
            let reading = if stream.muted { "Muted".to_string() } else { percent(self.value(id).unwrap_or(0.0)) };
            list.push(text([x + w - 60.0, y + 6.0, 60.0, 20.0], reading, TEXT, false, Align::Right, white(0.62)));
            list.push(ui::El { rect: [x, y + 29.0, w, 18.0], radius: 9.0, slider: Some(self.level(id)), slim: true, id: Some(id), ..Default::default() });
            y += 56.0;
        }
        y
    }

    fn wifi(&self, list: &mut Vec<ui::El<Id>>) -> f32 {
        let inner = WIDTH - PAD * 2.0;
        let room = WIFI_TALL.min(TALLEST.min(self.room)) - HEAD - 46.0 - PAD;
        let Some(wifi) = self.state.wifi.as_ref().filter(|w| w.present) else { return Self::nothing(list, Icon::WifiOff, "No Wi-Fi device", room) };
        if !wifi.enabled {
            let words = if wifi.hardware_enabled { "Wi-Fi is off" } else { "Wi-Fi is off by a switch on the computer" };
            return Self::nothing(list, Icon::WifiOff, words, room);
        }
        if wifi.networks.is_empty() {
            return Self::nothing(list, Icon::Wifi(3), "Looking for networks…", room);
        }
        let mut y = 0.0;
        for network in &wifi.networks {
            let id = Id::Network(hash(&network.id));
            let joining = self.joining(&network.id);
            let row = [PAD, y + 2.0, inner, 44.0];
            list.push(ui::El { rect: row, radius: 12.0, fill: network.connected.then_some(white(0.07)), id: (!joining).then_some(id), ..Default::default() });
            let ink = if network.connected { self.accent(1.0) } else { white(0.95) };
            list.push(glyph([PAD + 12.0, row[1], 20.0, 44.0], signal(network.strength), 16.0, ink));
            if network.secured {
                list.push(glyph([PAD + inner - 30.0, row[1], 18.0, 44.0], Icon::Lock, 11.0, white(0.4)));
            }
            let typed = self.sent.as_deref() == Some(&network.id[..]);
            let status = if joining {
                Some(("Connecting…", white(0.62)))
            } else if network.connected {
                Some(("Connected", white(0.62)))
            } else {
                match self.failure(&network.id) {
                    Some(Failure::WrongPassword) if typed => Some(("Wrong password", WARNING)),
                    Some(Failure::NeedsSettings) => Some(("Needs System Settings", WARNING)),
                    Some(_) => Some(("Could not connect", WARNING)),
                    None => network.known.then_some(("Saved", white(0.62))),
                }
            };
            let (x, w) = (PAD + 44.0, inner - 80.0);
            let bold = network.connected || joining;
            match status {
                Some((words, color)) => {
                    list.push(text([x, row[1] + 4.0, w, 20.0], network.ssid.clone(), TEXT, bold, Align::Left, white(0.96)));
                    list.push(text([x, row[1] + 23.0, w, 16.0], words, SMALL, false, Align::Left, color));
                }
                None => list.push(text([x, row[1], w, 44.0], network.ssid.clone(), TEXT, false, Align::Left, white(0.96))),
            }
            y += 48.0;
            if !self.opened(network) {
                continue;
            }
            let top = y + 4.0;
            let right = PAD + inner;
            if network.connected || network.known && !typed {
                if self.row.as_ref().is_some_and(|r| r.forget && r.ssid == network.id) {
                    list.push(text([PAD + 12.0, top, inner - 196.0, 36.0], "Forget this network?", TEXT, false, Align::Left, white(0.96)));
                    self.button(list, [right - 176.0, top, 84.0, 36.0], Id::Keep, "Cancel", false);
                    self.button(list, [right - 84.0, top, 84.0, 36.0], Id::ForgetNow, "Forget", true);
                } else {
                    let mut x = PAD;
                    if network.connected {
                        let w = if network.known { (inner - 8.0) / 2.0 } else { inner };
                        self.button(list, [x, top, w, 36.0], Id::Disconnect, "Disconnect", false);
                        x += w + 8.0;
                    }
                    if network.known {
                        self.button(list, [x, top, right - x, 36.0], Id::Forget, "Forget", false);
                    }
                }
            } else if network.enterprise {
                list.push(text([PAD + 12.0, top, inner - 150.0, 36.0], "Set it up in System Settings", TEXT, false, Align::Left, white(0.62)));
                self.button(list, [right - 130.0, top, 130.0, 36.0], Id::NetworkSettings, "Open settings", true);
            } else {
                let value = if self.show { self.password.clone() } else { self.password.masked() };
                let field = TextBox { value, placeholder: "Password".into(), icon: Some(Icon::Lock), size: TEXT, mask: !self.show };
                list.push(ui::El { rect: [PAD, top, inner - 132.0, 36.0], radius: 12.0, fill: Some(white(0.09)), id: Some(Id::Password), field: Some(field), ..Default::default() });
                let eye = if self.show { Icon::EyeOff } else { Icon::Eye };
                list.push(round([right - 128.0, top + 1.0, 34.0, 34.0], Id::Show, eye, 15.0, white(0.68)));
                if joining {
                    list.push(text([right - 90.0, top, 90.0, 36.0], "Joining…", TEXT, false, Align::Centre, white(0.62)));
                } else {
                    self.button(list, [right - 90.0, top, 90.0, 36.0], Id::Connect, "Connect", true);
                }
            }
            y += 46.0;
        }
        y
    }

    fn bluetooth(&self, list: &mut Vec<ui::El<Id>>) -> f32 {
        let inner = WIDTH - PAD * 2.0;
        let Some(bluetooth) = &self.state.bluetooth else { return Self::nothing(list, Icon::BluetoothOff, "No Bluetooth adapter", 160.0) };
        if !bluetooth.on {
            let words = if bluetooth.failed { "Bluetooth could not be turned on" } else { "Bluetooth is off" };
            return Self::nothing(list, Icon::BluetoothOff, words, 160.0);
        }
        if bluetooth.devices.is_empty() {
            return Self::nothing(list, Icon::Bluetooth, "No paired devices", 160.0);
        }
        let mut y = 0.0;
        if self.confirm == Some(Confirm::Off) {
            list.push(text([PAD + 4.0, y, inner, 22.0], "Turn Bluetooth off?", TEXT, true, Align::Left, white(0.96)));
            list.push(text([PAD + 4.0, y + 22.0, inner, 18.0], "A mouse or keyboard is connected over it.", SMALL, false, Align::Left, white(0.62)));
            self.button(list, [PAD + inner - 176.0, y + 46.0, 84.0, 36.0], Id::Stay, "Cancel", false);
            self.button(list, [PAD + inner - 84.0, y + 46.0, 84.0, 36.0], Id::DisconnectNow, "Turn off", true);
            y += 92.0;
        }
        for device in &bluetooth.devices {
            let row = [PAD, y + 2.0, inner, 44.0];
            let id = (!device.connecting).then_some(Id::Device(hash(&device.id)));
            list.push(ui::El { rect: row, radius: 12.0, fill: device.connected.then_some(white(0.07)), id, ..Default::default() });
            let icon = device_icon(device.kind);
            let ink = if device.connected { self.accent(1.0) } else { white(0.95) };
            list.push(glyph([PAD + 12.0, row[1], 20.0, 44.0], icon, 16.0, ink));
            let charge = device.battery.map(|b| format!("{b}% battery"));
            let status = if device.connecting {
                Some(("Connecting…".to_string(), white(0.62)))
            } else if device.connected {
                Some((charge.map_or("Connected".into(), |c| format!("Connected · {c}")), white(0.62)))
            } else if device.failed {
                Some(("Could not connect".into(), WARNING))
            } else {
                charge.map(|c| (c, white(0.62)))
            };
            let (x, w) = (PAD + 44.0, inner - 56.0);
            let bold = device.connected || device.connecting;
            match status {
                Some((words, color)) => {
                    list.push(text([x, row[1] + 4.0, w, 20.0], device.name.clone(), TEXT, bold, Align::Left, white(0.96)));
                    list.push(text([x, row[1] + 23.0, w, 16.0], words, SMALL, false, Align::Left, color));
                }
                None => list.push(text([x, row[1], w, 44.0], device.name.clone(), TEXT, false, Align::Left, white(0.96))),
            }
            y += 48.0;
            if matches!(&self.confirm, Some(Confirm::Device(id)) if *id == device.id) {
                let right = PAD + inner;
                list.push(text([PAD + 12.0, y + 4.0, inner - 216.0, 36.0], "Disconnect it?", TEXT, false, Align::Left, white(0.96)));
                self.button(list, [right - 196.0, y + 4.0, 84.0, 36.0], Id::Stay, "Cancel", false);
                self.button(list, [right - 104.0, y + 4.0, 104.0, 36.0], Id::DisconnectNow, "Disconnect", true);
                y += 46.0;
            }
        }
        y
    }

    fn pairing(&self, list: &mut Vec<ui::El<Id>>) -> f32 {
        let inner = WIDTH - PAD * 2.0;
        let room = WIFI_TALL.min(TALLEST.min(self.room)) - HEAD - 46.0 - PAD;
        if !self.state.bluetooth.as_ref().is_some_and(|b| b.on) {
            return Self::nothing(list, Icon::BluetoothOff, "Bluetooth is off", room);
        }
        let search = &self.state.pairing;
        let attempt = search.attempt.as_ref();
        if attempt.is_none() && search.found.is_empty() {
            if search.failed {
                return Self::nothing(list, Icon::BluetoothOff, "Could not search for devices", room);
            }
            Self::nothing(list, Icon::Bluetooth, "Searching for devices…", room);
            list.push(text([PAD, room / 2.0 + 28.0, inner, 20.0], "Put the new one in pairing mode.", SMALL, false, Align::Centre, white(0.4)));
            return room;
        }
        let busy = attempt.is_some_and(|a| a.stage.busy());
        let mut y = 0.0;
        let row = |list: &mut Vec<ui::El<Id>>, y: f32, id: Option<Id>, kind: Device, name: &str, status: Option<(&'static str, [f32; 4])>| {
            let top = y + 2.0;
            list.push(ui::El { rect: [PAD, top, inner, 44.0], radius: 12.0, fill: status.map(|_| white(0.07)), id, ..Default::default() });
            list.push(glyph([PAD + 12.0, top, 20.0, 44.0], device_icon(kind), 16.0, white(0.95)));
            let (x, w) = (PAD + 44.0, inner - 56.0);
            match status {
                Some((words, color)) => {
                    list.push(text([x, top + 4.0, w, 20.0], name, TEXT, true, Align::Left, white(0.96)));
                    list.push(text([x, top + 23.0, w, 16.0], words, SMALL, false, Align::Left, color));
                }
                None => list.push(text([x, top, w, 44.0], name, TEXT, false, Align::Left, white(0.96))),
            }
        };
        if let Some(attempt) = attempt {
            let (words, color) = match attempt.stage {
                Pairing::Pairing => ("Pairing…", white(0.62)),
                Pairing::Confirm(_) => ("Does it show this code?", white(0.62)),
                Pairing::Authorize => ("Wants to pair", white(0.62)),
                Pairing::Enter { digits: true } => ("Type its passkey", white(0.62)),
                Pairing::Enter { digits: false } => ("Type its PIN", white(0.62)),
                Pairing::Show(_) => ("Type this code on it, then press Enter there", white(0.62)),
                Pairing::Connecting => ("Connecting…", white(0.62)),
                Pairing::Done => ("Connected", white(0.62)),
                Pairing::Failed(why) => (why, WARNING),
            };
            let id = (!busy).then_some(Id::Found(hash(&attempt.id)));
            row(list, y, id, attempt.kind, &attempt.name, Some((words, color)));
            y += 52.0;
            let right = PAD + inner;
            let yes = match &attempt.stage {
                Pairing::Confirm(code) | Pairing::Show(code) => {
                    list.push(text([PAD, y, inner, 48.0], code.clone(), 30.0, true, Align::Centre, white(0.97)));
                    y += 56.0;
                    matches!(attempt.stage, Pairing::Confirm(_))
                }
                Pairing::Enter { .. } => {
                    let value = if self.show { self.password.clone() } else { self.password.masked() };
                    let field = TextBox { value, placeholder: "Code".into(), icon: Some(Icon::Lock), size: TEXT, mask: !self.show };
                    list.push(ui::El { rect: [PAD, y, inner - 42.0, 36.0], radius: 12.0, fill: Some(white(0.09)), id: Some(Id::Password), field: Some(field), ..Default::default() });
                    let eye = if self.show { Icon::EyeOff } else { Icon::Eye };
                    list.push(round([right - 36.0, y + 1.0, 34.0, 34.0], Id::Show, eye, 15.0, white(0.68)));
                    y += 44.0;
                    true
                }
                Pairing::Authorize => true,
                _ => false,
            };
            if busy && attempt.stage != Pairing::Connecting {
                if yes {
                    self.button(list, [right - 176.0, y, 84.0, 36.0], Id::PairCancel, "Cancel", false);
                    self.button(list, [right - 84.0, y, 84.0, 36.0], Id::PairYes, "Pair", true);
                } else {
                    self.button(list, [right - 84.0, y, 84.0, 36.0], Id::PairCancel, "Cancel", false);
                }
                y += 44.0;
            }
        }
        let others: Vec<_> = search.found.iter().filter(|d| attempt.is_none_or(|a| a.id != d.id)).collect();
        if !others.is_empty() {
            let words = if search.searching { "Nearby · searching…" } else { "Nearby" };
            list.push(text([PAD + 4.0, y, inner, 28.0], words, SMALL, true, Align::Left, white(0.62)));
            y += 28.0;
        }
        for device in others {
            row(list, y, (!busy).then_some(Id::Found(hash(&device.id))), device.kind, &device.name, None);
            y += 48.0;
        }
        y
    }

    fn screen(&self, list: &mut Vec<ui::El<Id>>) -> f32 {
        let inner = WIDTH - PAD * 2.0;
        let night = self.state.night.filter(|n| n.available);
        if self.state.displays.is_empty() && night.is_none() {
            return Self::nothing(list, Icon::Screen, "No display controls", 160.0);
        }
        let mut y = 0.0;
        for display in self.displays() {
            list.push(text([PAD + 4.0, y, inner, 26.0], display.label.clone(), SMALL, true, Align::Left, white(0.62)));
            let id = Id::Brightness(hash(&display.id));
            self.slider(list, [PAD, y + 28.0, inner, 38.0], id, Icon::Sun, percent(self.value(id).unwrap_or(0.0)));
            y += 74.0;
        }
        if let Some(night) = night {
            list.push(plate([PAD, y, inner, 96.0], 16.0, white(0.07)));
            list.push(glyph([PAD + 14.0, y + 6.0, 20.0, 36.0], Icon::Moon, 15.0, white(0.95)));
            list.push(text([PAD + 44.0, y + 6.0, inner - 120.0, 36.0], "Night light", TEXT, true, Align::Left, white(0.96)));
            self.switch(list, [PAD, y + 6.0, inner - 14.0, 36.0], Id::Night, night.on);
            let kelvin = ((WARM.0 - self.value(Id::Warmth).unwrap_or(0.0) * (WARM.0 - WARM.1)) / 100.0).round() as u32 * 100;
            self.slider(list, [PAD + 10.0, y + 48.0, inner - 20.0, 38.0], Id::Warmth, Icon::Sun, format!("{kelvin} K"));
            y += 96.0;
        }
        y
    }

    fn battery(&self, list: &mut Vec<ui::El<Id>>) -> f32 {
        let inner = WIDTH - PAD * 2.0;
        let mut y = 0.0;
        if let Some(battery) = &self.state.battery {
            list.push(plate([PAD, y, inner, 72.0], 16.0, white(0.07)));
            let (icon, color) = battery_icon(battery);
            list.push(glyph([PAD + 14.0, y, 44.0, 72.0], icon, 34.0, color));
            list.push(text([PAD + 70.0, y + 10.0, 200.0, 34.0], format!("{}%", battery.percent.round()), 26.0, true, Align::Left, white(0.97)));
            list.push(text([PAD + 70.0, y + 46.0, 200.0, 18.0], battery_state(battery), TEXT, false, Align::Left, white(0.62)));
            y += 82.0;
            let facts = [
                battery.minutes.map(|m| (if battery.charging { "Until full" } else { "Time left" }, span(m))),
                battery.health.map(|h| ("Health", format!("{}%", (h.min(1.0) * 100.0).round()))),
                battery.watts.filter(|w| *w > 0.0).map(|w| (if battery.charging { "Charging at" } else { "Power draw" }, format!("{w:.1} W"))),
            ];
            for (name, value) in facts.into_iter().flatten() {
                list.push(text([PAD + 4.0, y, 150.0, 26.0], name, TEXT, false, Align::Left, white(0.62)));
                list.push(text([PAD + inner - 154.0, y, 150.0, 26.0], value, TEXT, true, Align::Right, white(0.96)));
                y += 26.0;
            }
        }
        if let Some(power) = self.state.power.as_ref().filter(|p| !p.profiles.is_empty()) {
            if y > 0.0 {
                y += 10.0;
            }
            list.push(text([PAD + 4.0, y, inner, 28.0], "Power profile", SMALL, true, Align::Left, white(0.62)));
            y += 28.0;
            list.push(plate([PAD, y, inner, 40.0], 14.0, white(0.07)));
            let w = (inner - 6.0) / power.profiles.len() as f32;
            // The mark slides to the one in use.
            let index = power.profiles.iter().position(|&p| p == power.active);
            if let Some(index) = index {
                let at = self.stage.eases.toward(Move::Value(Id::Profile(Profile::Balanced)), index as f32, SWITCH);
                list.push(plate([PAD + 3.0 + at * w, y + 3.0, w, 34.0], 11.0, self.accent(1.0)));
            }
            for (i, &profile) in power.profiles.iter().enumerate() {
                let on = profile == power.active;
                let rect = [PAD + 3.0 + i as f32 * w, y + 3.0, w, 34.0];
                list.push(ui::El {
                    rect,
                    radius: 11.0,
                    label: label(profile_name(profile), TEXT, on, Align::Centre, if on { INK } else { white(0.92) }),
                    id: Some(Id::Profile(profile)),
                    ..Default::default()
                });
            }
            y += 40.0;
            if let Some(why) = &power.degraded {
                let why = match why.as_str() {
                    "lap-detected" => "the computer is on your lap",
                    "high-operating-temperature" => "the computer is hot",
                    other => other,
                };
                list.push(text([PAD + 4.0, y + 4.0, inner, 22.0], format!("Performance is held back: {why}"), SMALL, false, Align::Left, WARNING));
                y += 26.0;
            }
        }
        if y == 0.0 {
            return Self::nothing(list, Icon::Info, "No battery", 160.0);
        }
        y
    }

    fn leave(&self, list: &mut Vec<ui::El<Id>>) -> f32 {
        let inner = WIDTH - PAD * 2.0;
        let choices = [
            (Session::Sleep, Icon::Sleep, "Sleep"),
            (Session::Restart, Icon::Restart, "Restart"),
            (Session::Shutdown, Icon::Power, "Shut down"),
            (Session::Logout, Icon::Logout, "Log out"),
        ];
        for (i, (session, icon, name)) in choices.into_iter().enumerate() {
            let y = i as f32 * 44.0;
            list.push(ui::El { rect: [PAD, y + 2.0, inner, 40.0], radius: 12.0, fill: Some(white(0.07)), id: Some(Id::Session(session)), ..Default::default() });
            list.push(glyph([PAD + 12.0, y + 2.0, 20.0, 40.0], icon, 15.0, white(0.9)));
            list.push(text([PAD + 44.0, y + 2.0, inner - 60.0, 40.0], name, TEXT, false, Align::Left, white(0.96)));
        }
        choices.len() as f32 * 44.0
    }

    pub fn paint(&mut self, fonts: &(Font, Font), scale: u32) -> Option<Pixmap> {
        let brush = Brush { regular: &fonts.0, bold: &fonts.1, accent: self.accent, zoom: self.zoom, scale, hover: self.hover, focus: self.focus };
        let scene = self.layout.scene((self.view as u64, usize::from(self.view != View::Main)));
        self.stage.compose(&scene, &brush, self.hover, self.pressed, self.focus.filter(|_| !self.quiet))
    }
}

fn device_icon(kind: Device) -> Icon {
    match kind {
        Device::Headphones => Icon::Headphones,
        Device::Speaker => Icon::Speaker,
        Device::Input => Icon::Mouse,
        Device::Other => Icon::Bluetooth,
    }
}

fn mix(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

fn volume_icon(value: f32) -> Icon {
    Icon::Volume(match (value * 100.0).round() as u32 {
        0 => 0,
        1..34 => 1,
        34..67 => 2,
        _ => 3,
    })
}

/// The quick settings as a panel holds them.
pub struct Panel {
    pub quick: Quick,
    zoom: f32,
    /// Tells the worker which page is open, and that none is once this is gone.
    watcher: Option<system::Watcher>,
    watched: Option<Page>,
    /// Not on its way out.
    open: bool,
}

impl Panel {
    /// Have the worker watch the page that is open, or none.
    fn watch(&mut self, open: bool) {
        let page = self.quick.page().filter(|_| open);
        if page != self.watched {
            self.watched = page;
            if let Some(watcher) = &self.watcher {
                watcher.page(page);
            }
        }
    }

    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    pub fn width(&self) -> f32 {
        WIDTH * self.zoom
    }

    pub fn height(&self) -> f32 {
        self.quick.layout.size.1
    }

    pub fn build(&mut self, env: &Env) {
        self.quick.build(env.accent);
        self.watch(self.open);
    }

    pub fn paint(&mut self, env: &Env) -> Option<Pixmap> {
        self.quick.paint(env.fonts, env.scale)
    }

    pub fn turned(&mut self, open: bool) {
        self.open = open;
        self.quick.turned(open);
        self.watch(open);
    }
}

/// A square picture of an icon. Dark one-colour icons of a theme, as the symbolic ones are, turn
/// white to be seen on the glass.
fn picture(catalog: &Catalog, icon: &tray::Icon, px: u32) -> Option<Arc<Pixmap>> {
    match icon {
        tray::Icon::Name { name, theme_path } => {
            let file = tray::icon_file(name, theme_path.as_deref(), |name| catalog.icon(name))?;
            let mut picture = icons::load(&file, px)?;
            whiten_dark(&mut picture);
            Some(Arc::new(picture))
        }
        tray::Icon::Pixels(pixels) => {
            let mut out = Pixmap::new(px, px)?;
            let k = px as f32 / pixels.width().max(pixels.height()) as f32;
            let at = Transform::from_row(k, 0.0, 0.0, k, (px as f32 - pixels.width() as f32 * k) / 2.0, (px as f32 - pixels.height() as f32 * k) / 2.0);
            let paint = PixmapPaint { quality: FilterQuality::Bicubic, ..Default::default() };
            out.draw_pixmap(0, 0, pixels.as_ref().as_ref(), &paint, at, None);
            Some(Arc::new(out))
        }
        tray::Icon::None => None,
    }
}

/// Premultiplied pixels, all of them dark and grey, become white at the same opacity.
pub(crate) fn whiten_dark(picture: &mut Pixmap) {
    let dark_grey = picture.data().as_chunks::<4>().0.iter().filter(|p| p[3] > 0).all(|&[r, g, b, a]| {
        let (most, least) = (r.max(g).max(b), r.min(g).min(b));
        u32::from(most) * 100 <= u32::from(a) * 50 && u32::from(most - least) * 100 <= u32::from(a) * 15
    });
    if dark_grey {
        for p in picture.data_mut().as_chunks_mut::<4>().0 {
            let opacity = p[3];
            p[..3].fill(opacity);
        }
    }
}

impl Pill {
    /// The zoom of a panel `width` wide, and the units of it the screen has room for.
    fn quick_sizes(&self, width: f32) -> (f32, f32) {
        let geo = self.shown();
        let screen = self.screen().and_then(|i| i.logical_size).unwrap_or((1920, 1080));
        let zoom = (geo.zoom * panel::MENU_ZOOM).min((screen.0 - geo.gap * 2) as f32 / width);
        // As `panel_show` limits it: four fifths of the screen, and clear of the pill.
        let room = (screen.1 as f32 * 0.8).min((screen.1 - geo.height - geo.gap * 3) as f32);
        (zoom, room / zoom)
    }

    /// Turn the system pill at `pill` on the screen into quick settings, or back. `face` is what
    /// the closed pill shows over its glass.
    pub(crate) fn quick_toggle(&mut self, pill: [i32; 4], place: Place, joined: bool, face: Option<Pixmap>) {
        if self.panel_flip(Kind::System) {
            return;
        }
        let (zoom, room) = self.quick_sizes(WIDTH);
        let mut quick = Quick::new(State::default(), zoom, room);
        let scale = self.scale;
        let watcher = self.system.as_ref().map(|system| {
            quick.update(system.state().clone(), &mut |icon, px| picture(&self.catalog, icon, px), scale);
            system.watcher()
        });
        let content = Content::Quick(Box::new(Panel { quick, zoom, watcher, watched: None, open: true }));
        if let Err(e) = self.panel_show(Kind::System, content, From::Lift { pill, face }, place, joined) {
            eprintln!("smooth-linux: cannot open the quick settings: {e}");
        }
    }

    /// Open the tray icons out of the arrow at `button`, beyond `beside`, or send them back.
    pub(crate) fn tray_toggle(&mut self, button: [i32; 4], beside: [i32; 4], place: Place) {
        if self.panel_flip(Kind::Tray) {
            return;
        }
        let (zoom, room) = self.quick_sizes(flyout::WIDEST);
        let mut tray = flyout::Flyout::new(zoom, room);
        let scale = self.scale;
        if let Some(icons) = &self.tray {
            tray.update(icons.items(), None, &mut |icon, px| picture(&self.catalog, icon, px), scale);
        }
        let content = Content::Tray(Box::new(tray));
        if let Err(e) = self.panel_show(Kind::Tray, content, From::Rise { button, beside }, place, false) {
            eprintln!("smooth-linux: cannot open the tray icons: {e}");
        }
    }

    /// The sound, the network, the displays or the battery changed: show it in an open panel.
    pub(crate) fn quick_changed(&mut self) {
        let scale = self.scale;
        let Some(system) = &self.system else { return };
        let Some(Content::Quick(panel)) = self.panel.content(Kind::System) else { return };
        panel.quick.update(system.state().clone(), &mut |icon, px| picture(&self.catalog, icon, px), scale);
        self.panel_refresh(Kind::System);
    }

    /// The tray icons or the open menu of one changed.
    pub(crate) fn tray_changed(&mut self) {
        let scale = self.scale;
        let Some(icons) = &self.tray else { return };
        let open = self.panel.showing(Kind::Tray);
        match self.panel.content(Kind::Tray) {
            Some(Content::Tray(flyout)) if open => {
                flyout.update(icons.items(), icons.menu(), &mut |icon, px| picture(&self.catalog, icon, px), scale);
                self.panel_refresh(Kind::Tray);
            }
            // A menu that comes after the flyout has gone is let go of.
            _ if icons.menu().is_some() => icons.send(tray::Command::CloseMenu),
            _ => {}
        }
    }

    /// Do what the content of a panel asked for.
    pub(crate) fn quick_run(&mut self, kind: Kind) {
        let actions = match self.panel.content(kind) {
            Some(Content::Quick(panel)) => std::mem::take(&mut panel.quick.actions),
            Some(Content::Tray(flyout)) => std::mem::take(&mut flyout.actions),
            _ => return,
        };
        let (left, top) = self.panel.origin(kind).unwrap_or_default();
        let screen = |(x, y): (f32, f32)| ((left + x).round() as i32, (top + y).round() as i32);
        for action in actions {
            match action {
                Action::System(command) => {
                    if let Some(system) = &self.system {
                        system.send(command);
                    }
                }
                Action::Tray(command) => self.tray_send(command),
                Action::Secondary { key, at } => {
                    let (x, y) = screen(at);
                    self.tray_send(tray::Command::Secondary { key, x, y });
                }
                Action::Menu { key, at } => {
                    let (x, y) = screen(at);
                    self.tray_send(tray::Command::OpenMenu { key, x, y });
                }
                Action::Activate { key, at } => {
                    let (x, y) = screen(at);
                    // The program may only come forward with a token from this click.
                    match (&self.activation, &self.seat) {
                        (Some(activation), Some(seat)) => activation.request_token(
                            &self.qh,
                            RequestData {
                                app_id: None,
                                seat_and_serial: Some((seat.clone(), self.panel.serial())),
                                surface: Some(self.layer.wl_surface().clone()),
                                udata: Mutex::new(Some(crate::Pending::Tray { key, x, y })),
                            },
                        ),
                        _ => self.tray_send(tray::Command::Activate { key, x, y, token: None }),
                    }
                }
                Action::Launch(command) => {
                    let mut program = std::process::Command::new(command[0]);
                    program.args(&command[1..]);
                    let serial = self.panel.serial();
                    self.start(program, serial);
                }
                Action::Close => self.panel_close(kind),
            }
        }
    }

    pub(crate) fn tray_send(&self, command: tray::Command) {
        if let Some(tray) = &self.tray {
            tray.send(command);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::bluetooth::{Bluetooth, Found, Paired};
    use crate::services::system::{self, Battery, Night, Power, Sound, Stream, Wifi};

    fn network(name: &str, connected: bool, known: bool) -> Network {
        Network { id: name.into(), ssid: name.into(), strength: 70, secured: true, known, connected, enterprise: false }
    }

    fn state() -> State {
        let device = |id: &str, active| system::Device { id: id.into(), description: id.into(), headphones: false, active };
        State {
            sound: Some(Sound { volume: 0.4, outputs: vec![device("speakers", true)], streams: vec![Stream { id: 7, name: "Music".into(), volume: 0.5, ..Default::default() }], ..Default::default() }),
            wifi: Some(Wifi { enabled: true, present: true, networks: vec![network("home", true, true), network("other", false, false), network("saved", false, true)], ..Default::default() }),
            displays: vec![Display { id: "d0".into(), label: "Screen".into(), internal: true, level: 0.5 }],
            night: Some(Night { available: true, enabled: true, on: false, temperature: 4500 }),
            battery: Some(Battery { percent: 78.0, minutes: Some(312), ..Default::default() }),
            power: Some(Power { profiles: vec![Profile::PowerSaver, Profile::Balanced], active: Profile::Balanced, degraded: None }),
            ..Default::default()
        }
    }

    fn quick() -> Quick {
        let mut quick = Quick::new(state(), 1.0, 800.0);
        quick.build([0.5, 0.5, 1.0]);
        quick
    }

    fn click(q: &mut Quick, id: Id) -> Option<Effect> {
        q.build(q.accent);
        let [x, y, w, h] = q.layout.rect(id).unwrap_or_else(|| panic!("{id:?} is not there"));
        // Near the left, clear of the arrow of a tile.
        let at = (x + w.min(30.0) / 2.0, y + h / 2.0);
        q.pointer(Pointer::Press { blocked: false }, at, true, None);
        let reply = q.pointer(Pointer::Release, at, true, None);
        q.build(q.accent);
        reply.click.flatten()
    }

    fn asked(q: &mut Quick) -> Vec<String> {
        q.actions.drain(..).map(|a| format!("{a:?}")).collect()
    }

    #[test]
    fn missing_services_leave_no_holes() {
        let mut q = quick();
        assert_eq!(q.layout.size.1, 16.0 + 144.0 + 96.0 + 36.0 + 16.0);
        q.state = State { sound: state().sound, ..Default::default() };
        q.build(q.accent);
        assert_eq!(q.layout.size.1, 16.0 + 74.0 + 48.0 + 36.0 + 16.0);
        assert_eq!(q.layout.rect(Id::Tile(Tile::Sound)).unwrap()[2], 352.0, "alone, it has the row");
        q.state = State::default();
        for view in [View::Main, View::Sound, View::Wifi, View::Bluetooth, View::Screen, View::Battery, View::Phone, View::Drives, View::Keyboard, View::Weather, View::Leave] {
            q.go(view);
            q.build(q.accent);
            assert!(q.layout.size.1 > 60.0, "{view:?}");
        }
    }

    fn with_tray_tools() -> Quick {
        let drive = |id: &str| crate::services::drives::Drive { id: id.into(), drive: "/usb".into(), name: id.into(), size: 1, ..Default::default() };
        let device = phone::Device { id: "p".into(), name: "Pixel".into(), paired: true, reachable: true, ring: true, ..Default::default() };
        let mut q = quick();
        q.state.phone = Some(phone::Phone { devices: vec![device], app: true });
        q.state.drives.list = vec![drive("a"), drive("b")];
        q.state.camera = vec!["cheese".into()];
        q.state.keyboard = Some(system::Keyboard { layouts: vec![("US".into(), "English".into()), ("ES".into(), "Spanish".into())], current: 1 });
        q.state.weather = Some(weather::Weather::default());
        q.build(q.accent);
        q
    }

    #[test]
    fn the_new_tiles_come_after_in_order_and_leave_no_holes() {
        let mut q = with_tray_tools();
        let order: Vec<Tile> = q.tiles().iter().map(|t| t.0).collect();
        assert_eq!(order, [Tile::Wifi, Tile::Sound, Tile::Screen, Tile::Battery, Tile::Phone, Tile::Drives, Tile::Camera, Tile::Keyboard, Tile::Weather]);
        assert_eq!(q.layout.size.1, 16.0 + 5.0 * 70.0 + 4.0 + 96.0 + 36.0 + 16.0);
        assert!(q.layout.rect(Id::Tile(Tile::Camera)).is_none(), "nothing to click");
        q.state.camera.clear();
        q.state.drives.list.clear();
        q.build(q.accent);
        assert_eq!(q.layout.size.1, 16.0 + 4.0 * 70.0 + 4.0 + 96.0 + 36.0 + 16.0);
    }

    #[test]
    fn the_new_tiles_and_pages_ask_for_what_they_say() {
        let mut q = with_tray_tools();
        click(&mut q, Id::Tile(Tile::Keyboard));
        assert_eq!(asked(&mut q), ["System(Layout(0))"]);
        click(&mut q, Id::Tile(Tile::Drives));
        click(&mut q, Id::Drive(hash("a".to_string())));
        click(&mut q, Id::Eject(hash("b".to_string())));
        assert_eq!(asked(&mut q), ["System(DriveOpen(\"a\"))", "System(DriveEject(\"/usb\"))"]);
        q.state.drives.list[0].opening = true;
        q.build(q.accent);
        assert!(q.layout.rect(Id::Drive(hash("a".to_string()))).is_none() && q.layout.rect(Id::Eject(hash("a".to_string()))).is_none(), "left alone meanwhile");
        q.go(View::Main);
        click(&mut q, Id::Tile(Tile::Phone));
        click(&mut q, Id::Phone(phone::Action::Ring, hash("p".to_string())));
        assert_eq!(asked(&mut q), ["System(Phone(Ring, \"p\"))"]);
        assert_eq!(click(&mut q, Id::PhoneApp), Some(Effect::Close));
    }

    #[test]
    fn a_city_is_searched_on_enter_and_then_chosen() {
        let mut q = with_tray_tools();
        click(&mut q, Id::Tile(Tile::Weather));
        assert_eq!(q.focus, Some(Id::City));
        q.key(Key::Text("Lima"), false);
        assert!(asked(&mut q).is_empty(), "nothing is sent while typing");
        q.key(Key::Enter, false);
        assert_eq!(asked(&mut q), ["System(SearchCity(\"Lima\"))"]);
        q.state.weather.as_mut().unwrap().search = Search::Found(vec![weather::City { name: "Lima".into(), ..Default::default() }]);
        click(&mut q, Id::CityFound(0));
        assert!(asked(&mut q)[0].starts_with("System(City("));
        assert!(q.layout.rect(Id::ChangeCity).is_some() && q.city.text.is_empty());
        click(&mut q, Id::ChangeCity);
        assert!(q.layout.rect(Id::City).is_some());
    }

    #[test]
    fn one_click_does_not_cut_the_connection() {
        let mut q = quick();
        click(&mut q, Id::More(Tile::Wifi));
        click(&mut q, Id::Network(hash(b"home".to_vec())));
        assert!(asked(&mut q).is_empty() && q.layout.rect(Id::Disconnect).is_some());
        click(&mut q, Id::Forget);
        assert!(asked(&mut q).is_empty(), "forgetting is asked about");
        click(&mut q, Id::ForgetNow);
        assert_eq!(asked(&mut q), ["System(Forget([104, 111, 109, 101]))"]);
        click(&mut q, Id::Network(hash(b"saved".to_vec())));
        assert_eq!(asked(&mut q), ["System(Connect { ssid: [115, 97, 118, 101, 100], password: None })"]);
    }

    #[test]
    fn a_password_is_sent_once_and_never_shown_or_copied() {
        let mut q = quick();
        click(&mut q, Id::More(Tile::Wifi));
        click(&mut q, Id::Network(hash(b"other".to_vec())));
        assert!(q.focus == Some(Id::Password) && asked(&mut q).is_empty());
        q.key(Key::Text("s3cret"), false);
        q.build(q.accent);
        let shown = |q: &Quick| q.layout.list.iter().find_map(|el| el.field.as_ref()).unwrap().value.text.clone();
        assert_eq!(shown(&q), "xxxxxx", "the box holds only the length");
        q.key(Key::SelectAll, false);
        assert_eq!(q.key(Key::Copy, false), None);
        assert_eq!(q.key(Key::Cut, false), None);
        q.key(Key::End, false);
        q.key(Key::Enter, false);
        let sent = asked(&mut q);
        assert_eq!(sent, ["System(Connect { ssid: [111, 116, 104, 101, 114], password: Some(Secret) })"]);
        // Wrong: it says so and keeps what was typed.
        q.state.wifi.as_mut().unwrap().joining = None;
        q.state.wifi.as_mut().unwrap().failed = Some((b"other".to_vec(), Failure::WrongPassword));
        q.build(q.accent);
        assert!(q.layout.list.iter().any(|el| el.label.as_ref().is_some_and(|l| l.text == "Wrong password")));
        assert_eq!(q.password.text, "s3cret");
        assert_eq!(q.key(Key::Escape, false), None, "the row first");
        assert!(q.password.text.is_empty());
        assert_eq!(q.key(Key::Escape, false), None, "then the page");
        assert_eq!(q.key(Key::Escape, false), Some(Effect::Close));
        // Closing the panel and joining clear it too.
        click(&mut q, Id::More(Tile::Wifi));
        click(&mut q, Id::Network(hash(b"other".to_vec())));
        q.key(Key::Text("again"), false);
        q.turned(false);
        assert!(q.password.text.is_empty() && q.row.is_none());
    }

    #[test]
    fn a_held_slider_stays_where_it_is_held() {
        let mut q = quick();
        let [x, y, w, h] = q.layout.rect(Id::Volume).unwrap();
        q.pointer(Pointer::Press { blocked: false }, (x + w - 1.0, y + h / 2.0), true, None);
        q.pointer(Pointer::Move, (x + h / 2.0 + (w - h) / 4.0, y + 300.0), false, None);
        q.update(state(), &mut |_, _| None, 1);
        assert_eq!(q.value(Id::Volume), Some(0.25));
        assert_eq!(asked(&mut q), ["System(SetVolume(1.0))", "System(SetVolume(0.25))"]);
        q.pointer(Pointer::Release, (x, y), true, None);
        assert_eq!(q.value(Id::Volume), Some(0.4), "then it follows again");
        q.build(q.accent);
        assert_eq!(q.wheel(x + 50.0, y + 10.0, 15.0), Some(true));
        assert!((q.value(Id::Volume).unwrap() - 0.35).abs() < 1e-6);
        asked(&mut q);
        q.focus = Some(Id::Volume);
        q.key(Key::Right, false);
        assert_eq!(asked(&mut q).len(), 1);
        assert_eq!(q.focus, Some(Id::Volume));
    }

    #[test]
    fn the_eye_leaves_the_typing_in_the_field() {
        let mut q = quick();
        click(&mut q, Id::More(Tile::Wifi));
        click(&mut q, Id::Network(hash(b"other".to_vec())));
        q.key(Key::Text("s3"), false);
        click(&mut q, Id::Show);
        assert_eq!(q.focus, Some(Id::Password));
        q.key(Key::Text("cret"), false);
        q.key(Key::Enter, false);
        assert_eq!(q.password.text, "s3cret");
        assert_eq!(asked(&mut q).len(), 1);
    }

    #[test]
    fn a_clicked_slider_takes_the_arrows_and_shows_no_ring_before_them() {
        let mut q = quick();
        let [x, y, w, h] = q.layout.rect(Id::Volume).unwrap();
        q.pointer(Pointer::Press { blocked: false }, (x + w / 2.0, y + h / 2.0), true, None);
        q.pointer(Pointer::Release, (x + w / 2.0, y + h / 2.0), true, None);
        assert!(q.focus == Some(Id::Volume) && q.quiet);
        asked(&mut q);
        q.key(Key::Right, false);
        assert!(!q.quiet && asked(&mut q).len() == 1);
    }

    #[test]
    fn a_click_during_a_page_change_acts_on_the_new_page() {
        let Some(font) = Font::load("sans") else { return };
        let fonts = (font, Font::load("sans").unwrap());
        let mut q = quick();
        q.stage.eases.animate = true;
        q.paint(&fonts, 1).unwrap();
        click(&mut q, Id::More(Tile::Wifi));
        q.paint(&fonts, 1).unwrap();
        assert!(q.stage.moving());
        click(&mut q, Id::Network(hash(b"saved".to_vec())));
        assert_eq!(asked(&mut q).len(), 1);
        for seconds in [1, 2] {
            q.stage.eases.tick(std::time::Instant::now() + std::time::Duration::from_secs(seconds));
            q.build(q.accent);
            q.paint(&fonts, 1).unwrap();
        }
        assert!(!q.stage.moving(), "no frame is asked for at rest");
    }

    #[test]
    fn keys_reach_everything_and_long_pages_follow() {
        let mut q = Quick::new(state(), 1.0, 250.0);
        q.build([0.5; 3]);
        click(&mut q, Id::More(Tile::Sound));
        assert_eq!(q.layout.size.1, 250.0, "no taller than the room");
        let mut seen = Vec::new();
        for _ in 0..8 {
            q.key(Key::Tab, false);
            q.build(q.accent);
            let [_, y, _, h] = q.layout.rect(q.focus.unwrap()).unwrap();
            assert!(y >= 0.0 && y + h <= 250.0, "{:?} {y} {h}", q.focus);
            seen.push(q.focus.unwrap());
        }
        assert!(seen.contains(&Id::Back) && seen.contains(&Id::StreamMute(7)) && seen.contains(&Id::Stream(7)));
    }

    #[test]
    fn leaving_takes_two_clicks_and_tiles_switch() {
        let mut q = quick();
        assert_eq!(click(&mut q, Id::Power), None);
        assert!(asked(&mut q).is_empty());
        assert_eq!(click(&mut q, Id::Session(Session::Restart)), Some(Effect::Close));
        assert_eq!(asked(&mut q), ["System(Session(Restart))"]);
        q.go(View::Main);
        click(&mut q, Id::Tile(Tile::Wifi));
        click(&mut q, Id::Tile(Tile::Screen));
        click(&mut q, Id::Tile(Tile::Sound));
        assert_eq!(asked(&mut q), ["System(Wifi(false))", "System(Night(true))", "System(Mute(true))"]);
    }

    #[test]
    fn a_tiles_arrow_is_in_the_middle_of_its_button() {
        let q = quick();
        let centre = |[x, y, w, h]: [f32; 4]| (x + w / 2.0, y + h / 2.0);
        let arrows: Vec<_> = q.layout.fixed.iter().filter(|el| el.icon.is_some_and(|i| i.0 == Icon::Right)).collect();
        let buttons: Vec<_> = q.layout.fixed.iter().filter(|el| matches!(el.id, Some(Id::More(_)))).collect();
        assert_eq!((arrows.len(), buttons.len()), (4, 4));
        for (arrow, button) in arrows.iter().zip(&buttons) {
            assert_eq!(centre(arrow.rect), centre(button.rect));
            let [x, y, _, h] = button.rect;
            let beside = |el: &&ui::El<Id>| el.label.is_some() && el.rect[1] < y + h && el.rect[1] + el.rect[3] > y && el.rect[0] < x;
            assert!(q.layout.fixed.iter().filter(beside).all(|el| el.rect[0] + el.rect[2] <= x), "text runs into it");
        }
    }

    #[test]
    fn bluetooth_switches_connects_and_says_what_is_wrong() {
        let device = |id: &str, connected| Paired { id: id.into(), name: id.into(), connected, battery: connected.then_some(60), ..Default::default() };
        let mut q = quick();
        q.state.bluetooth = Some(Bluetooth { on: true, devices: vec![device("phones", true), device("keys", false)], failed: false });
        let shows = |q: &Quick, words: &str| q.layout.fixed.iter().chain(&q.layout.list).any(|el| el.label.as_ref().is_some_and(|l| l.text == words));
        q.build(q.accent);
        assert!(shows(&q, "phones"), "the tile names the one connected");
        q.state.bluetooth.as_mut().unwrap().devices[1].connected = true;
        q.build(q.accent);
        assert!(shows(&q, "2 devices"));
        q.state.bluetooth.as_mut().unwrap().devices[1].connected = false;
        click(&mut q, Id::More(Tile::Bluetooth));
        assert!(shows(&q, "Connected · 60% battery"));
        click(&mut q, Id::Device(hash("keys".to_string())));
        assert!(shows(&q, "Connecting…") && q.layout.rect(Id::Device(hash("keys".to_string()))).is_none(), "left alone meanwhile");
        click(&mut q, Id::Device(hash("phones".to_string())));
        assert_eq!(asked(&mut q), ["System(BluetoothConnect(\"keys\"))", "System(BluetoothDisconnect(\"phones\"))"]);
        let keys = &mut q.state.bluetooth.as_mut().unwrap().devices[1];
        (keys.connecting, keys.failed) = (false, true);
        q.build(q.accent);
        assert!(shows(&q, "Could not connect"));
        click(&mut q, Id::Switch);
        assert!(shows(&q, "Bluetooth is off"));
        assert_eq!(asked(&mut q), ["System(Bluetooth(false))"], "the page's switch is not Wi-Fi's");
        q.go(View::Main);
        q.build(q.accent);
        assert!(shows(&q, "Off"));
        click(&mut q, Id::Tile(Tile::Bluetooth));
        assert!(shows(&q, "phones"));
        assert_eq!(asked(&mut q), ["System(Bluetooth(true))"]);
        click(&mut q, Id::More(Tile::Bluetooth));
        assert_eq!(click(&mut q, Id::BluetoothSettings), Some(Effect::Close));
    }

    fn second_screen(q: &mut Quick) {
        let long = "A monitor with a very long name that does not fit on one line of the panel";
        q.state.displays.insert(0, Display { id: "d1".into(), label: long.into(), internal: false, level: 0.8 });
    }

    #[test]
    fn each_display_has_its_own_slider_the_internal_one_first() {
        let mut q = quick();
        let one = q.layout.size.1;
        assert!(!q.layout.fixed.iter().any(|el| el.label.as_ref().is_some_and(|l| l.text == "Screen" && l.size < 12.0)), "one is as before");
        second_screen(&mut q);
        q.build(q.accent);
        assert_eq!(q.layout.size.1, one + 2.0 * 68.0 - 48.0);
        let ids = [Id::Brightness(hash("d0".to_string())), Id::Brightness(hash("d1".to_string()))];
        assert!(q.layout.rect(ids[0]).unwrap()[1] < q.layout.rect(ids[1]).unwrap()[1]);
        for (id, name) in ids.into_iter().zip(["d0", "d1"]) {
            let [x, y, w, h] = q.layout.rect(id).unwrap();
            q.pointer(Pointer::Press { blocked: false }, (x + w - 1.0, y + h / 2.0), true, None);
            q.pointer(Pointer::Release, (x, y), true, None);
            q.key(Key::Left, false);
            let sent = asked(&mut q);
            assert_eq!(sent.len(), 2);
            assert!(sent.iter().all(|a| a.starts_with(&format!("System(Brightness(\"{name}\""))), "{sent:?}");
            q.build(q.accent);
        }
        click(&mut q, Id::More(Tile::Screen));
        assert!(q.layout.rect(ids[0]).unwrap()[1] < q.layout.rect(ids[1]).unwrap()[1], "the page has the same order");
    }

    /// Phones, and a mouse, both connected.
    fn with_mouse() -> Quick {
        let device = |id: &str, kind| Paired { id: id.into(), name: id.into(), kind, connected: true, ..Default::default() };
        let mut q = quick();
        q.state.bluetooth = Some(Bluetooth { on: true, devices: vec![device("phones", Device::Headphones), device("mouse", Device::Input)], failed: false });
        q.build(q.accent);
        q
    }

    #[test]
    fn a_mouse_is_asked_about_before_it_is_disconnected() {
        let mut q = with_mouse();
        click(&mut q, Id::More(Tile::Bluetooth));
        let (mouse, phones) = (Id::Device(hash("mouse".to_string())), Id::Device(hash("phones".to_string())));
        click(&mut q, phones);
        assert_eq!(asked(&mut q), ["System(BluetoothDisconnect(\"phones\"))"], "at once");
        click(&mut q, mouse);
        assert!(asked(&mut q).is_empty() && q.layout.rect(Id::DisconnectNow).is_some());
        click(&mut q, Id::Stay);
        assert!(asked(&mut q).is_empty() && q.layout.rect(Id::DisconnectNow).is_none());
        click(&mut q, mouse);
        assert_eq!(q.key(Key::Escape, false), None, "the question first");
        assert!(q.confirm.is_none() && q.view == View::Bluetooth);
        click(&mut q, mouse);
        q.turned(false);
        assert!(q.confirm.is_none(), "closing forgets it");
        click(&mut q, mouse);
        click(&mut q, Id::DisconnectNow);
        assert_eq!(asked(&mut q), ["System(BluetoothDisconnect(\"mouse\"))"]);
    }

    #[test]
    fn switching_off_asks_only_with_a_mouse_or_keyboard_connected() {
        let mut q = with_mouse();
        // From the tile, which opens the page with the question, and from the page's switch.
        click(&mut q, Id::Tile(Tile::Bluetooth));
        assert!(asked(&mut q).is_empty() && q.view == View::Bluetooth && q.confirm.is_some());
        click(&mut q, Id::Stay);
        click(&mut q, Id::Switch);
        assert!(asked(&mut q).is_empty() && q.confirm.is_some());
        click(&mut q, Id::DisconnectNow);
        assert_eq!(asked(&mut q), ["System(Bluetooth(false))"]);
        let mut q = with_mouse();
        q.state.bluetooth.as_mut().unwrap().devices[1].connected = false;
        click(&mut q, Id::Tile(Tile::Bluetooth));
        assert_eq!(asked(&mut q), ["System(Bluetooth(false))"]);
    }

    fn found(name: &str) -> Found {
        Found { id: name.into(), name: name.into(), kind: Device::Input, signal: -50 }
    }

    /// On the pairing page, one device found.
    fn searching() -> Quick {
        let mut q = with_mouse();
        click(&mut q, Id::More(Tile::Bluetooth));
        click(&mut q, Id::PairNew);
        q.state.pairing = pairing::Search { searching: true, found: vec![found("keys")], ..Default::default() };
        q.build(q.accent);
        q
    }

    fn stage(q: &mut Quick, stage: Pairing) {
        let mut state = q.state.clone();
        state.pairing.attempt = Some(pairing::Attempt { id: "keys".into(), name: "keys".into(), kind: Device::Input, stage });
        q.update(state, &mut |_, _| None, 1);
        q.build(q.accent);
    }

    #[test]
    fn a_new_device_is_paired_from_the_search() {
        let mut q = searching();
        click(&mut q, Id::Found(hash("keys".to_string())));
        assert_eq!(asked(&mut q), ["System(Pair(\"keys\"))"]);
        stage(&mut q, Pairing::Confirm("000042".into()));
        assert!(q.layout.list.iter().any(|el| el.label.as_ref().is_some_and(|l| l.text == "000042")));
        assert!(asked(&mut q).is_empty(), "waits");
        click(&mut q, Id::PairYes);
        assert_eq!(asked(&mut q), ["System(PairAnswer(None))"]);
        stage(&mut q, Pairing::Enter { digits: false });
        assert_eq!(q.focus, Some(Id::Password));
        q.key(Key::Text("0000"), false);
        q.key(Key::SelectAll, false);
        assert_eq!(q.key(Key::Copy, false), None);
        q.key(Key::Enter, false);
        assert_eq!(asked(&mut q), ["System(PairAnswer(Some(Secret)))"]);
        assert!(q.password.text.is_empty());
        assert_eq!(q.key(Key::Escape, false), None);
        assert_eq!(asked(&mut q), ["System(PairCancel)"]);
        assert!(q.view == View::Pairing && q.attempt().is_none());
        stage(&mut q, Pairing::Done);
        assert_eq!(q.view, View::Bluetooth);
    }

    #[test]
    fn the_search_runs_only_while_its_page_is_open() {
        let mut panel = Panel { quick: searching(), zoom: 1.0, watcher: None, watched: None, open: true };
        panel.watch(true);
        assert_eq!(panel.watched, Some(Page::Pairing));
        panel.turned(false);
        assert_eq!(panel.watched, None, "closing");
        panel.turned(true);
        assert_eq!(panel.watched, Some(Page::Pairing));
        click(&mut panel.quick, Id::Back);
        panel.watch(true);
        assert!(panel.watched.is_none() && panel.quick.view == View::Bluetooth, "leaving");
    }

    #[test]
    #[ignore = "writes pictures of the panel to look at; run with SHOTS=folder"]
    fn shots() {
        let Ok(folder) = std::env::var("SHOTS") else { return };
        let fonts = (Font::load("sans").unwrap(), Font::load("sans:bold").unwrap());
        let shot = |q: &mut Quick, name: &str| {
            q.build([0.6, 0.55, 1.0]);
            let picture = q.paint(&fonts, 2).unwrap();
            let mut out = Pixmap::new(picture.width(), picture.height()).unwrap();
            out.fill(resvg::tiny_skia::Color::from_rgba8(30, 33, 42, 255));
            out.draw_pixmap(0, 0, picture.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
            out.save_png(format!("{folder}/{name}.png")).unwrap();
        };
        let mut q = quick();
        second_screen(&mut q);
        shot(&mut q, "displays");
        let mut q = with_mouse();
        click(&mut q, Id::More(Tile::Bluetooth));
        click(&mut q, Id::Device(hash("mouse".to_string())));
        shot(&mut q, "disconnect");
        click(&mut q, Id::Switch);
        shot(&mut q, "off");
        let mut q = searching();
        q.state.pairing.found.push(Found { id: "buds".into(), name: "Buds".into(), kind: Device::Headphones, signal: -70 });
        shot(&mut q, "found");
        stage(&mut q, Pairing::Confirm("004217".into()));
        q.state.pairing.found = vec![found("keys"), found("another one")];
        shot(&mut q, "passkey");
        stage(&mut q, Pairing::Enter { digits: false });
        shot(&mut q, "pin");
        q.state.pairing = pairing::Search { searching: true, ..Default::default() };
        shot(&mut q, "searching");
    }

    #[test]
    fn dark_one_colour_icons_turn_white() {
        let mut p = Pixmap::new(2, 1).unwrap();
        p.data_mut().copy_from_slice(&[20, 22, 25, 200, 0, 0, 0, 0]);
        whiten_dark(&mut p);
        assert_eq!(p.data(), [200, 200, 200, 200, 0, 0, 0, 0]);
        p.data_mut().copy_from_slice(&[120, 0, 0, 255, 0, 0, 0, 0]);
        whiten_dark(&mut p);
        assert_eq!(&p.data()[..4], [120, 0, 0, 255], "colour stays");
    }
}

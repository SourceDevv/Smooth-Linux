//! The system pill: an arrow for the tray, then what is in use or plugged in, the keyboard layout,
//! the network, Bluetooth, the sound and the battery.
use crate::paint::draw::{self, Look};
use crate::pills::organize::chevron;
use crate::pills::place::{Align, Place, SYSTEM};
use crate::services::system::{Command, State};
use crate::paint::text::Font;
use crate::paint::ui::{self, Icon};
use crate::{Pill, pills::clock, launcher::magnify, panels::panel, swap_red_blue};
use resvg::tiny_skia::Pixmap;
use smithay_client_toolkit::seat::pointer::AxisScroll;

/// Sizes at zoom 1: the hover highlights' distance from the edge, the arrow's button, the space
/// after it, the padding of the rest, an icon, the battery's icon, the spaces around them and the
/// percentage.
const PAD: f32 = 4.0;
const ARROW: f32 = 28.0;
const GAP: f32 = 4.0;
const INSET: f32 = 8.0;
const ICON: f32 = 15.0;
const CELL: f32 = 19.0;
const SPACE: f32 = 15.0;
const LABEL: f32 = 7.0;
/// Room for one letter of the keyboard layout.
const LETTER: f32 = 8.0;
pub const TEXT: f32 = ui::TEXT;
/// How much one notch of the wheel changes the volume.
const STEP: f32 = 0.05;

/// The half of the pill a point is on.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Part {
    Arrow,
    Rest,
}

/// What the closed pill shows of the system; nothing for parts it does not have.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Shown {
    pub camera: bool,
    pub drive: bool,
    /// The short name of the keyboard layout, ending in zeros.
    pub keyboard: Option<[char; 3]>,
    pub network: Option<Icon>,
    /// Only with an adapter.
    pub bluetooth: Option<Icon>,
    pub volume: Option<Icon>,
    /// Percentage, and whether it is charging.
    pub battery: Option<(u8, bool)>,
}

impl Shown {
    pub fn of(state: &State) -> Shown {
        let network = state.wifi.as_ref().filter(|w| w.present || w.wired).map(|w| {
            if w.wired {
                Icon::Wired
            } else if !w.enabled {
                Icon::WifiOff
            } else {
                let strength = w.networks.iter().find(|n| n.connected).map(|n| n.strength);
                Icon::Wifi(strength.map_or(0, |s| if s >= 67 { 3 } else if s >= 34 { 2 } else { 1 }))
            }
        });
        let volume = state.sound.as_ref().map(|s| {
            if s.muted || s.volume <= 0.0 {
                Icon::VolumeMuted
            } else {
                Icon::Volume(if s.volume > 0.66 { 3 } else if s.volume > 0.33 { 2 } else { 1 })
            }
        });
        let battery = state.battery.map(|b| (b.percent.round().clamp(0.0, 100.0) as u8, b.charging));
        let bluetooth = state.bluetooth.as_ref().map(|b| if b.on { Icon::Bluetooth } else { Icon::BluetoothOff });
        let keyboard = state.keyboard.as_ref().and_then(|k| {
            let mut name = k.layouts.get(k.current)?.0.chars();
            Some(std::array::from_fn(|_| name.next().unwrap_or('\0')))
        });
        Shown { camera: !state.camera.is_empty(), drive: !state.drives.list.is_empty(), keyboard, network, bluetooth, volume, battery }
    }

    fn icons(&self) -> impl Iterator<Item = Icon> {
        [self.camera.then_some(Icon::Camera), self.drive.then_some(Icon::Usb)].into_iter().flatten()
    }

    /// Its text and the room it has at zoom 1.
    fn layout(&self) -> Option<(String, f32)> {
        let name: String = self.keyboard?.into_iter().filter(|&c| c != '\0').collect();
        let room = name.chars().count() as f32 * LETTER;
        Some((name, room))
    }

    /// Width of what follows the arrow at zoom 1, with room for `percent`, the width of "100%".
    fn rest(&self, percent: f32) -> f32 {
        let new = self.icons().map(|_| ICON).chain(self.layout().map(|l| l.1));
        let icons = [self.network, self.bluetooth, self.volume].into_iter().flatten().map(|_| ICON);
        let battery = self.battery.map(|_| CELL + LABEL + percent);
        let (n, sum) = new.chain(icons).chain(battery).fold((0, 0.0), |(n, sum), w| (n + 1, sum + w));
        if n == 0 { 0.0 } else { INSET * 2.0 + sum + SPACE * (n - 1) as f32 }
    }

    /// Width of the pill at zoom 1.
    fn width(&self, percent: f32) -> f32 {
        let rest = self.rest(percent);
        PAD * 2.0 + ARROW + if rest > 0.0 { GAP + rest } else { 0.0 }
    }
}

type FaceKey = (draw::Geometry, Look, u32, Shown, u32, Option<Part>, [u32; 3]);

pub struct SystemPill {
    pub shown: Shown,
    /// Width of "100%" at zoom 1; 0 without a font, and then there is no pill.
    percent: f32,
    /// Width of the pill at zoom 1.
    pub width: f32,
    bold: Option<Font>,
    pub hover: Option<Part>,
    /// How far the arrow has turned over, 0 to 1.
    pub turn: f32,
    /// Painted again since it was last put on the bar's surface.
    pub changed: bool,
    /// What the left button went down on, in the bar's surface.
    pub pressed: Option<Part>,
    face: Option<(FaceKey, Pixmap)>,
    /// Asked for and not reported back yet, so quick notches add up.
    volume: Option<f32>,
    /// Part of a notch of the wheel.
    wheel: f32,
}

impl SystemPill {
    pub fn new(bold: Option<Font>) -> SystemPill {
        let percent = bold.as_ref().map_or(0.0, |f| f.width("100%", TEXT).ceil());
        let shown = Shown::default();
        let width = if bold.is_some() { shown.width(percent) } else { 0.0 };
        SystemPill { shown, percent, width, bold, hover: None, turn: 0.0, changed: false, pressed: None, face: None, volume: None, wheel: 0.0 }
    }

    /// Which part is `x` logical pixels from the pill's left.
    pub fn part(&self, x: f64, zoom: f32) -> Part {
        if x < f64::from((PAD + ARROW + GAP / 2.0) * zoom) || self.shown.rest(self.percent) == 0.0 { Part::Arrow } else { Part::Rest }
    }

    /// Draw what the pill shows over its glass at `[x, y, w, h]` of logical pixels, in RGBA.
    #[allow(clippy::too_many_arguments)]
    fn content(&self, out: &mut Pixmap, [x, y, _, h]: [f32; 4], geo: &draw::Geometry, scale: u32, accent: [f32; 3], turn: f32, hover: Option<Part>) {
        let s = scale as f32;
        let z = geo.zoom * s;
        let (x, y, h) = (x * s, y * s, h * s);
        let white = |a: f32| [1.0, 1.0, 1.0, a];
        let middle = (y + h / 2.0).round();
        let rest = self.shown.rest(self.percent);
        if let Some(part) = hover {
            let (from, width) = match part {
                Part::Arrow => (PAD, ARROW),
                Part::Rest => (PAD + ARROW + GAP, rest),
            };
            let radius = (geo.radius as f32 * s - PAD * z).max(6.0 * z);
            draw::fill(&mut out.as_mut(), [x + from * z, y + PAD * z, width * z, h - PAD * 2.0 * z], radius, white(0.10));
        }

        // Away from the screen edge, turning over while the tray is open.
        let angle = turn * std::f32::consts::PI;
        let away = if geo.top { -1.0 } else { 1.0 };
        let way = (angle.sin() * away, -angle.cos() * away);
        chevron(&mut out.as_mut(), (x + (PAD + ARROW / 2.0) * z, middle), way, 4.5 * z, 1.3 * z, white(0.9));

        // Centred in the room kept for a full battery, so both ends look alike.
        let spare = match (&self.bold, self.shown.battery) {
            (Some(bold), Some((percent, _))) => (self.percent - bold.width(&format!("{percent}%"), TEXT)).max(0.0),
            _ => 0.0,
        };
        let mut at = x + (PAD + ARROW + GAP + INSET + spare / 2.0) * z;
        for icon in self.shown.icons() {
            ui::draw_icon(out, icon, (at + ICON / 2.0 * z).round(), middle, (ICON * z).round(), white(0.95));
            at += (ICON + SPACE) * z;
        }
        if let (Some((name, room)), Some(bold)) = (self.shown.layout(), &self.bold) {
            let left = at + (room * z - bold.width(&name, TEXT * z)) / 2.0;
            bold.draw(&mut out.as_mut(), &name, left.round(), middle, TEXT * z, white(0.97));
            at += (room + SPACE) * z;
        }
        for icon in [self.shown.network, self.shown.bluetooth, self.shown.volume].into_iter().flatten() {
            ui::draw_icon(out, icon, (at + ICON / 2.0 * z).round(), middle, (ICON * z).round(), white(0.95));
            at += (ICON + SPACE) * z;
        }
        if let Some((percent, charging)) = self.shown.battery {
            let icon = Icon::Battery { level: f32::from(percent) / 100.0, charging };
            let color = if charging { [accent[0], accent[1], accent[2], 1.0] } else { white(0.95) };
            ui::draw_icon(out, icon, (at + CELL / 2.0 * z).round(), middle, (CELL * z).round(), color);
            if let Some(bold) = &self.bold {
                bold.draw(&mut out.as_mut(), &format!("{percent}%"), (at + (CELL + LABEL) * z).round(), middle, TEXT * z, white(0.97));
            }
        }
    }

    /// The pill's glass with its content and shadow, in RGBA.
    pub fn picture(&self, look: &Look, geo: &draw::Geometry, scale: u32, accent: [f32; 3], turn: f32, hover: Option<Part>) -> Option<Pixmap> {
        let panel = clock::capsule(geo, geo.tail_width());
        let mut out = panel.paint(look, scale)?;
        self.content(&mut out, panel.rect, geo, scale, accent, turn, hover);
        Some(out)
    }

    /// The content alone, on a pill-sized picture.
    fn bare(&self, geo: &draw::Geometry, scale: u32, accent: [f32; 3]) -> Option<Pixmap> {
        let (w, h) = (geo.tail_width(), geo.height);
        let mut out = Pixmap::new(w as u32 * scale, h as u32 * scale)?;
        self.content(&mut out, [0.0, 0.0, w as f32, h as f32], geo, scale, accent, self.turn, None);
        Some(out)
    }

    /// [`Self::picture`] as it is now, painted only when it changes, its red and blue already as
    /// `wl_shm` wants them.
    pub fn face(&mut self, geo: draw::Geometry, look: Look, scale: u32, accent: [f32; 3]) -> Option<&Pixmap> {
        // Only the sizes matter, not how wide the bar is.
        let sizes = draw::Geometry { apps: 0, pins: 0, room: 0, extra: 0, ..geo };
        let key = (sizes, look, scale, self.shown, self.turn.to_bits(), self.hover, accent.map(f32::to_bits));
        if self.face.as_ref().is_none_or(|(k, _)| *k != key) {
            let mut pixels = self.picture(&look, &geo, scale, accent, self.turn, self.hover)?;
            swap_red_blue(pixels.data_mut());
            self.face = Some((key, pixels));
            self.changed = true;
        }
        self.face.as_ref().map(|(_, p)| p)
    }
}

impl Pill {
    /// Where the arrow is heading: turned while the tray is open.
    pub(crate) fn turn_target(&self) -> f32 {
        if self.panel.showing(panel::Kind::Tray) { 1.0 } else { 0.0 }
    }

    pub(crate) fn system_turn(&mut self, dt: f32) {
        let to = self.turn_target();
        self.system_pill.turn = if self.theme.animate { magnify::ease(self.system_pill.turn, to, dt) } else { to };
    }

    pub(crate) fn system_hover(&mut self, hover: Option<Part>) {
        if self.system_pill.hover != hover {
            self.system_pill.hover = hover;
            self.redraw();
        }
    }

    /// The system reported something new.
    pub(crate) fn system_changed(&mut self) {
        let Some(system) = &self.system else { return };
        let shown = Shown::of(system.state());
        let pill = &mut self.system_pill;
        pill.volume = None;
        if shown == pill.shown || pill.width == 0.0 {
            return;
        }
        pill.shown = shown;
        let width = shown.width(pill.percent);
        if width != pill.width {
            pill.width = width;
            self.refit();
            self.system_resized();
        }
        self.redraw();
    }

    /// What grew out of the pill, and stayed open while it changed width, goes back to it as it
    /// is now.
    fn system_resized(&mut self) {
        // Where the bar is heading, not where its width is on the way.
        let [x, _, w, _] = self.pill_rect_in(SYSTEM, self.geo);
        let geo = self.side_geo(SYSTEM);
        let face = self.system_pill.bare(&geo, self.scale, self.theme.accent);
        self.panel_return_to(panel::Kind::System, (x, w), face);
        let px = |v: f32| (v * geo.zoom).round() as i32;
        self.panel_return_to(panel::Kind::Tray, (x + px(PAD), px(ARROW)), None);
    }

    /// The arrow opens the tray flyout, the rest quick settings.
    pub(crate) fn system_click(&mut self, part: Part) {
        let [x, y, w, h] = self.pill_rect(SYSTEM);
        let geo = self.side_geo(SYSTEM);
        let place = self.side_place(SYSTEM);
        if part == Part::Arrow {
            let px = |v: f32| (v * geo.zoom).round() as i32;
            let button = [x + px(PAD), y, px(ARROW), h];
            self.tray_toggle(button, button, Place { align: Align::Center, ..place });
            return;
        }
        // Centred beside other pills, it grows away from them, which stay usable.
        let joined = self.has_neighbour(SYSTEM);
        let align = if joined && place.align == Align::Center { Align::Left } else { place.align };
        let face = self.system_pill.bare(&geo, self.scale, self.theme.accent);
        self.quick_toggle([x, y, w, h], Place { align, ..place }, joined, face);
    }

    /// Volume in steps; raising it unmutes.
    pub(crate) fn system_wheel(&mut self, scroll: AxisScroll) {
        let Some(system) = &self.system else { return };
        let Some(sound) = &system.state().sound else { return };
        let notches = if scroll.value120 != 0 { scroll.value120 as f32 / 120.0 } else { (scroll.absolute / 15.0) as f32 };
        // Scrolling down is positive.
        let pill = &mut self.system_pill;
        pill.wheel -= notches;
        let whole = pill.wheel.trunc();
        pill.wheel -= whole;
        let from = pill.volume.unwrap_or(sound.volume);
        let to = step(from, whole);
        if whole > 0.0 && sound.muted {
            system.send(Command::Mute(false));
        }
        if to != from {
            pill.volume = Some(to);
            system.send(Command::SetVolume(to));
        }
    }
}

/// `from` after `notches` of the wheel: never past full from here, nor down to it from above by
/// turning up.
pub fn step(from: f32, notches: f32) -> f32 {
    (from + notches * STEP).clamp(0.0, from.max(1.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::bluetooth::Bluetooth;
    use crate::services::system::{Battery, Network, Sound, Wifi};

    #[test]
    fn shows_only_what_the_system_has() {
        assert_eq!(Shown::of(&State::default()), Shown::default());
        let mut state = State {
            sound: Some(Sound { volume: 0.5, ..Default::default() }),
            wifi: Some(Wifi { present: true, enabled: true, networks: vec![Network { connected: true, strength: 40, ..Default::default() }], ..Default::default() }),
            battery: Some(Battery { percent: 79.6, charging: true, ..Default::default() }),
            ..Default::default()
        };
        assert_eq!(Shown::of(&state), Shown { network: Some(Icon::Wifi(2)), volume: Some(Icon::Volume(2)), battery: Some((80, true)), ..Default::default() });
        state.wifi = Some(Wifi { wired: true, ..Default::default() });
        state.sound = Some(Sound { volume: 0.5, muted: true, ..Default::default() });
        assert_eq!((Shown::of(&state).network, Shown::of(&state).volume), (Some(Icon::Wired), Some(Icon::VolumeMuted)));
        state.bluetooth = Some(Bluetooth::default());
        assert_eq!(Shown::of(&state).bluetooth, Some(Icon::BluetoothOff));
        state.bluetooth = Some(Bluetooth { on: true, ..Default::default() });
        assert_eq!(Shown::of(&state).bluetooth, Some(Icon::Bluetooth));
        state.wifi = Some(Wifi::default());
        state.battery = None;
        assert_eq!((Shown::of(&state).network, Shown::of(&state).battery), (None, None), "no device, not wired");
    }

    #[test]
    fn the_width_follows_the_parts_and_the_arrow_has_its_own_half() {
        let all = Shown { network: Some(Icon::Wifi(3)), bluetooth: Some(Icon::Bluetooth), volume: Some(Icon::Volume(1)), battery: Some((5, false)), ..Default::default() };
        let more = Shown { camera: true, drive: true, keyboard: Some(['U', 'S', '\0']), ..all };
        assert_eq!(more.width(30.0) - all.width(30.0), 2.0 * (ICON + SPACE) + 2.0 * LETTER + SPACE);
        assert_eq!(all.width(30.0), Shown { battery: Some((100, true)), ..all }.width(30.0), "no twitching");
        assert!(all.width(30.0) > Shown { battery: None, ..all }.width(30.0));
        assert_eq!(all.width(30.0) - Shown { bluetooth: None, ..all }.width(30.0), ICON + SPACE);
        assert_eq!(Shown::default().width(30.0), PAD * 2.0 + ARROW);
        let mut pill = SystemPill::new(None);
        assert_eq!(pill.part(100.0, 1.0), Part::Arrow, "nothing else there");
        pill.shown = all;
        assert_eq!((pill.part(10.0, 1.0), pill.part(40.0, 1.0)), (Part::Arrow, Part::Rest));
    }
}

//! The settings window, run as its own process (`smooth-linux --settings`).
use smithay_client_toolkit::{
    activation::{ActivationHandler, ActivationState, RequestData},
    background_effect::{BackgroundEffectHandler, BackgroundEffectState},
    compositor::{CompositorHandler, CompositorState, FrameCallbackData, Region},
    delegate_registry,
    dispatch2::Dispatch2,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        pointer::{BTN_LEFT, PointerEvent, PointerEventKind, PointerHandler},
    },
    shell::{
        WaylandSurface,
        xdg::{
            XdgShell,
            window::{DecorationMode, Window, WindowConfigure, WindowDecorations, WindowHandler},
        },
    },
    shm::{Shm, ShmHandler, slot::SlotPool},
};
use std::{error::Error, path::PathBuf, time::{Duration, Instant}};
use wayland_client::{
    Connection, QueueHandle, WEnum,
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
};
use wayland_protocols::ext::background_effect::v1::client::{
    ext_background_effect_manager_v1::Capability as Effect,
    ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1,
};

use crate::config::{self, Config, Key};
use crate::place::{DESKTOPS, ISLAND, Place, SYSTEM, TEMPERATURES, USAGE};
use crate::sensors;
use crate::theme::Theme;
use crate::{draw, sys, text::Font, theme};
use resvg::tiny_skia::{LineCap, Paint, PathBuilder, Pixmap, PixmapMut, Stroke, Transform};

pub const APP_ID: &str = "smooth-linux-settings";
const TITLE: &str = "Smooth Linux Settings";

pub const WIDTH: i32 = 600;
const HEIGHT: i32 = 450;
const MARGIN: i32 = 12;
const CARD: i32 = 44;
const STEP: i32 = 50;
/// Height of our own title bar, when the compositor draws none.
const HEADER: i32 = 40;
const SIDEBAR: i32 = 160;
/// Where the cards begin, right of the sidebar, and below the category title.
const LEFT: i32 = SIDEBAR + MARGIN;
const CARDS: i32 = 50;
const ITEM: i32 = 34;
const TRACK: (f32, f32) = (336.0, 512.0);
const VALUE_RIGHT: f32 = 574.0;
/// Where a pill's three-way choice starts, wider than the other controls, and its parts.
const CHOICE: f32 = 300.0;
const CHOICES: [&str; 3] = ["Always visible", "When covered", "Auto-hide"];
/// The hardware pills' styles, in the order of their values.
const STYLES: [&str; 3] = ["Full", "Ring", "Number"];
/// The category the hardware pills open.
const HARDWARE: usize = 5;
/// Between the centres of two swatches.
const PITCH: f32 = 26.0;

/// Graphite, black, navy, purple, plum, forest, brown: hue, saturation, brightness.
const BACKGROUNDS: [[f32; 3]; 7] = [[220.0, 6.0, 12.0], [0.0, 0.0, 1.0], [222.0, 55.0, 14.0], [265.0, 45.0, 16.0], [315.0, 42.0, 14.0], [145.0, 45.0, 11.0], [25.0, 45.0, 12.0]];
const TINT: [Key; 3] = [Key::BackgroundHue, Key::BackgroundSaturation, Key::BackgroundBrightness];

/// Linux key codes, the same on every layout.
mod key {
    pub const ESC: u32 = 1;
    pub const TAB: u32 = 15;
    pub const ENTER: u32 = 28;
    pub const SPACE: u32 = 57;
    pub const KP_ENTER: u32 = 96;
    pub const UP: u32 = 103;
    pub const LEFT: u32 = 105;
    pub const RIGHT: u32 = 106;
    pub const DOWN: u32 = 108;
}

#[derive(Clone, Copy)]
enum Row {
    Slider(Key, &'static str),
    Switch(Key, &'static str),
    /// Whether a pill hides: its auto-hide key, its hide-when-covered key and the label.
    Choice(Key, Key, &'static str),
    /// A label and the button that opens the overlay.
    Button(&'static str, &'static str),
    /// Round colours to pick from, the first one the system's: the background or the accent.
    Swatches(Key, &'static str),
    /// One of three, side by side: the key that holds which, and the label.
    Segments(Key, &'static str),
    /// The graphics card; a press takes the next.
    Card(&'static str),
}

const CATEGORIES: [(&str, &[Row]); 7] = [
    ("Layout", &[Row::Slider(Key::BarSize, "Bar size"), Row::Slider(Key::IconSize, "Icon size"), Row::Slider(Key::Radius, "Corner radius"), Row::Slider(Key::Gap, "Distance from edge"), Row::Button("Pill positions", "Reorganize"), Row::Switch(Key::DesktopsPill, "Desktops pill")]),
    ("Appearance", &[Row::Slider(Key::Opacity, "Glass opacity"), Row::Slider(Key::Border, "Border brightness"), Row::Slider(Key::Shadow, "Shadow"), Row::Slider(Key::Gloss, "Gloss")]),
    ("Colors", &[Row::Swatches(Key::BackgroundCustom, "Background"), Row::Slider(Key::BackgroundHue, "Hue"), Row::Slider(Key::BackgroundSaturation, "Saturation"), Row::Slider(Key::BackgroundBrightness, "Brightness"), Row::Swatches(Key::Accent, "Accent")]),
    ("Animation", &[Row::Switch(Key::Magnify, "Magnification"), Row::Slider(Key::Strength, "Magnify strength")]),
    ("Behavior", &[Row::Choice(Key::AutoHide, Key::HideCovered, "Hide taskbar"), Row::Choice(Key::ClockAutoHide, Key::ClockHideCovered, "Hide clock"), Row::Choice(Key::SystemAutoHide, Key::SystemHideCovered, "Hide system pill"), Row::Choice(Key::DesktopsAutoHide, Key::DesktopsHideCovered, "Hide desktops pill"), Row::Slider(Key::HideDelay, "Hide delay"), Row::Switch(Key::DynamicDesktops, "Dynamic desktops"), Row::Switch(Key::Notifications, "Notifications")]),
    ("Hardware", &[Row::Switch(Key::CpuUsage, "Processor usage"), Row::Switch(Key::GpuUsage, "Graphics usage"), Row::Switch(Key::CpuTemperature, "Processor temperature"), Row::Switch(Key::GpuTemperature, "Graphics temperature"), Row::Card("Graphics card"), Row::Segments(Key::Meters, "Style"), Row::Choice(Key::UsageAutoHide, Key::UsageHideCovered, "Hide usage"), Row::Choice(Key::TemperaturesAutoHide, Key::TemperaturesHideCovered, "Hide temperatures")]),
    ("Island", &[Row::Switch(Key::Island, "Island pill"), Row::Switch(Key::IslandMedia, "Media"), Row::Switch(Key::IslandTimer, "Timer"), Row::Switch(Key::IslandJobs, "File jobs"), Row::Choice(Key::IslandAutoHide, Key::IslandHideCovered, "Hide island")]),
];

fn value_text(key: Key, value: f32) -> String {
    match key {
        Key::Radius | Key::Gap => format!("{value:.0} px"),
        Key::Strength => format!("{value:.2}x"),
        Key::HideDelay => format!("{value:.0} ms"),
        Key::BackgroundHue => format!("{value:.0}\u{b0}"),
        _ => format!("{value:.0}%"),
    }
}

fn swatches(key: Key) -> usize {
    1 + if key == Key::Accent { theme::ACCENTS.len() } else { BACKGROUNDS.len() }
}

/// Centre of swatch `i`: against the right, the system's a little apart.
fn swatch(key: Key, i: usize) -> f32 {
    VALUE_RIGHT - 10.0 - PITCH * (swatches(key) - 1 - i) as f32 - if i == 0 { 6.0 } else { 0.0 }
}

/// The controls and their state, without any Wayland.
pub struct Form {
    pub config: Config,
    pub category: usize,
    /// 0 is the sidebar, then one per control of the category, then the reset button.
    pub focus: usize,
    /// The focus ring shows once the keyboard is used.
    keyboard: bool,
    drag: Option<usize>,
    /// Our own title bar is drawn.
    pub header: bool,
    /// The overlay was asked for.
    pub reorganize: bool,
    /// What the background's sliders show while it follows the system.
    pub system_hue: f32,
    /// The graphics cards there are, once asked for.
    pub cards: Option<Vec<String>>,
}

impl Form {
    pub fn new(config: Config) -> Form {
        Form { config, category: 0, focus: 0, keyboard: false, drag: None, header: false, reorganize: false, system_hue: 250.0, cards: None }
    }

    /// Start at the category of this name, whatever its case.
    pub fn show(&mut self, name: &str) {
        self.category = CATEGORIES.iter().position(|(c, _)| c.eq_ignore_ascii_case(name)).unwrap_or(0);
    }

    /// What the graphics card setting can be: automatic, each card, all.
    fn card_choices(&self) -> Vec<&str> {
        let cards = self.cards.iter().flatten().map(String::as_str);
        std::iter::once("").chain(cards).chain([sensors::ALL]).collect()
    }

    /// The card's name as shown; one that is gone is automatic.
    fn card_text(&self) -> &str {
        match self.config.gpu.as_str() {
            sensors::ALL => "All cards",
            "" => "Automatic",
            gone if self.cards.as_ref().is_some_and(|c| !c.is_empty() && !c.iter().any(|c| c == gone)) => "Automatic",
            name => name,
        }
    }

    /// The next card `steps` on, round again.
    fn turn_card(&mut self, steps: isize) -> bool {
        let choices = self.card_choices();
        let now = choices.iter().position(|&c| c == self.config.gpu).unwrap_or(0);
        let next = choices[(now as isize + steps).rem_euclid(choices.len() as isize) as usize].to_string();
        let changed = next != self.config.gpu;
        self.config.gpu = next;
        changed
    }

    fn rows(&self) -> &'static [Row] {
        CATEGORIES[self.category].1
    }

    fn top(&self) -> i32 {
        if self.header { HEADER } else { 0 }
    }

    pub fn height(&self) -> i32 {
        self.top() + HEIGHT
    }

    /// The close button of our own title bar.
    pub fn on_close(&self, x: f32, y: f32) -> bool {
        self.header && x >= (WIDTH - HEADER) as f32 && y < HEADER as f32
    }

    /// Top of card `i`, and of sidebar entry `i`, and of the reset button.
    fn card_top(&self, i: usize) -> i32 {
        self.top() + CARDS + STEP * i as i32
    }

    fn item_top(&self, i: usize) -> i32 {
        self.top() + MARGIN + (ITEM + 4) * i as i32
    }

    fn reset_top(&self) -> i32 {
        self.height() - MARGIN - ITEM
    }

    fn enabled(&self, row: usize) -> bool {
        match self.rows()[row] {
            Row::Slider(Key::Strength, _) => self.config.on(Key::Magnify),
            Row::Slider(Key::HideDelay, _) => [Key::AutoHide, Key::ClockAutoHide, Key::SystemAutoHide, Key::HideCovered, Key::ClockHideCovered, Key::SystemHideCovered, Key::DesktopsAutoHide, Key::DesktopsHideCovered, Key::UsageAutoHide, Key::UsageHideCovered, Key::TemperaturesAutoHide, Key::TemperaturesHideCovered, Key::IslandAutoHide, Key::IslandHideCovered].into_iter().any(|k| self.config.on(k)),
            Row::Choice(Key::UsageAutoHide, ..) => (self.config.on(Key::CpuUsage) || self.config.on(Key::GpuUsage)) && Place::all(&self.config)[USAGE] != Place::bar(&self.config),
            Row::Choice(Key::TemperaturesAutoHide, ..) => (self.config.on(Key::CpuTemperature) || self.config.on(Key::GpuTemperature)) && Place::all(&self.config)[TEMPERATURES] != Place::bar(&self.config),
            Row::Choice(Key::IslandAutoHide, ..) => self.config.on(Key::Island) && Place::all(&self.config)[ISLAND] != Place::bar(&self.config),
            // In the bar's place they are one with it, and hide together.
            Row::Choice(Key::ClockAutoHide, ..) => Place::clock(&self.config) != Place::bar(&self.config),
            Row::Choice(Key::SystemAutoHide, ..) => Place::all(&self.config)[SYSTEM] != Place::bar(&self.config),
            Row::Choice(Key::DesktopsAutoHide, ..) => self.config.on(Key::DesktopsPill) && Place::all(&self.config)[DESKTOPS] != Place::bar(&self.config),
            _ => true,
        }
    }

    fn row_at(&self, x: f32, y: f32) -> Option<usize> {
        let y = y as i32;
        let inside = |&i: &usize| (self.card_top(i)..self.card_top(i) + CARD).contains(&y);
        (0..self.rows().len()).find(inside).filter(|&i| x >= LEFT as f32 && x < (WIDTH - MARGIN) as f32 && self.enabled(i))
    }

    /// What the control of `key` shows.
    fn value(&self, key: Key) -> f32 {
        match TINT.iter().position(|&k| k == key) {
            Some(i) if !self.config.on(Key::BackgroundCustom) => [self.system_hue.round(), theme::SYSTEM_TINT[0], theme::SYSTEM_TINT[1]][i],
            _ => self.config.get(key),
        }
    }

    fn set(&mut self, key: Key, value: f32) -> bool {
        let spec = key.spec();
        let value = ((value / spec.step).round() * spec.step).clamp(spec.min, spec.max);
        let before = self.config.get(key);
        if TINT.contains(&key) && !self.config.on(Key::BackgroundCustom) {
            if value == self.value(key) {
                return false;
            }
            // Tuning starts from the system's colour.
            for (key, value) in TINT.map(|k| (k, self.value(k))) {
                self.config.set(key, value);
            }
            self.config.set(Key::BackgroundCustom, 1.0);
            self.config.set(key, value);
            return true;
        }
        self.config.set(key, value);
        self.config.get(key) != before
    }

    /// The swatch in use; none for a background tuned by hand.
    fn chosen(&self, key: Key) -> Option<usize> {
        if key == Key::Accent {
            return Some(self.config.get(key).round() as usize);
        }
        if !self.config.on(key) {
            return Some(0);
        }
        let tint = TINT.map(|k| self.config.get(k));
        BACKGROUNDS.iter().position(|&preset| preset == tint).map(|i| i + 1)
    }

    fn choose(&mut self, key: Key, i: usize) -> bool {
        if self.chosen(key) == Some(i) {
            return false;
        }
        if key == Key::Accent {
            return self.set(key, i as f32);
        }
        if let Some(preset) = i.checked_sub(1) {
            for (key, value) in TINT.into_iter().zip(BACKGROUNDS[preset]) {
                self.config.set(key, value);
            }
        }
        self.config.set(key, if i == 0 { 0.0 } else { 1.0 });
        true
    }

    fn slide_to(&mut self, row: usize, x: f32) -> bool {
        let Row::Slider(key, _) = self.rows()[row] else { return false };
        let t = ((x - TRACK.0) / (TRACK.1 - TRACK.0)).clamp(0.0, 1.0);
        let spec = key.spec();
        self.set(key, spec.min + t * (spec.max - spec.min))
    }

    /// Which of [`CHOICES`] a pill's two keys say.
    fn hiding(&self, auto: Key, covered: Key) -> usize {
        if self.config.on(auto) { 2 } else { usize::from(self.config.on(covered)) }
    }

    fn set_hiding(&mut self, auto: Key, covered: Key, i: usize) -> bool {
        if self.hiding(auto, covered) == i {
            return false;
        }
        self.config.set(auto, f32::from(u8::from(i == 2)));
        self.config.set(covered, f32::from(u8::from(i == 1)));
        true
    }

    fn flip(&mut self, row: usize) -> bool {
        match self.rows()[row] {
            Row::Switch(key, _) => self.set(key, 1.0 - self.config.get(key)),
            Row::Choice(auto, covered, _) => self.set_hiding(auto, covered, (self.hiding(auto, covered) + 1) % CHOICES.len()),
            Row::Slider(..) | Row::Swatches(..) => false,
            Row::Segments(key, _) => self.set(key, (self.config.get(key) + 1.0) % STYLES.len() as f32),
            Row::Card(_) => self.turn_card(1),
            Row::Button(..) => {
                self.reorganize = true;
                false
            }
        }
    }

    /// Everything back to its default, in every category.
    fn reset(&mut self) -> bool {
        let mut fresh = Config::default();
        // Keep what this version does not know about.
        std::mem::swap(&mut fresh, &mut self.config);
        for key in Key::ALL {
            fresh.set(key, self.config.get(key));
        }
        fresh.gpu.clear();
        self.config = fresh;
        true
    }

    /// The left button went down. Returns whether a setting changed.
    pub fn press(&mut self, x: f32, y: f32) -> bool {
        self.keyboard = false;
        if x < SIDEBAR as f32 {
            let inside = |top: i32| (top..top + ITEM).contains(&(y as i32));
            if inside(self.reset_top()) {
                self.focus = self.rows().len() + 1;
                return self.reset();
            }
            if let Some(i) = (0..CATEGORIES.len()).find(|&i| inside(self.item_top(i))) {
                (self.category, self.focus) = (i, 0);
            }
            return false;
        }
        let Some(row) = self.row_at(x, y) else { return false };
        self.focus = row + 1;
        match self.rows()[row] {
            Row::Slider(..) if (TRACK.0 - 10.0..=TRACK.1 + 10.0).contains(&x) => {
                self.drag = Some(row);
                self.slide_to(row, x)
            }
            Row::Slider(..) => false,
            Row::Choice(auto, covered, _) if x >= CHOICE => {
                let i = ((x - CHOICE) / (VALUE_RIGHT - CHOICE) * CHOICES.len() as f32) as usize;
                self.set_hiding(auto, covered, i.min(CHOICES.len() - 1))
            }
            Row::Choice(..) => false,
            Row::Segments(key, _) if x >= CHOICE => {
                let i = ((x - CHOICE) / (VALUE_RIGHT - CHOICE) * STYLES.len() as f32) as usize;
                self.set(key, i.min(STYLES.len() - 1) as f32)
            }
            Row::Segments(..) => false,
            Row::Card(_) if x >= CHOICE => self.flip(row),
            Row::Card(_) => false,
            Row::Button(..) if x >= TRACK.0 => self.flip(row),
            Row::Button(..) => false,
            Row::Switch(..) => self.flip(row),
            Row::Swatches(key, _) => (0..swatches(key)).find(|&i| (x - swatch(key, i)).abs() <= PITCH / 2.0).is_some_and(|i| self.choose(key, i)),
        }
    }

    pub fn drag(&mut self, x: f32) -> bool {
        self.drag.is_some_and(|row| self.slide_to(row, x))
    }

    pub fn release(&mut self) {
        self.drag = None;
    }

    /// `steps` notches of the wheel over a slider; up raises it.
    pub fn scroll(&mut self, x: f32, y: f32, steps: f32) -> bool {
        let Some(Row::Slider(key, _)) = self.row_at(x, y).map(|row| self.rows()[row]) else { return false };
        self.set(key, self.value(key) - steps * key.spec().step)
    }

    fn move_focus(&mut self, back: bool) {
        let stops = self.rows().len() + 2;
        for _ in 0..stops {
            self.focus = (self.focus + if back { stops - 1 } else { 1 }) % stops;
            if !(1..=self.rows().len()).contains(&self.focus) || self.enabled(self.focus - 1) {
                break;
            }
        }
    }

    /// A key went down. Returns whether a setting changed; `None` asks to close.
    pub fn key(&mut self, code: u32, shift: bool) -> Option<bool> {
        self.keyboard = true;
        // The control with the focus, when it is one.
        let row = self.focus.checked_sub(1).filter(|&r| r < self.rows().len());
        match code {
            key::ESC => return None,
            key::TAB => self.move_focus(shift),
            key::UP | key::DOWN if self.focus == 0 => {
                let n = CATEGORIES.len();
                self.category = (self.category + if code == key::UP { n - 1 } else { 1 }) % n;
            }
            key::UP | key::DOWN => self.move_focus(code == key::UP),
            key::LEFT | key::RIGHT => {
                let sign = if code == key::LEFT { -1.0 } else { 1.0 };
                return Some(match row.map(|r| (r, self.rows()[r])) {
                    Some((r, Row::Slider(key, _))) if self.enabled(r) => self.set(key, self.value(key) + sign * key.spec().step),
                    Some((_, Row::Swatches(key, _))) => {
                        // From a colour tuned by hand, either end of the system's divider.
                        let i = match self.chosen(key) {
                            Some(i) if code == key::LEFT => i.saturating_sub(1),
                            Some(i) => (i + 1).min(swatches(key) - 1),
                            None => usize::from(code == key::RIGHT),
                        };
                        self.choose(key, i)
                    }
                    Some((_, Row::Choice(auto, covered, _))) => {
                        let i = self.hiding(auto, covered);
                        self.set_hiding(auto, covered, if code == key::LEFT { i.saturating_sub(1) } else { (i + 1).min(CHOICES.len() - 1) })
                    }
                    Some((_, Row::Switch(key, _))) => self.set(key, if code == key::LEFT { 0.0 } else { 1.0 }),
                    Some((_, Row::Segments(key, _))) => self.set(key, self.config.get(key) + sign),
                    Some((_, Row::Card(_))) => self.turn_card(sign as isize),
                    _ => false,
                });
            }
            key::SPACE | key::ENTER | key::KP_ENTER => {
                return Some(match row {
                    Some(r) => self.flip(r),
                    None if self.focus > 0 => self.reset(),
                    None => false,
                });
            }
            _ => {}
        }
        Some(false)
    }

    /// The window's glass, painted once per scale.
    pub fn background(&self, theme: &Theme, scale: u32) -> Option<Pixmap> {
        let (w, h) = (WIDTH, self.height());
        let radius = if self.header { 14.0 } else { 0.0 };
        let panel = draw::Panel { size: (w, h), rect: [0.0, 0.0, w as f32, h as f32], radius, reach: 0.0, drop: 0.0, zoom: 1.0 };
        // The system's own tint: the window is not one of the pills.
        let mut look = theme.look(&Config::default(), true);
        (look.opacity, look.border) = (0.9, if self.header { 1.0 } else { 0.0 });
        panel.paint(&look, scale)
    }

    /// Draw the controls over the background.
    pub fn paint(&self, target: &mut PixmapMut, font: Option<&Font>, theme: &Theme, scale: u32) {
        let s = scale as f32;
        let accent = theme.accent_for(&self.config);
        let white = |a: f32| [1.0, 1.0, 1.0, a];
        let tint = |a: f32| [accent[0], accent[1], accent[2], a];
        let rect = |x: f32, y: f32, w: f32, h: f32| [x * s, y * s, w * s, h * s];
        let text = |target: &mut PixmapMut, text: &str, x: f32, middle: f32, size: f32, color| {
            if let Some(font) = font {
                font.draw(target, text, x * s, middle * s, size * s, color);
            }
        };
        // Narrowed rather than let it run into the next thing.
        let fit = |label: &str, size: f32, room: f32| size * font.map_or(1.0, |f| (room / f.width(label, size)).min(1.0));
        let width = |label: &str, size: f32| font.map_or(0.0, |f| f.width(label, size));
        let ring = |target: &mut PixmapMut, at: [f32; 4], radius: f32| draw::ring(target, at, radius * s, 2.0 * s, tint(1.0));
        if self.header {
            let middle = HEADER as f32 / 2.0;
            text(target, TITLE, 16.0, middle, 13.0, white(0.9));
            cross(target, (WIDTH - HEADER / 2) as f32 * s, middle * s, 5.0 * s);
        }

        // The sidebar, a shade darker than the rest.
        draw::fill(target, rect(0.0, self.top() as f32, SIDEBAR as f32, HEIGHT as f32), 0.0, [0.0, 0.0, 0.0, 0.22]);
        draw::fill(target, rect(SIDEBAR as f32, self.top() as f32, 1.0, HEIGHT as f32), 0.0, white(0.07));
        let item = |top: i32| rect(10.0, top as f32, (SIDEBAR - 20) as f32, ITEM as f32);
        for (i, (name, _)) in CATEGORIES.iter().enumerate() {
            let chosen = i == self.category;
            let at = item(self.item_top(i));
            if chosen {
                // Raised: a lit face with a brighter line around it.
                draw::fill(target, at, 10.0 * s, white(0.11));
                draw::ring(target, at, 10.0 * s, s, white(0.14));
            }
            if chosen && self.keyboard && self.focus == 0 {
                ring(target, at, 10.0);
            }
            let middle = (self.item_top(i) + ITEM / 2) as f32;
            icon(target, i, 28.0 * s, middle * s, s, if chosen { tint(1.0) } else { white(0.65) });
            text(target, name, 44.0, middle, fit(name, 13.0, SIDEBAR as f32 - 58.0), white(if chosen { 0.95 } else { 0.72 }));
        }
        let at = item(self.reset_top());
        draw::fill(target, at, 10.0 * s, white(0.065));
        if self.keyboard && self.focus == self.rows().len() + 1 {
            ring(target, at, 10.0);
        }
        let reset = "Reset to defaults";
        let size = fit(reset, 12.0, SIDEBAR as f32 - 28.0);
        text(target, reset, (SIDEBAR as f32 - width(reset, size)) / 2.0, (self.reset_top() + ITEM / 2) as f32, size, tint(1.0));

        text(target, CATEGORIES[self.category].0, LEFT as f32 + 2.0, (self.top() + 26) as f32, 16.0, white(0.95));
        let segments = |target: &mut PixmapMut, options: &[&str], current: usize, middle: f32, fade: f32| {
            let part = (VALUE_RIGHT - CHOICE) / options.len() as f32;
            draw::fill(target, rect(CHOICE, middle - 14.0, VALUE_RIGHT - CHOICE, 28.0), 9.0 * s, white(0.09 * fade));
            for (k, option) in options.iter().enumerate() {
                let left = CHOICE + part * k as f32;
                let chosen = current == k;
                if chosen {
                    draw::fill(target, rect(left + 2.0, middle - 12.0, part - 4.0, 24.0), 7.0 * s, tint(fade));
                }
                let size = fit(option, 12.0, part - 8.0);
                let color = if chosen { [0.05, 0.06, 0.08, fade] } else { white(0.75 * fade) };
                text(target, option, left + (part - width(option, size)) / 2.0, middle, size, color);
            }
        };
        for (i, row) in self.rows().iter().enumerate() {
            let y = self.card_top(i) as f32;
            let middle = y + CARD as f32 / 2.0;
            let fade = if self.enabled(i) { 1.0 } else { 0.35 };
            let card = rect(LEFT as f32, y, (WIDTH - MARGIN - LEFT) as f32, CARD as f32);
            draw::fill(target, card, 14.0 * s, white(0.065));
            if self.keyboard && self.focus == i + 1 {
                ring(target, card, 14.0);
            }
            let x = (LEFT + 14) as f32;
            let label = |target: &mut PixmapMut, name: &str, alpha: f32| text(target, name, x, middle, fit(name, 13.0, TRACK.0 - 12.0 - x), white(alpha));
            let right = |target: &mut PixmapMut, value: &str, end: f32, alpha: f32| text(target, value, end - width(value, 12.0), middle, 12.0, white(alpha));
            match *row {
                Row::Slider(key, name) => {
                    label(target, name, 0.92 * fade);
                    let spec = key.spec();
                    let value = self.value(key);
                    let t = (value - spec.min) / (spec.max - spec.min);
                    let length = TRACK.1 - TRACK.0;
                    if TINT.contains(&key) {
                        // The track shows what the slider goes through.
                        let [hue, saturation] = [Key::BackgroundHue, Key::BackgroundSaturation].map(|k| self.value(k));
                        gradient(target, rect(TRACK.0, middle - 3.0, length, 6.0), |t| match key {
                            Key::BackgroundHue => draw::hsl(t * 360.0, 0.7, 0.55),
                            Key::BackgroundSaturation => draw::hsl(hue, t, 0.45),
                            _ => draw::hsl(hue, saturation / 100.0, t * 0.4),
                        });
                        draw::ring(target, rect(TRACK.0, middle - 3.0, length, 6.0), 3.0 * s, s, white(0.14));
                    } else {
                        draw::fill(target, rect(TRACK.0, middle - 2.0, length, 4.0), 2.0 * s, white(0.16 * fade));
                        draw::fill(target, rect(TRACK.0, middle - 2.0, length * t, 4.0), 2.0 * s, tint(fade));
                    }
                    draw::fill(target, rect(TRACK.0 + length * t - 7.0, middle - 7.0, 14.0, 14.0), 7.0 * s, white(0.95 * fade));
                    right(target, &value_text(key, value), VALUE_RIGHT, 0.7 * fade);
                }
                Row::Swatches(key, name) => {
                    text(target, name, x, middle, fit(name, 13.0, swatch(key, 0) - 20.0 - x), white(0.92));
                    let circle = |i: usize, r: f32| rect(swatch(key, i) - r, middle - r, r * 2.0, r * 2.0);
                    for i in 0..swatches(key) {
                        let [r, g, b] = match (key, i.checked_sub(1)) {
                            (Key::Accent, _) => theme::preset(i).unwrap_or(theme.system_accent),
                            (_, Some(preset)) => {
                                let [hue, saturation, brightness] = BACKGROUNDS[preset];
                                draw::hsl(hue, saturation / 100.0, brightness / 100.0)
                            }
                            // The mean of the two it is painted with.
                            (_, None) => {
                                let [top, bottom] = theme::tints(self.system_hue, &Config::default());
                                std::array::from_fn(|k| (top[k] + bottom[k]) / 2.0)
                            }
                        };
                        draw::fill(target, circle(i, 9.0), 9.0 * s, [r, g, b, 1.0]);
                        // The dark ones would be lost in the card without an edge.
                        draw::ring(target, circle(i, 9.0), 9.0 * s, s, white(0.28));
                        if self.chosen(key) == Some(i) {
                            draw::ring(target, circle(i, 12.0), 12.0 * s, 1.5 * s, white(0.95));
                        }
                    }
                    draw::fill(target, rect(swatch(key, 0) + 15.5, middle - 9.0, 1.0, 18.0), 0.0, white(0.16));
                }
                Row::Switch(key, name) => {
                    label(target, name, 0.92);
                    let on = self.config.on(key);
                    let left = VALUE_RIGHT - 38.0;
                    draw::fill(target, rect(left, middle - 10.0, 38.0, 20.0), 10.0 * s, if on { tint(1.0) } else { white(0.18) });
                    let knob = if on { left + 21.0 } else { left + 3.0 };
                    draw::fill(target, rect(knob, middle - 7.0, 14.0, 14.0), 7.0 * s, if on { [0.05, 0.06, 0.08, 1.0] } else { white(0.85) });
                    right(target, if on { "On" } else { "Off" }, left - 10.0, 0.7);
                }
                Row::Button(name, button) => {
                    label(target, name, 0.92);
                    let at = rect(TRACK.0, middle - 14.0, VALUE_RIGHT - TRACK.0, 28.0);
                    draw::fill(target, at, 9.0 * s, tint(1.0));
                    let size = fit(button, 12.0, VALUE_RIGHT - TRACK.0 - 10.0);
                    text(target, button, (TRACK.0 + VALUE_RIGHT - width(button, size)) / 2.0, middle, size, [0.05, 0.06, 0.08, 1.0]);
                }
                Row::Choice(auto, covered, name) => {
                    text(target, name, x, middle, fit(name, 13.0, CHOICE - 8.0 - x), white(0.92 * fade));
                    segments(target, &CHOICES, self.hiding(auto, covered), middle, fade);
                }
                Row::Segments(key, name) => {
                    label(target, name, 0.92 * fade);
                    segments(target, &STYLES, self.config.get(key).round() as usize, middle, fade);
                }
                Row::Card(name) => {
                    text(target, name, x, middle, fit(name, 13.0, CHOICE - 8.0 - x), white(0.92 * fade));
                    let room = VALUE_RIGHT - CHOICE;
                    draw::fill(target, rect(CHOICE, middle - 14.0, room, 28.0), 9.0 * s, white(0.09 * fade));
                    let card = self.card_text();
                    let size = fit(card, 12.0, room - 16.0);
                    text(target, card, CHOICE + (room - width(card, size)) / 2.0, middle, size, white(0.92 * fade));
                }
            }
        }
    }
}

/// A rounded track, `at` in physical pixels, coloured by how far along it is.
fn gradient(target: &mut PixmapMut, [x, y, w, h]: [f32; 4], color: impl Fn(f32) -> [f32; 3]) {
    let solid = |t: f32| {
        let [r, g, b] = color(t);
        [r, g, b, 1.0]
    };
    draw::fill(target, [x, y, h, h], h / 2.0, solid(0.0));
    draw::fill(target, [x + w - h, y, h, h], h / 2.0, solid(1.0));
    // One column each, on whole pixels, so no seams show.
    let columns = (w - h) as usize;
    for i in 0..columns {
        draw::fill(target, [x + h / 2.0 + i as f32, y, 1.0, h], 0.0, solid(i as f32 / columns as f32));
    }
}

/// The sidebar's icons, about 14 logical pixels across, centred on `(x, y)`.
fn icon(target: &mut PixmapMut, category: usize, x: f32, y: f32, s: f32, [r, g, b, a]: [f32; 4]) {
    let mut path = PathBuilder::new();
    let line = |path: &mut PathBuilder, ax: f32, ay: f32, bx: f32, by: f32| {
        path.move_to(x + ax * s, y + ay * s);
        path.line_to(x + bx * s, y + by * s);
    };
    match category {
        // A frame split in three.
        0 => {
            for [ax, ay, bx, by] in [[-7.0, -6.0, 7.0, -6.0], [7.0, -6.0, 7.0, 6.0], [7.0, 6.0, -7.0, 6.0], [-7.0, 6.0, -7.0, -6.0], [-1.0, -6.0, -1.0, 6.0], [-1.0, 0.0, 7.0, 0.0]] {
                line(&mut path, ax, ay, bx, by);
            }
        }
        // A circle with one half shaded.
        1 => {
            path.push_circle(x, y, 6.5 * s);
            for dx in [0.0, 2.2, 4.4] {
                let half = (6.5_f32 * 6.5 - dx * dx).sqrt();
                line(&mut path, dx, -half, dx, half);
            }
        }
        // A drop of paint.
        2 => {
            let at = |dx: f32, dy: f32| (x + dx * s, y + dy * s);
            let (px, py) = at(0.0, -7.0);
            path.move_to(px, py);
            for [a, b, c] in [[(2.5, -4.0), (5.5, -1.0), (5.5, 1.8)], [(5.5, 4.8), (3.0, 7.0), (0.0, 7.0)], [(-3.0, 7.0), (-5.5, 4.8), (-5.5, 1.8)], [(-5.5, -1.0), (-2.5, -4.0), (0.0, -7.0)]] {
                let ((ax, ay), (bx, by), (cx, cy)) = (at(a.0, a.1), at(b.0, b.1), at(c.0, c.1));
                path.cubic_to(ax, ay, bx, by, cx, cy);
            }
            path.close();
        }
        // Something moving: a dot with trails.
        3 => {
            path.push_circle(x + 3.0 * s, y, 4.0 * s);
            for [ax, ay, bx] in [[-7.0, -4.0, -2.0], [-7.0, 0.0, -3.0], [-7.0, 4.0, -2.0]] {
                line(&mut path, ax, ay, bx, ay);
            }
        }
        // A chip with its pins.
        HARDWARE => {
            for [ax, ay, bx, by] in [[-4.5, -4.5, 4.5, -4.5], [4.5, -4.5, 4.5, 4.5], [4.5, 4.5, -4.5, 4.5], [-4.5, 4.5, -4.5, -4.5]] {
                line(&mut path, ax, ay, bx, by);
            }
            for at in [-2.0, 2.0] {
                for [ax, ay, bx, by] in [[at, -4.5, at, -7.0], [at, 4.5, at, 7.0], [-4.5, at, -7.0, at], [4.5, at, 7.0, at]] {
                    line(&mut path, ax, ay, bx, by);
                }
            }
        }
        // A capsule with a dot in it.
        6 => {
            line(&mut path, -3.0, -4.5, 3.0, -4.5);
            line(&mut path, -3.0, 4.5, 3.0, 4.5);
            for side in [-1.0_f32, 1.0] {
                path.move_to(x + side * 3.0 * s, y - 4.5 * s);
                path.quad_to(x + side * 7.5 * s, y - 4.5 * s, x + side * 7.5 * s, y);
                path.quad_to(x + side * 7.5 * s, y + 4.5 * s, x + side * 3.0 * s, y + 4.5 * s);
            }
            path.push_circle(x - 2.5 * s, y, 1.6 * s);
        }
        // Two switches.
        _ => {
            for [ay, knob] in [[-4.0, 2.5], [4.0, -2.5]] {
                line(&mut path, -7.0, ay, 7.0, ay);
                path.push_circle(x + knob * s, y + ay * s, 2.4 * s);
            }
        }
    }
    if let Some(path) = path.finish() {
        let mut paint = Paint::default();
        paint.set_color_rgba8((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8, (a * 255.0) as u8);
        paint.anti_alias = true;
        let stroke = Stroke { width: 1.5 * s, line_cap: LineCap::Round, ..Default::default() };
        target.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

fn cross(target: &mut PixmapMut, x: f32, y: f32, r: f32) {
    let mut path = PathBuilder::new();
    path.move_to(x - r, y - r);
    path.line_to(x + r, y + r);
    path.move_to(x + r, y - r);
    path.line_to(x - r, y + r);
    if let Some(path) = path.finish() {
        let mut paint = Paint::default();
        paint.set_color_rgba8(255, 255, 255, 220);
        let stroke = Stroke { width: r / 3.0, line_cap: LineCap::Round, ..Default::default() };
        target.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

pub fn run(category: Option<&str>) -> Result<(), Box<dyn Error>> {
    // Held until the process ends: one settings window per session.
    let Some(_lock) = lock()? else { return Ok(()) };
    let conn = Connection::connect_to_env().map_err(|e| format!("cannot connect to Wayland: {e}"))?;
    let (globals, mut queue) = registry_queue_init::<Settings>(&conn)?;
    let qh = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh)?;
    let shm = Shm::bind(&globals, &qh)?;
    let xdg = XdgShell::bind(&globals, &qh)?;
    let effects = BackgroundEffectState::new(&globals, &qh);
    let theme = theme::load();
    let path = config::path().ok_or("HOME is not set")?;
    let (config, clean) = config::load(&path);
    let mut form = Form::new(config);
    form.system_hue = theme.hue;
    form.show(category.unwrap_or_default());

    let surface = compositor.create_surface(&qh);
    let effect = effects.get_background_effect(&surface, &qh).ok();
    let window = xdg.create_window(surface, WindowDecorations::RequestServer, &qh);
    window.set_title(TITLE);
    window.set_app_id(APP_ID);
    let size = (WIDTH as u32, form.height() as u32);
    window.set_min_size(Some(size));
    window.set_max_size(Some(size));
    window.commit();
    let token = std::env::var("XDG_ACTIVATION_TOKEN").ok();
    let activation = ActivationState::bind(&globals, &qh).ok();

    let mut settings = Settings {
        qh: qh.clone(),
        registry: RegistryState::new(&globals),
        seats: SeatState::new(&globals, &qh),
        outputs: OutputState::new(&globals, &qh),
        pool: SlotPool::new((size.0 * size.1 * 4) as usize, &shm)?,
        compositor,
        shm,
        effects,
        effect,
        window,
        activation,
        token,
        font: Font::load(&theme.font),
        theme,
        form,
        path,
        clean,
        save_at: None,
        background: None,
        pointer: None,
        keyboard: None,
        shift: false,
        scale: 1,
        configured: false,
        frame_pending: false,
        dirty: false,
        exit: false,
    };
    while !settings.exit {
        let timeout = settings.save_at.map(|at| at.saturating_duration_since(Instant::now()));
        sys::dispatch(&mut queue, &mut settings, &[], timeout)?;
        if settings.save_at.is_some_and(|at| Instant::now() >= at) {
            settings.save();
        }
        if std::mem::take(&mut settings.form.reorganize) {
            settings.reorganize();
        }
        // Asked only here, as asking starts the service that measures them.
        if settings.form.category == HARDWARE && settings.form.cards.is_none() {
            settings.form.cards = Some(sensors::card_names());
            settings.dirty = true;
        }
        settings.draw_if_dirty();
    }
    settings.save();
    Ok(())
}

/// `None` when another settings window holds the lock.
fn lock() -> Result<Option<std::fs::File>, Box<dyn Error>> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").ok_or("XDG_RUNTIME_DIR is not set")?;
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_default().replace('/', "_");
    let path = std::path::Path::new(&dir).join(format!("smooth-linux-settings-{display}.lock"));
    let file = std::fs::File::options().create(true).truncate(false).write(true).open(path)?;
    match rustix::fs::flock(&file, rustix::fs::FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(Some(file)),
        Err(rustix::io::Errno::WOULDBLOCK) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

struct Settings {
    qh: QueueHandle<Settings>,
    registry: RegistryState,
    seats: SeatState,
    outputs: OutputState,
    compositor: CompositorState,
    shm: Shm,
    effects: BackgroundEffectState,
    effect: Option<ExtBackgroundEffectSurfaceV1>,
    pool: SlotPool,
    window: Window,
    activation: Option<ActivationState>,
    /// Handed to us by the pill, to get the focus.
    token: Option<String>,
    font: Option<Font>,
    theme: Theme,
    form: Form,
    path: PathBuf,
    /// The file on disk was read completely, so it can be replaced without keeping a copy.
    clean: bool,
    save_at: Option<Instant>,
    background: Option<(u32, Pixmap)>,
    pointer: Option<wl_pointer::WlPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    shift: bool,
    scale: u32,
    configured: bool,
    frame_pending: bool,
    dirty: bool,
    exit: bool,
}

impl Settings {
    /// A setting changed: write it soon, so the pill follows while dragging.
    fn changed(&mut self) {
        self.save_at.get_or_insert(Instant::now() + Duration::from_millis(60));
    }

    /// Ask the pill for its overlay and leave: we hold our own copy of the settings, which would
    /// overwrite the placement chosen there.
    fn reorganize(&mut self) {
        self.save();
        let asked = self.path.with_file_name("reorganize");
        // In one step, so no shell reads it before the screen's name is in.
        let written = self.path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| {
            let temporary = asked.with_extension("tmp");
            std::fs::write(&temporary, std::env::var(crate::screens::SCREEN).unwrap_or_default())?;
            std::fs::rename(temporary, asked)
        });
        match written {
            Ok(()) => self.exit = true,
            Err(e) => eprintln!("smooth-linux: cannot open the overlay: {e}"),
        }
    }

    fn save(&mut self) {
        if self.save_at.take().is_none() {
            return;
        }
        match config::save(&self.path, &self.form.config, self.clean) {
            Ok(()) => self.clean = true,
            Err(e) => eprintln!("smooth-linux: cannot save {}: {e}", self.path.display()),
        }
    }

    /// Draw at most once per frame.
    fn draw_if_dirty(&mut self) {
        if !self.dirty || self.frame_pending || !self.configured {
            return;
        }
        self.dirty = false;
        if let Err(e) = self.try_draw() {
            eprintln!("smooth-linux: cannot draw: {e}");
            self.exit = true;
        }
    }

    fn try_draw(&mut self) -> Result<(), Box<dyn Error>> {
        if self.background.as_ref().is_none_or(|(scale, _)| *scale != self.scale) {
            let background = self.form.background(&self.theme, self.scale).ok_or("empty window")?;
            self.background = Some((self.scale, background));
        }
        let Some((_, background)) = &self.background else { return Ok(()) };
        let mut pixels = background.clone();
        self.form.paint(&mut pixels.as_mut(), self.font.as_ref(), &self.theme, self.scale);
        let (w, h) = (pixels.width() as i32, pixels.height() as i32);
        let (buffer, canvas) = self.pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888)?;
        for (out, &[r, g, b, a]) in canvas.as_chunks_mut::<4>().0.iter_mut().zip(pixels.data().as_chunks::<4>().0) {
            *out = [b, g, r, a];
        }
        let surface = self.window.wl_surface();
        if let Some(effect) = &self.effect {
            let region = Region::new(&self.compositor)?;
            let radius = if self.form.header { 14 } else { 0 };
            for [x, y, w, h] in draw::rounded_rows([0, 0, WIDTH, self.form.height()], radius) {
                region.add(x, y, w, h);
            }
            let blurs = self.effects.capabilities().is_some_and(|c| c.contains(Effect::Blur));
            effect.set_blur_region(blurs.then(|| region.wl_region()));
        }
        surface.set_buffer_scale(self.scale as i32);
        surface.damage_buffer(0, 0, w, h);
        surface.frame(&self.qh, FrameCallbackData(surface.clone()));
        self.frame_pending = true;
        buffer.attach_to(surface)?;
        self.window.commit();
        Ok(())
    }
}

impl WindowHandler for Settings {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.exit = true;
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &Window, configure: WindowConfigure, _: u32) {
        let header = configure.decoration_mode == DecorationMode::Client;
        if header != self.form.header {
            self.form.header = header;
            self.background = None;
            let size = (WIDTH as u32, self.form.height() as u32);
            window.set_min_size(Some(size));
            window.set_max_size(Some(size));
        }
        self.configured = true;
        self.dirty = true;
        if let (Some(activation), Some(token)) = (&self.activation, self.token.take()) {
            activation.activate::<Self>(window.wl_surface(), token);
        }
    }
}

impl PointerHandler for Settings {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for event in events {
            let (x, y) = (event.position.0 as f32, event.position.1 as f32);
            let changed = match event.kind {
                PointerEventKind::Press { button: BTN_LEFT, serial, .. } => {
                    self.dirty = true;
                    if self.form.on_close(x, y) {
                        self.exit = true;
                        false
                    } else if self.form.header && y < 40.0 {
                        if let Some(seat) = self.seats.seats().next() {
                            self.window.move_(&seat, serial);
                        }
                        false
                    } else {
                        self.form.press(x, y)
                    }
                }
                PointerEventKind::Release { button: BTN_LEFT, .. } => {
                    self.form.release();
                    false
                }
                PointerEventKind::Motion { .. } => self.form.drag(x),
                PointerEventKind::Axis { vertical, .. } => {
                    // A wheel notch arrives as 120ths; touchpads as distance.
                    let steps = if vertical.value120 != 0 { vertical.value120 as f32 / 120.0 } else { (vertical.absolute / 10.0) as f32 };
                    let steps = if steps == 0.0 { 0.0 } else { steps.signum() };
                    self.form.scroll(x, y, steps)
                }
                _ => false,
            };
            if changed {
                self.dirty = true;
                self.changed();
            }
        }
    }
}

/// Keys come raw: the ones used here are where they are on every layout.
struct Keys;

impl Dispatch2<wl_keyboard::WlKeyboard, Settings> for Keys {
    fn event(&self, settings: &mut Settings, _: &wl_keyboard::WlKeyboard, event: wl_keyboard::Event, _: &Connection, _: &QueueHandle<Settings>) {
        match event {
            wl_keyboard::Event::Modifiers { mods_depressed, .. } => settings.shift = mods_depressed & 1 != 0,
            wl_keyboard::Event::Key { key, state: WEnum::Value(wl_keyboard::KeyState::Pressed), .. } => {
                match settings.form.key(key, settings.shift) {
                    Some(true) => settings.changed(),
                    Some(false) => {}
                    None => settings.exit = true,
                }
                settings.dirty = true;
            }
            _ => {}
        }
    }
}

impl SeatHandler for Settings {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seats.get_pointer(qh, &seat).ok();
        }
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = Some(seat.get_keyboard(qh, Keys));
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Pointer
            && let Some(pointer) = self.pointer.take()
        {
            pointer.release();
        }
        if capability == Capability::Keyboard
            && let Some(keyboard) = self.keyboard.take()
        {
            keyboard.release();
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl CompositorHandler for Settings {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, factor: i32) {
        if surface == self.window.wl_surface() {
            self.scale = factor.max(1) as u32;
            self.dirty = true;
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.frame_pending = false;
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for Settings {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl BackgroundEffectHandler for Settings {
    fn background_effect_state(&mut self) -> &mut BackgroundEffectState {
        &mut self.effects
    }
    fn update_capabilities(&mut self) {
        self.dirty = true;
    }
}

impl ActivationHandler for Settings {
    type RequestUdata = ();
    fn new_token(&mut self, _: String, _: &RequestData<()>) {}
}

impl ShmHandler for Settings {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Settings {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}

delegate_registry!(Settings);
smithay_client_toolkit::delegate_dispatch2!(Settings);

#[cfg(test)]
mod tests {
    use super::*;

    fn open(category: usize) -> Form {
        let mut form = Form::new(Config::default());
        assert!(!form.press(20.0, (form.item_top(category) + 5) as f32));
        assert_eq!(form.category, category);
        form
    }

    fn y(row: usize) -> f32 {
        (CARDS + STEP * row as i32 + CARD / 2) as f32
    }

    #[test]
    fn mouse_drags_scrolls_and_toggles_per_category() {
        let mut form = open(0);
        assert!(form.press(TRACK.1, y(0)));
        assert_eq!(form.config.get(Key::BarSize), 150.0);
        assert!(form.drag(0.0));
        assert_eq!(form.config.get(Key::BarSize), 70.0);
        form.release();
        assert!(!form.drag(TRACK.1), "not dragging any more");
        assert!(form.scroll(TRACK.0, y(2), -1.0));
        assert_eq!(form.config.get(Key::Radius), 13.0);
        assert!(!form.scroll(20.0, y(2), -1.0), "not over the sidebar");

        form.press(20.0, (form.item_top(4) + 5) as f32);
        assert!(!form.press(TRACK.0, y(4)), "delay is off while always visible");
        assert!(!form.press(VALUE_RIGHT - 5.0, y(1)), "the clock hides with the bar while they are together");
        assert!(form.press(VALUE_RIGHT - 5.0, y(0)));
        assert!(form.config.on(Key::AutoHide));
        assert!(form.press(TRACK.0, y(4)));
        assert_eq!(form.config.get(Key::HideDelay), 0.0);
        assert!(form.press(TRACK.0, y(5)) && form.config.on(Key::DynamicDesktops));

        let mut animation = open(3);
        assert!(animation.press(TRACK.0, y(0)));
        assert!(!animation.config.on(Key::Magnify) && !animation.enabled(1));

        let reset = (form.reset_top() + 5) as f32;
        assert!(form.press(20.0, reset), "reset covers every category");
        assert_eq!(form.config, Config::default());
    }

    #[test]
    fn each_pill_hides_never_when_covered_or_always() {
        let mut form = open(4);
        let third = |i: usize| CHOICE + (VALUE_RIGHT - CHOICE) / 3.0 * (i as f32 + 0.5);
        let keys = |form: &Form| (form.config.on(Key::AutoHide), form.config.on(Key::HideCovered));
        assert!(form.press(third(1), y(0)));
        assert_eq!(keys(&form), (false, true));
        assert!(form.enabled(4), "the delay counts");
        assert!(form.press(third(2), y(0)));
        assert_eq!(keys(&form), (true, false));
        assert!(!form.press(third(2), y(0)));
        assert!(form.press(third(0), y(0)));
        assert_eq!(keys(&form), (false, false));
        assert!(!form.enabled(4));
        form.focus = 1;
        assert_eq!(form.key(key::RIGHT, false), Some(true));
        assert_eq!(form.key(key::RIGHT, false), Some(true));
        assert_eq!(form.key(key::RIGHT, false), Some(false));
        assert_eq!(keys(&form), (true, false));
        assert_eq!(form.key(key::LEFT, false), Some(true));
        assert_eq!(keys(&form), (false, true));
        assert_eq!(form.key(key::SPACE, false), Some(true));
        assert_eq!(keys(&form), (true, false));
        assert_eq!(form.key(key::SPACE, false), Some(true));
        assert_eq!(keys(&form), (false, false), "and round");
    }

    #[test]
    fn swatches_choose_the_background_and_the_accent() {
        let mut form = open(2);
        let (ground, accent) = (Key::BackgroundCustom, Key::Accent);
        assert!(!form.press(swatch(ground, 0), y(0)), "already following the system");
        assert!(form.press(swatch(ground, 3), y(0)), "navy");
        assert!(form.config.on(ground));
        assert_eq!(TINT.map(|k| form.config.get(k)), BACKGROUNDS[2]);
        assert_eq!(form.chosen(ground), Some(3));
        assert!(!form.press(swatch(ground, 3), y(0)) && !form.press(LEFT as f32 + 20.0, y(0)));
        assert!(form.press(swatch(ground, 0), y(0)) && !form.config.on(ground));
        assert!(form.press(swatch(accent, 8), y(4)));
        assert_eq!(form.config.get(accent), 8.0);
        assert!(swatch(ground, 0) - 12.0 > (LEFT + 80) as f32 && swatch(accent, 0) - 12.0 > (LEFT + 60) as f32, "clear of the labels");

        // The focus is on the accent, where the pointer last was.
        assert_eq!(form.key(key::RIGHT, false), Some(false), "the last one");
        assert_eq!(form.key(key::LEFT, false), Some(true));
        assert_eq!(form.config.get(accent), 7.0);
        assert_eq!(form.key(key::SPACE, false), Some(false));
        form.focus = 1;
        assert_eq!(form.key(key::LEFT, false), Some(false));
        assert_eq!(form.key(key::RIGHT, false), Some(true));
        assert_eq!(form.chosen(ground), Some(1));
        assert_eq!(form.key(key::LEFT, false), Some(true));
        assert_eq!(form.chosen(ground), Some(0));
    }

    #[test]
    fn tuning_the_background_starts_from_the_systems_colour() {
        let mut form = open(2);
        form.system_hue = 210.4;
        assert_eq!(TINT.map(|k| form.value(k)), [210.0, 18.0, 7.0]);
        assert!(!form.press(TRACK.0 + (TRACK.1 - TRACK.0) * 210.0 / 360.0, y(1)), "where it is already");
        form.release();
        assert!(!form.config.on(Key::BackgroundCustom));
        assert!(form.scroll(TRACK.0, y(2), -1.0));
        assert!(form.config.on(Key::BackgroundCustom));
        assert_eq!(TINT.map(|k| form.config.get(k)), [210.0, 19.0, 7.0]);
        assert_eq!(form.chosen(Key::BackgroundCustom), None, "no preset is this one");
        form.focus = 1;
        assert_eq!(form.key(key::RIGHT, false), Some(true));
        assert_eq!(form.chosen(Key::BackgroundCustom), Some(1));
        assert!(form.press(20.0, (form.reset_top() + 5) as f32));
        assert_eq!(form.config, Config::default(), "the reset covers the colours");
    }

    #[test]
    fn the_graphics_card_goes_round_automatic_each_card_and_all() {
        let mut form = Form::new(Config::default());
        form.show("hardware");
        assert_eq!(form.category, HARDWARE);
        form.cards = Some(vec!["Big".into(), "Small".into()]);
        let mut seen = Vec::new();
        for _ in 0..4 {
            assert!(form.press(VALUE_RIGHT - 5.0, y(4)));
            seen.push((form.config.gpu.clone(), form.card_text().to_string()));
        }
        assert_eq!(seen, [("Big", "Big"), ("Small", "Small"), ("all", "All cards"), ("", "Automatic")].map(|(a, b)| (a.to_string(), b.to_string())));
        assert_eq!(form.key(key::LEFT, false), Some(true));
        assert_eq!(form.config.gpu, "all");
        form.config.gpu = "Unplugged".into();
        assert_eq!(form.card_text(), "Automatic");
        assert!(form.press(VALUE_RIGHT - 5.0, y(4)) && form.config.gpu == "Big");
        assert!(form.press(VALUE_RIGHT - 5.0, y(5)) && form.config.get(Key::Meters) == 2.0);
        assert!(form.press(20.0, (form.reset_top() + 5) as f32));
        assert_eq!(form.config, Config::default());
        form.show("nonsense");
        assert_eq!(form.category, 0);
    }

    #[test]
    fn every_category_fits_the_window() {
        let form = Form::new(Config::default());
        assert!(CATEGORIES.iter().all(|(_, rows)| form.card_top(rows.len() - 1) + CARD < HEIGHT));
        assert!(form.item_top(CATEGORIES.len() - 1) + ITEM < form.reset_top());
    }

    #[test]
    fn the_reorganize_button_asks_for_the_overlay() {
        let mut form = open(0);
        assert!(!form.press(TRACK.0 - 40.0, y(4)) && !form.reorganize, "only the button");
        assert!(!form.press(TRACK.0 + 40.0, y(4)) && std::mem::take(&mut form.reorganize));
        for code in [key::SPACE, key::ENTER] {
            assert_eq!(form.key(code, false), Some(false));
            assert!(std::mem::take(&mut form.reorganize));
        }
        assert_eq!(form.key(key::RIGHT, false), Some(false));
        assert!(!form.reorganize);
        assert!(y(4) < form.reset_top() as f32);
    }

    #[test]
    fn the_clock_hides_on_its_own_once_placed_apart() {
        let mut config = Config::default();
        config.set(Key::ClockTop, 1.0);
        let mut form = Form::new(config);
        form.press(20.0, (form.item_top(4) + 5) as f32);
        assert!(form.press(VALUE_RIGHT - 5.0, y(1)));
        assert!(form.config.on(Key::ClockAutoHide) && form.enabled(4), "so the delay counts");
    }

    #[test]
    fn the_system_pill_hides_on_its_own_unless_it_is_with_the_bar() {
        let mut form = Form::new(Config::default());
        form.press(20.0, (form.item_top(4) + 5) as f32);
        assert!(form.press(VALUE_RIGHT - 5.0, y(2)), "bottom right by default, apart from the bar");
        assert!(form.config.on(Key::SystemAutoHide) && form.enabled(4));
        form.config.set(Key::SystemAlign, 1.0);
        assert!(!form.enabled(2));
    }

    #[test]
    fn the_desktops_pill_hides_on_its_own_while_shown_apart_from_the_bar() {
        let mut form = open(4);
        assert!(form.press(VALUE_RIGHT - 5.0, y(3)), "bottom left by default");
        assert!(form.config.on(Key::DesktopsAutoHide) && form.enabled(4));
        form.config.set(Key::DesktopsAlign, 1.0);
        assert!(!form.enabled(3));
        form.config.set(Key::DesktopsAlign, 0.0);
        form.config.set(Key::DesktopsPill, 0.0);
        assert!(!form.enabled(3), "nothing to hide");
        let mut layout = open(0);
        assert!(layout.press(TRACK.0, y(5)) && !layout.config.on(Key::DesktopsPill));
    }

    #[test]
    fn keyboard_reaches_sidebar_and_controls() {
        let mut form = Form::new(Config::default());
        assert_eq!(form.key(key::UP, false), Some(false));
        assert_eq!((form.category, form.focus), (6, 0), "up and down move in the sidebar");
        form.key(key::UP, false);
        form.key(key::UP, false);
        form.key(key::TAB, false);
        assert_eq!(form.key(key::SPACE, false), Some(true));
        assert!(form.config.on(Key::HideCovered));
        form.key(key::LEFT, false);
        form.key(key::TAB, false);
        assert_eq!(form.focus, 3, "the disabled clock is skipped, the system pill is not");
        form.key(key::TAB, false);
        assert_eq!(form.focus, 4, "the desktops pill");
        form.key(key::TAB, false);
        assert_eq!(form.focus, 6, "nor is the delay while nothing but the bar hides: then dynamic desktops");
        form.key(key::TAB, false);
        assert_eq!(form.focus, 7, "notifications");
        form.key(key::TAB, false);
        assert_eq!(form.focus, 8, "and reset");
        form.key(key::TAB, false);
        assert_eq!(form.focus, 0, "and round to the sidebar");
        form.key(key::DOWN, false);
        form.key(key::DOWN, false);
        form.key(key::DOWN, false);
        form.key(key::TAB, false);
        assert_eq!(form.key(key::RIGHT, false), Some(true));
        assert_eq!(form.config.get(Key::BarSize), 105.0);
        form.key(key::TAB, true);
        assert_eq!(form.focus, 0);
        assert_eq!(form.key(key::ESC, false), None);
    }
}

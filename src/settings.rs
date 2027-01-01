//! The settings window, run as its own process (`smooth-linux --settings`).
use std::{error::Error, path::PathBuf, time::{Duration, Instant}};

use crate::config::{self, Config, Key};
use crate::services::shortcuts::{self, Action, Answer, Ask, Editor};
use smithay_client_toolkit::seat::keyboard::{Keysym, Modifiers};
use std::os::fd::BorrowedFd;
use crate::pills::place::{DESKTOPS, ISLAND, Place, SYSTEM, TEMPERATURES, USAGE};
use crate::services::sensors;
use crate::paint::theme::Theme;
use crate::paint::window::{self, Content, DARK, HEADER, Pen, Turn, key};
use crate::{paint::draw, paint::text::Font, paint::theme};
use crate::panels::{finder::ENGINES, preview::ellipsize};
use resvg::tiny_skia::{LineCap, Paint, PathBuilder, PixmapMut, Stroke, Transform};

pub const APP_ID: &str = "smooth-linux-settings";
const TITLE: &str = "Smooth Linux Settings";

pub const WIDTH: i32 = 600;
const HEIGHT: i32 = 450;
const MARGIN: i32 = 12;
const CARD: i32 = 44;
const STEP: i32 = 50;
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
/// The category of the shortcuts.
const SHORTCUTS: usize = 8;
/// The cards there is room for; a longer category scrolls by whole ones.
const VIEW: usize = ((HEIGHT - CARDS + STEP - CARD) / STEP) as usize;
/// What is held for the wheel over a preview, by the value of its key.
const MODIFIERS: [&str; 3] = ["Ctrl + scroll", "Alt + scroll", "Shift + scroll"];
/// The web searches, in the order of their key.
const ENGINE_NAMES: [&str; ENGINES.len()] = {
    let mut names = [""; ENGINES.len()];
    let mut i = 0;
    while i < ENGINES.len() {
        names[i] = ENGINES[i].0;
        i += 1;
    }
    names
};
/// Between the centres of two swatches.
const PITCH: f32 = 26.0;

/// Graphite, black, navy, purple, plum, forest, brown: hue, saturation, brightness.
const BACKGROUNDS: [[f32; 3]; 7] = [[220.0, 6.0, 12.0], [0.0, 0.0, 1.0], [222.0, 55.0, 14.0], [265.0, 45.0, 16.0], [315.0, 42.0, 14.0], [145.0, 45.0, 11.0], [25.0, 45.0, 12.0]];
const TINT: [Key; 3] = [Key::BackgroundHue, Key::BackgroundSaturation, Key::BackgroundBrightness];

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
    /// A global shortcut, by its place among the actions; a press records the next keys.
    Shortcut(usize),
    /// A button that takes the next of a key's options: the key, the label and their names.
    Cycle(Key, &'static str, &'static [&'static str]),
    /// A label and the button that puts the shortcuts back.
    Restore(&'static str, &'static str),
}

const CATEGORIES: [(&str, &[Row]); 9] = [
    ("Layout", &[Row::Slider(Key::BarSize, "Bar size"), Row::Slider(Key::IconSize, "Icon size"), Row::Slider(Key::Radius, "Corner radius"), Row::Slider(Key::Gap, "Distance from edge"), Row::Button("Pill positions", "Reorganize"), Row::Switch(Key::DesktopsPill, "Desktops pill")]),
    ("Appearance", &[Row::Slider(Key::Opacity, "Glass opacity"), Row::Slider(Key::Border, "Border brightness"), Row::Slider(Key::Shadow, "Shadow"), Row::Slider(Key::Gloss, "Gloss")]),
    ("Colors", &[Row::Swatches(Key::BackgroundCustom, "Background"), Row::Slider(Key::BackgroundHue, "Hue"), Row::Slider(Key::BackgroundSaturation, "Saturation"), Row::Slider(Key::BackgroundBrightness, "Brightness"), Row::Swatches(Key::Accent, "Accent")]),
    ("Animation", &[Row::Switch(Key::Magnify, "Magnification"), Row::Slider(Key::Strength, "Magnify strength")]),
    ("Behavior", &[Row::Switch(Key::DynamicDesktops, "Dynamic desktops"), Row::Switch(Key::Notifications, "Notifications"), Row::Cycle(Key::SearchEngine, "Web search", &ENGINE_NAMES)]),
    ("Hardware", &[Row::Switch(Key::CpuUsage, "Processor usage"), Row::Switch(Key::GpuUsage, "Graphics usage"), Row::Switch(Key::CpuTemperature, "Processor temperature"), Row::Switch(Key::GpuTemperature, "Graphics temperature"), Row::Card("Graphics card"), Row::Segments(Key::Meters, "Style")]),
    ("Island", &[Row::Switch(Key::Island, "Island pill"), Row::Switch(Key::IslandMedia, "Media"), Row::Switch(Key::IslandTimer, "Timer"), Row::Switch(Key::IslandJobs, "File jobs")]),
    ("Hiding", &[Row::Choice(Key::AutoHide, Key::HideCovered, "Hide taskbar"), Row::Choice(Key::ClockAutoHide, Key::ClockHideCovered, "Hide clock"), Row::Choice(Key::SystemAutoHide, Key::SystemHideCovered, "Hide system pill"), Row::Choice(Key::DesktopsAutoHide, Key::DesktopsHideCovered, "Hide desktops pill"), Row::Choice(Key::UsageAutoHide, Key::UsageHideCovered, "Hide usage"), Row::Choice(Key::TemperaturesAutoHide, Key::TemperaturesHideCovered, "Hide temperatures"), Row::Choice(Key::IslandAutoHide, Key::IslandHideCovered, "Hide island"), Row::Slider(Key::HideDelay, "Hide delay")]),
    ("Shortcuts", &[Row::Shortcut(0), Row::Shortcut(1), Row::Shortcut(2), Row::Shortcut(3), Row::Shortcut(4), Row::Shortcut(5), Row::Shortcut(6), Row::Shortcut(7), Row::Shortcut(8), Row::Shortcut(9), Row::Shortcut(10), Row::Shortcut(11), Row::Shortcut(12), Row::Cycle(Key::VolumeModifier, "Volume over a preview", &MODIFIERS), Row::Restore("Default shortcuts", "Restore")]),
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

/// The shortcuts page: what KGlobalAccel last said, and what is to be asked of it.
#[derive(Default)]
struct Bindings {
    /// As shown, by action; none until told.
    keys: Option<Vec<String>>,
    notes: Vec<(usize, String)>,
    /// KGlobalAccel did not answer.
    silent: bool,
    asked: bool,
    /// The action whose next keys are taken.
    recording: Option<usize>,
    /// Super went down and nothing else since.
    alone: bool,
    ask: Vec<Ask>,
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
    /// The first card in view.
    first: usize,
    /// The view moved, which changes no setting.
    moved: bool,
    bindings: Bindings,
}

impl Form {
    pub fn new(config: Config) -> Form {
        Form { config, category: 0, focus: 0, keyboard: false, drag: None, header: false, reorganize: false, system_hue: 250.0, cards: None, first: 0, moved: false, bindings: Bindings::default() }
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

    /// Top of card `i`, and of sidebar entry `i`, and of the reset button.
    fn card_top(&self, i: usize) -> i32 {
        self.top() + CARDS + STEP * (i as i32 - self.first as i32)
    }

    fn visible(&self, i: usize) -> bool {
        (self.first..self.first + VIEW).contains(&i)
    }

    /// Scroll just enough for card `i` to be in view.
    fn reveal(&mut self, i: usize) {
        self.first = self.first.min(i).max((i + 1).saturating_sub(VIEW));
    }

    /// Record the next keys for the action `i`.
    fn listen(&mut self, i: usize) {
        self.bindings.notes.retain(|n| n.0 != i);
        (self.bindings.recording, self.bindings.alone) = (Some(i), false);
    }

    /// Stop recording, and drop what was said about the keys tried.
    fn cancel(&mut self) {
        if let Some(i) = self.bindings.recording.take() {
            self.bindings.notes.retain(|n| n.0 != i);
        }
    }

    fn assign(&mut self, i: usize, code: i32) {
        self.bindings.recording = None;
        self.bindings.notes.retain(|n| n.0 != i);
        if let Some(key) = self.bindings.keys.as_mut().and_then(|k| k.get_mut(i)) {
            *key = "…".into();
        }
        self.bindings.ask.push(Ask::Set(i, code));
    }

    /// A key while recording. Super counts when let go with nothing else pressed meanwhile.
    pub fn record(&mut self, sym: Keysym, held: &Modifiers, pressed: bool) {
        let Some(i) = self.bindings.recording else { return };
        let is_super = matches!(sym, Keysym::Super_L | Keysym::Super_R);
        if !pressed {
            if is_super && self.bindings.alone {
                self.assign(i, Action::Start.key());
            }
            return;
        }
        let bare = !(held.ctrl || held.alt || held.shift);
        self.bindings.alone = is_super && bare;
        if sym == Keysym::Escape && bare && !held.logo {
            return self.cancel();
        }
        // None for a modifier on its own, which more is to follow.
        let Some(code) = shortcuts::code(sym, held) else { return };
        if shortcuts::refused(code) {
            self.bindings.notes.retain(|n| n.0 != i);
            self.bindings.notes.push((i, "Add Ctrl, Alt or Meta".into()));
        } else {
            self.assign(i, code);
        }
    }

    pub fn answered(&mut self, answer: Option<Answer>) {
        self.bindings.silent = answer.is_none();
        match answer {
            Some(answer) => {
                self.bindings.keys = Some(answer.keys.iter().map(shortcuts::shown).collect());
                self.bindings.notes = answer.notes.into_iter().map(|(i, who)| (i, format!("Used by {who}"))).collect();
            }
            None => self.bindings.keys = None,
        }
    }

    /// What is to be asked of KGlobalAccel now: the keys, when the page comes into view.
    pub fn asks(&mut self) -> Vec<Ask> {
        let shown = self.category == SHORTCUTS;
        if shown && !self.bindings.asked {
            self.bindings.ask.insert(0, Ask::Read);
        }
        self.bindings.asked = shown;
        std::mem::take(&mut self.bindings.ask)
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
        let inside = |&i: &usize| self.visible(i) && (self.card_top(i)..self.card_top(i) + CARD).contains(&y);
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
            Row::Shortcut(i) => {
                self.listen(i);
                false
            }
            Row::Cycle(key, _, options) => self.set(key, (self.config.get(key) + 1.0) % options.len() as f32),
            Row::Restore(..) => {
                self.bindings.notes.clear();
                self.bindings.ask.push(Ask::Reset);
                false
            }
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
        // A click calls a recording off.
        self.cancel();
        if x < SIDEBAR as f32 {
            let inside = |top: i32| (top..top + ITEM).contains(&(y as i32));
            if inside(self.reset_top()) {
                self.focus = self.rows().len() + 1;
                return self.reset();
            }
            if let Some(i) = (0..CATEGORIES.len()).find(|&i| inside(self.item_top(i))) {
                (self.category, self.focus, self.first) = (i, 0, 0);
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
            Row::Switch(..) | Row::Shortcut(_) => self.flip(row),
            Row::Cycle(..) if x >= TRACK.0 => self.flip(row),
            Row::Cycle(..) => false,
            Row::Restore(..) if x >= TRACK.0 => self.flip(row),
            Row::Restore(..) => false,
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
        let most = self.rows().len().saturating_sub(VIEW);
        if most > 0 && x >= SIDEBAR as f32 {
            let first = (self.first as isize + steps as isize).clamp(0, most as isize) as usize;
            self.moved |= first != self.first;
            self.first = first;
            return false;
        }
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
        if (1..=self.rows().len()).contains(&self.focus) {
            self.reveal(self.focus - 1);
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
                self.first = 0;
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
                    Some((_, Row::Cycle(key, _, options))) => {
                        let n = options.len() as f32;
                        self.set(key, (self.config.get(key) + sign + n) % n)
                    }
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

    /// Draw the controls over the background.
    pub fn paint(&self, target: &mut PixmapMut, font: Option<&Font>, theme: &Theme, scale: u32) {
        let s = scale as f32;
        let accent = theme.accent_for(&self.config);
        let white = |a: f32| [1.0, 1.0, 1.0, a];
        let tint = |a: f32| [accent[0], accent[1], accent[2], a];
        let pen = Pen { font, s };
        let rect = |x: f32, y: f32, w: f32, h: f32| pen.rect(x, y, w, h);
        let text = |target: &mut PixmapMut, text: &str, x: f32, middle: f32, size: f32, color| pen.text(target, text, x, middle, size, color);
        let fit = |label: &str, size: f32, room: f32| pen.fit(label, size, room);
        let width = |label: &str, size: f32| pen.width(label, size);
        let ring = |target: &mut PixmapMut, at: [f32; 4], radius: f32| draw::ring(target, at, radius * s, 2.0 * s, tint(1.0));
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
        let warm = [1.0, 0.72, 0.42, 1.0];
        if self.category == SHORTCUTS && self.bindings.silent {
            let word = "KGlobalAccel does not answer";
            text(target, word, VALUE_RIGHT - width(word, 11.0), (self.top() + 26) as f32, 11.0, warm);
        }
        // Where in a long category the view is.
        let all = self.rows().len();
        if all > VIEW {
            let track = (VIEW as i32 * STEP - (STEP - CARD)) as f32;
            let (from, length) = (track * self.first as f32 / all as f32, track * VIEW as f32 / all as f32);
            draw::fill(target, rect(WIDTH as f32 - 7.0, (self.top() + CARDS) as f32 + from, 3.0, length), 1.5 * s, white(0.25));
        }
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
                let color = if chosen { [DARK[0], DARK[1], DARK[2], fade] } else { white(0.75 * fade) };
                text(target, option, left + (part - width(option, size)) / 2.0, middle, size, color);
            }
        };
        for (i, row) in self.rows().iter().enumerate().filter(|(i, _)| self.visible(*i)) {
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
                    pen.switch(target, VALUE_RIGHT, middle, self.config.on(key), accent, 1.0);
                }
                Row::Button(name, button) => {
                    label(target, name, 0.92);
                    pen.button(target, button, TRACK.0, VALUE_RIGHT, middle, tint(1.0), DARK);
                }
                Row::Choice(auto, covered, name) => {
                    text(target, name, x, middle, fit(name, 13.0, CHOICE - 8.0 - x), white(0.92 * fade));
                    segments(target, &CHOICES, self.hiding(auto, covered), middle, fade);
                }
                Row::Segments(key, name) => {
                    label(target, name, 0.92 * fade);
                    segments(target, &STYLES, self.config.get(key).round() as usize, middle, fade);
                }
                Row::Shortcut(n) => {
                    label(target, &shortcuts::ALL[n].friendly(), 0.92);
                    let at = rect(CHOICE, middle - 14.0, VALUE_RIGHT - CHOICE, 28.0);
                    draw::fill(target, at, 9.0 * s, white(0.09));
                    let recording = self.bindings.recording == Some(n);
                    if recording {
                        draw::ring(target, at, 9.0 * s, 1.5 * s, tint(1.0));
                    }
                    let note = self.bindings.notes.iter().find(|note| note.0 == n).map(|note| note.1.clone());
                    let (word, color) = match note {
                        Some(note) => (note, warm),
                        None if recording => ("Press keys…".to_string(), tint(1.0)),
                        None => (self.bindings.keys.as_ref().and_then(|k| k.get(n)).cloned().unwrap_or_else(|| "…".into()), white(0.92)),
                    };
                    let room = VALUE_RIGHT - CHOICE;
                    // Shrunk only as far as it reads, then cut.
                    let size = fit(&word, 12.0, room - 16.0).max(10.0);
                    let word = font.map_or_else(|| word.clone(), |f| ellipsize(f, &word, size, room - 16.0));
                    text(target, &word, CHOICE + (room - width(&word, size)) / 2.0, middle, size, color);
                }
                Row::Cycle(key, name, options) => {
                    label(target, name, 0.92);
                    let room = VALUE_RIGHT - TRACK.0;
                    draw::fill(target, rect(TRACK.0, middle - 14.0, room, 28.0), 9.0 * s, white(0.09));
                    let word = options[self.config.get(key).round() as usize];
                    text(target, word, TRACK.0 + (room - width(word, 12.0)) / 2.0, middle, 12.0, white(0.92));
                }
                Row::Restore(name, button) => {
                    label(target, name, 0.92);
                    pen.button(target, button, TRACK.0, VALUE_RIGHT, middle, tint(1.0), DARK);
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
        // A keyboard: its case, keys and space bar.
        SHORTCUTS => {
            for [ax, ay, bx, by] in [[-7.5, -5.0, 7.5, -5.0], [7.5, -5.0, 7.5, 5.0], [7.5, 5.0, -7.5, 5.0], [-7.5, 5.0, -7.5, -5.0], [-3.0, 2.0, 3.0, 2.0]] {
                line(&mut path, ax, ay, bx, by);
            }
            for at in [-4.0, 0.0, 4.0] {
                line(&mut path, at - 0.3, -1.5, at + 0.3, -1.5);
            }
        }
        // Sliding off an edge.
        7 => {
            for [ax, ay, bx, by] in [[-7.0, -6.0, 7.0, -6.0], [0.0, 6.5, 0.0, -2.0], [0.0, -2.0, -4.0, 2.0], [0.0, -2.0, 4.0, 2.0]] {
                line(&mut path, ax, ay, bx, by);
            }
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

/// The form and the file it is saved to.
struct Settings {
    form: Form,
    path: PathBuf,
    /// The file on disk was read completely, so it can be replaced without keeping a copy.
    clean: bool,
    save_at: Option<Instant>,
    editor: Option<Editor>,
}

impl Settings {
    /// Ask the pill for its overlay and leave: we hold our own copy of the settings, which would
    /// overwrite the placement chosen there. Returns whether it was asked.
    fn reorganize(&mut self) -> bool {
        self.save();
        let asked = self.path.with_file_name("reorganize");
        // In one step, so no shell reads it before the screen's name is in.
        let written = self.path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| {
            let temporary = asked.with_extension("tmp");
            std::fs::write(&temporary, std::env::var(crate::screens::SCREEN).unwrap_or_default())?;
            std::fs::rename(temporary, asked)
        });
        written.inspect_err(|e| eprintln!("smooth-linux: cannot open the overlay: {e}")).is_ok()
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
}

/// What was changed last is written however the window ends.
impl Drop for Settings {
    fn drop(&mut self) {
        self.save();
    }
}

impl Content for Settings {
    fn title(&self) -> &'static str {
        TITLE
    }
    fn size(&self) -> (i32, i32) {
        (WIDTH, self.form.height())
    }
    fn set_header(&mut self, header: bool) {
        self.form.header = header;
    }
    fn header(&self) -> bool {
        self.form.header
    }
    fn paint(&self, target: &mut PixmapMut, font: Option<&Font>, theme: &Theme, scale: u32) {
        self.form.paint(target, font, theme, scale);
    }
    fn press(&mut self, x: f32, y: f32) -> bool {
        self.form.press(x, y)
    }
    fn drag(&mut self, x: f32) -> bool {
        self.form.drag(x)
    }
    fn release(&mut self) {
        self.form.release();
    }
    fn scroll(&mut self, x: f32, y: f32, steps: f32) -> bool {
        self.form.scroll(x, y, steps)
    }
    fn key(&mut self, code: u32, shift: bool) -> Option<bool> {
        self.form.key(code, shift)
    }
    /// A setting changed: write it soon, so the pill follows while dragging.
    fn changed(&mut self) {
        self.save_at.get_or_insert(Instant::now() + Duration::from_millis(60));
    }
    fn focused(&mut self) {
        // They may have been changed in System Settings meanwhile.
        self.form.bindings.asked = false;
    }
    fn unfocused(&mut self) {
        self.form.cancel();
    }
    fn recording(&self) -> bool {
        self.form.bindings.recording.is_some()
    }
    fn record(&mut self, sym: Keysym, held: &Modifiers, pressed: bool) {
        self.form.record(sym, held, pressed);
    }
    fn wake(&self) -> Option<BorrowedFd<'_>> {
        self.editor.as_ref().map(Editor::fd)
    }
    fn timeout(&self) -> Option<Duration> {
        self.save_at.map(|at| at.saturating_duration_since(Instant::now()))
    }
    fn turn(&mut self) -> Turn {
        let mut turn = Turn::default();
        if self.save_at.is_some_and(|at| Instant::now() >= at) {
            self.save();
        }
        if std::mem::take(&mut self.form.reorganize) {
            turn.exit = self.reorganize();
        }
        // Asked only here, as asking starts the service that measures them.
        if self.form.category == HARDWARE && self.form.cards.is_none() {
            self.form.cards = Some(sensors::card_names());
            turn.redraw = true;
        }
        turn.redraw |= std::mem::take(&mut self.form.moved);
        if let Some(editor) = &self.editor {
            self.form.asks().into_iter().for_each(|ask| editor.ask(ask));
            for answer in editor.answers() {
                self.form.answered(answer);
                turn.redraw = true;
            }
        }
        turn
    }
}

pub fn run(category: Option<&str>) -> Result<(), Box<dyn Error>> {
    // Held until the process ends: one settings window per session.
    let Some(_lock) = window::lock("settings")? else { return Ok(()) };
    let theme = theme::load();
    let path = config::path().ok_or("HOME is not set")?;
    let (config, clean) = config::load(&path);
    let mut form = Form::new(config);
    form.system_hue = theme.hue;
    form.show(category.unwrap_or_default());
    let editor = Editor::start().map_err(|e| eprintln!("smooth-linux: shortcuts cannot be edited: {e}")).ok();
    window::open(APP_ID, theme, Settings { form, path, clean, save_at: None, editor })?.run()
}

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

        form.press(20.0, (form.item_top(7) + 5) as f32);
        assert!(!form.press(TRACK.0, y(7)), "delay is off while always visible");
        assert!(!form.press(VALUE_RIGHT - 5.0, y(1)), "the clock hides with the bar while they are together");
        assert!(form.press(VALUE_RIGHT - 5.0, y(0)));
        assert!(form.config.on(Key::AutoHide));
        assert!(form.press(TRACK.0, y(7)));
        assert_eq!(form.config.get(Key::HideDelay), 0.0);
        form.press(20.0, (form.item_top(4) + 5) as f32);
        assert!(form.press(TRACK.0, y(0)) && form.config.on(Key::DynamicDesktops));

        let mut animation = open(3);
        assert!(animation.press(TRACK.0, y(0)));
        assert!(!animation.config.on(Key::Magnify) && !animation.enabled(1));

        let reset = (form.reset_top() + 5) as f32;
        assert!(form.press(20.0, reset), "reset covers every category");
        assert_eq!(form.config, Config::default());
    }

    #[test]
    fn each_pill_hides_never_when_covered_or_always() {
        let mut form = open(7);
        let third = |i: usize| CHOICE + (VALUE_RIGHT - CHOICE) / 3.0 * (i as f32 + 0.5);
        let keys = |form: &Form| (form.config.on(Key::AutoHide), form.config.on(Key::HideCovered));
        assert!(form.press(third(1), y(0)));
        assert_eq!(keys(&form), (false, true));
        assert!(form.enabled(7), "the delay counts");
        assert!(form.press(third(2), y(0)));
        assert_eq!(keys(&form), (true, false));
        assert!(!form.press(third(2), y(0)));
        assert!(form.press(third(0), y(0)));
        assert_eq!(keys(&form), (false, false));
        assert!(!form.enabled(7));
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
        assert!(CATEGORIES.iter().all(|(_, rows)| form.card_top(rows.len().min(VIEW) - 1) + CARD < HEIGHT));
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
        form.press(20.0, (form.item_top(7) + 5) as f32);
        assert!(form.press(VALUE_RIGHT - 5.0, y(1)));
        assert!(form.config.on(Key::ClockAutoHide) && form.enabled(7), "so the delay counts");
    }

    #[test]
    fn the_system_pill_hides_on_its_own_unless_it_is_with_the_bar() {
        let mut form = Form::new(Config::default());
        form.press(20.0, (form.item_top(7) + 5) as f32);
        assert!(form.press(VALUE_RIGHT - 5.0, y(2)), "bottom right by default, apart from the bar");
        assert!(form.config.on(Key::SystemAutoHide) && form.enabled(7));
        form.config.set(Key::SystemAlign, 1.0);
        assert!(!form.enabled(2));
    }

    #[test]
    fn the_desktops_pill_hides_on_its_own_while_shown_apart_from_the_bar() {
        let mut form = open(7);
        assert!(form.press(VALUE_RIGHT - 5.0, y(3)), "bottom left by default");
        assert!(form.config.on(Key::DesktopsAutoHide) && form.enabled(7));
        form.config.set(Key::DesktopsAlign, 1.0);
        assert!(!form.enabled(3));
        form.config.set(Key::DesktopsAlign, 0.0);
        form.config.set(Key::DesktopsPill, 0.0);
        assert!(!form.enabled(3), "nothing to hide");
        let mut layout = open(0);
        assert!(layout.press(TRACK.0, y(5)) && !layout.config.on(Key::DesktopsPill));
    }

    fn page() -> Form {
        let mut form = open(SHORTCUTS);
        assert_eq!(form.asks(), [Ask::Read]);
        assert!(form.asks().is_empty(), "once");
        form
    }

    fn held(ctrl: bool, shift: bool, logo: bool) -> Modifiers {
        Modifiers { ctrl, shift, logo, ..Default::default() }
    }

    #[test]
    fn a_click_on_a_shortcut_records_the_next_keys() {
        let mut form = page();
        let (none, meta) = (held(false, false, false), held(false, false, true));
        assert!(!form.press(LEFT as f32 + 20.0, y(1)) && form.bindings.recording == Some(1));
        form.record(Keysym::Super_L, &none, true);
        form.record(Keysym::x, &meta, true);
        form.record(Keysym::x, &meta, false);
        form.record(Keysym::Super_L, &meta, false);
        assert_eq!((form.asks(), form.bindings.recording), (vec![Ask::Set(1, 0x1000_0058)], None));
        form.press(LEFT as f32 + 20.0, y(0));
        form.record(Keysym::Super_L, &none, true);
        assert!(form.asks().is_empty(), "not until it is let go");
        form.record(Keysym::Super_L, &meta, false);
        assert_eq!(form.asks(), [Ask::Set(0, Action::Start.key())]);
        // Ctrl after Super is not Super alone.
        form.press(LEFT as f32 + 20.0, y(0));
        form.record(Keysym::Super_L, &none, true);
        form.record(Keysym::Control_L, &meta, true);
        form.record(Keysym::Super_L, &meta, false);
        assert!(form.asks().is_empty() && form.bindings.recording == Some(0));
    }

    #[test]
    fn escape_a_click_and_losing_the_focus_call_a_recording_off_and_typing_keys_are_refused() {
        let mut form = page();
        let none = held(false, false, false);
        form.press(LEFT as f32 + 20.0, y(2));
        form.record(Keysym::a, &none, true);
        assert_eq!((form.bindings.recording, form.bindings.notes.len()), (Some(2), 1), "still listening");
        form.record(Keysym::Escape, &none, true);
        assert!(form.bindings.recording.is_none() && form.asks().is_empty() && form.bindings.notes.is_empty(), "and the refusal goes");
        form.press(LEFT as f32 + 20.0, y(2));
        form.record(Keysym::Escape, &held(true, false, false), true);
        assert_eq!(form.asks(), [Ask::Set(2, 0x0500_0000)], "with a modifier it is a key");
        form.press(LEFT as f32 + 20.0, y(2));
        form.press(20.0, (form.item_top(0) + 5) as f32);
        assert!(form.bindings.recording.is_none());
    }

    #[test]
    fn the_long_page_scrolls_and_has_the_modifier_and_the_restore_button() {
        let mut form = page();
        let all = form.rows().len();
        assert!(!form.scroll(TRACK.0, y(0), 99.0), "no setting changes");
        assert_eq!((form.first, std::mem::take(&mut form.moved)), (all - VIEW, true));
        let modifier = y(VIEW - 2);
        for want in [1.0, 2.0, 0.0] {
            assert!(form.press(VALUE_RIGHT - 5.0, modifier));
            assert_eq!(form.config.get(Key::VolumeModifier), want);
        }
        assert!(!form.press(VALUE_RIGHT - 5.0, y(VIEW - 1)));
        assert_eq!(form.asks(), [Ask::Reset]);
        form.scroll(TRACK.0, y(0), -99.0);
        assert_eq!(form.first, 0);
        // The keyboard brings the card into view.
        form.focus = 0;
        for _ in 0..all {
            form.key(key::TAB, false);
        }
        assert_eq!((form.focus, form.first), (all, all - VIEW));
    }

    #[test]
    fn a_cycling_row_takes_the_next_on_a_click_and_goes_both_ways_with_the_arrows() {
        for (category, row, key, n) in [(4, 2, Key::SearchEngine, 6), (SHORTCUTS, VIEW - 2, Key::VolumeModifier, 3)] {
            let mut form = open(category);
            form.scroll(TRACK.0, y(0), 99.0);
            for want in (1..n).chain([0]) {
                assert!(form.press(VALUE_RIGHT - 5.0, y(row)));
                assert_eq!(form.config.get(key), want as f32);
            }
            assert_eq!(form.key(key::LEFT, false), Some(true));
            assert_eq!(form.config.get(key), (n - 1) as f32);
            assert_eq!(form.key(key::RIGHT, false), Some(true));
            assert_eq!(form.config.get(key), 0.0);
        }
    }

    #[test]
    fn keyboard_reaches_sidebar_and_controls() {
        let mut form = Form::new(Config::default());
        assert_eq!(form.key(key::UP, false), Some(false));
        assert_eq!((form.category, form.focus), (8, 0), "up and down move in the sidebar");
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
        assert_eq!(form.focus, 5, "the usage pill");
        form.key(key::TAB, false);
        assert_eq!(form.focus, 6, "the temperatures");
        form.key(key::TAB, false);
        assert_eq!(form.focus, 7, "the island");
        form.key(key::TAB, false);
        assert_eq!(form.focus, 9, "past the delay while nothing hides, reset");
        form.key(key::TAB, false);
        assert_eq!(form.focus, 0, "and round to the sidebar");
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

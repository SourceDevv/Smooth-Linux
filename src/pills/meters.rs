//! The usage and temperature pills: the processor, then the graphics card, each with its number.
use crate::config::{Config, Key};
use crate::paint::draw::{self, Look};
use crate::pills::place::{PILLS, TEMPERATURES, USAGE};
use crate::services::sensors::{self, Reading};
use crate::paint::text::Font;
use crate::paint::ui::{self, Icon};
use crate::{Pill, pills::clock, swap_red_blue};
use resvg::tiny_skia::{LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform};

/// Sizes at zoom 1: the padding at the ends, the room between two parts, the icon's box, the icon,
/// the spaces around the number, the curve, and the ring with its icon.
const INSET: f32 = 12.0;
const SPACE: f32 = 15.0;
const BOX: f32 = 17.0;
const ICON: f32 = 15.0;
const LABEL: f32 = 7.0;
const BEFORE_CURVE: f32 = 8.0;
const CURVE: f32 = 52.0;
const RING: f32 = 24.0;
const RING_LINE: f32 = 2.4;
const RING_ICON: f32 = 10.0;
const WARN: [f32; 3] = [1.0, 0.62, 0.22];
const BAD: [f32; 3] = [1.0, 0.36, 0.33];

/// Both pills, in the order of their places.
pub const METERS: [usize; 2] = [USAGE, TEMPERATURES];

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Style {
    #[default]
    Full,
    Ring,
    Number,
}

/// One part of a pill.
#[derive(Clone, PartialEq, Debug)]
pub struct Item {
    pub card: bool,
    /// The number shown; none while it is not known.
    pub value: Option<u16>,
    /// The same from 0 to 100, percent or degrees Celsius.
    pub load: u8,
    /// The last loads, only where a curve shows them.
    pub curve: Vec<u8>,
}

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Shown {
    pub style: Style,
    pub degrees: bool,
    pub items: Vec<Item>,
}

/// What the pill `pill` shows of `reading`.
pub fn shown(pill: usize, reading: &Reading, config: &Config, fahrenheit: bool) -> Shown {
    let style = [Style::Full, Style::Ring, Style::Number][config.get(Key::Meters).round() as usize];
    let degrees = pill == TEMPERATURES;
    let item = |card: bool, sensor: &str| {
        let history = reading.history.get(sensor).map_or(&[][..], Vec::as_slice);
        let load = |v: f32| v.round().clamp(0.0, 100.0) as u8;
        let now = history.last().copied().flatten();
        let value = now.map(|v| if degrees && fahrenheit { v * 9.0 / 5.0 + 32.0 } else { v }.round().max(0.0) as u16);
        let mut curve = Vec::new();
        if style == Style::Full {
            // From the first value there is: nothing before it was zero.
            curve.extend(history.iter().skip_while(|v| v.is_none()).map(|v| v.map_or(0, load)));
        }
        Item { card, value, load: now.map_or(0, load), curve }
    };
    let (cpu, gpu) = if degrees { (Key::CpuTemperature, Key::GpuTemperature) } else { (Key::CpuUsage, Key::GpuUsage) };
    let mut items = Vec::new();
    if reading.alive {
        if config.on(cpu) {
            items.push(item(false, if degrees { sensors::CPU_TEMPERATURE } else { sensors::CPU_USAGE }));
        }
        if config.on(gpu) {
            for card in sensors::chosen(&reading.cards, &config.gpu).into_iter().map(|i| &reading.cards[i]) {
                if !degrees {
                    items.push(item(true, &card.usage()));
                } else if card.warm {
                    items.push(item(true, &card.temperature()));
                }
            }
        }
    }
    Shown { style, degrees, items }
}

impl Shown {
    /// Width at zoom 1, with room for `number`, the width of "100%"; none with nothing to show.
    fn width(&self, number: f32) -> f32 {
        let n = self.items.len() as f32;
        if n == 0.0 {
            return 0.0;
        }
        let each = number
            + match self.style {
                Style::Full => BOX + LABEL + BEFORE_CURVE + CURVE,
                Style::Ring => RING + LABEL,
                Style::Number => 0.0,
            };
        INSET * 2.0 + each * n + SPACE * (n - 1.0)
    }
}

/// The colour of a load: the accent, orange over 80 and red over 92.
fn color(load: u8, accent: [f32; 3]) -> [f32; 3] {
    match load {
        93.. => BAD,
        81.. => WARN,
        _ => accent,
    }
}

fn paint([r, g, b]: [f32; 3], a: f32) -> Paint<'static> {
    let mut paint = Paint { anti_alias: true, ..Default::default() };
    paint.set_color_rgba8((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8, (a * 255.0) as u8);
    paint
}

/// The loads as a line in `[x, y, w, h]`, with a soft fill under it.
fn curve(out: &mut Pixmap, [x, y, w, h]: [f32; 4], loads: &[u8], line: f32, color: [f32; 3]) {
    // A full history spans the curve; a shorter one ends at the right.
    let step = w / (sensors::KEPT - 1) as f32;
    let from = x + w - step * loads.len().saturating_sub(1) as f32;
    let at = |i: usize| (from + step * i as f32, y + h * (1.0 - f32::from(loads[i]) / 100.0));
    let trace = || {
        let mut path = PathBuilder::new();
        let (px, py) = at(0);
        path.move_to(px, py);
        for i in 1..loads.len() {
            let (px, py) = at(i);
            path.line_to(px, py);
        }
        path
    };
    if loads.len() < 2 {
        return;
    }
    let mut under = trace();
    under.line_to(x + w, y + h);
    under.line_to(from, y + h);
    under.close();
    if let Some(path) = under.finish() {
        out.fill_path(&path, &paint(color, 0.18), Default::default(), Transform::identity(), None);
    }
    if let Some(path) = trace().finish() {
        let stroke = Stroke { width: line, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() };
        out.stroke_path(&path, &paint(color, 1.0), &stroke, Transform::identity(), None);
    }
}

/// A ring around `(cx, cy)`, filled clockwise from the top as far as `load`.
pub(crate) fn ring(out: &mut Pixmap, (cx, cy): (f32, f32), radius: f32, width: f32, load: u8, color: [f32; 3]) {
    draw::ring(&mut out.as_mut(), [cx - radius - width / 2.0, cy - radius - width / 2.0, radius * 2.0 + width, radius * 2.0 + width], radius + width / 2.0, width, [1.0, 1.0, 1.0, 0.16]);
    if load == 0 {
        return;
    }
    let mut path = PathBuilder::new();
    let turn = f32::from(load) / 100.0 * std::f32::consts::TAU;
    for i in 0..=48 {
        let a = turn * i as f32 / 48.0 - std::f32::consts::FRAC_PI_2;
        let (x, y) = (cx + radius * a.cos(), cy + radius * a.sin());
        if i == 0 { path.move_to(x, y) } else { path.line_to(x, y) }
    }
    if let Some(path) = path.finish() {
        let stroke = Stroke { width, line_cap: LineCap::Round, ..Default::default() };
        out.stroke_path(&path, &paint(color, 1.0), &stroke, Transform::identity(), None);
    }
}

type FaceKey = (draw::Geometry, Look, u32, Shown, [u32; 3]);

#[derive(Default)]
pub struct Meter {
    pub shown: Shown,
    /// Width at zoom 1; 0 when there is no pill.
    pub width: f32,
    face: Option<(FaceKey, Pixmap)>,
}

pub struct Meters {
    bold: Option<Font>,
    /// Width of "100%" at zoom 1.
    number: f32,
    pub fahrenheit: bool,
    pills: [Meter; 2],
    /// Painted again since it was last put on the bar's surface.
    pub changed: bool,
}

impl Meters {
    pub fn new(bold: Option<Font>, fahrenheit: bool) -> Meters {
        let number = bold.as_ref().map_or(0.0, |f| f.width("100%", ui::TEXT).ceil());
        Meters { bold, number, fahrenheit, pills: Default::default(), changed: false }
    }

    /// Width of the pill at zoom 1; 0 when there is none, as without a font.
    pub fn width(&self, pill: usize) -> f32 {
        self.pills[usize::from(pill == TEMPERATURES)].width
    }

    /// Take what there is now to show; whether it is another thing, and whether also wider.
    pub fn update(&mut self, pill: usize, reading: &Reading, config: &Config) -> (bool, bool) {
        let new = shown(pill, reading, config, self.fahrenheit);
        let width = if self.bold.is_some() { new.width(self.number) } else { 0.0 };
        let meter = &mut self.pills[usize::from(pill == TEMPERATURES)];
        if new == meter.shown && width == meter.width {
            return (false, false);
        }
        let resized = width != meter.width;
        (meter.shown, meter.width) = (new, width);
        (true, resized)
    }

    /// The parts over the glass at `[x, y, w, h]` of logical pixels, in RGBA.
    #[allow(clippy::too_many_arguments)]
    fn content(&self, out: &mut Pixmap, shown: &Shown, [x, y, _, h]: [f32; 4], zoom: f32, scale: u32, accent: [f32; 3]) {
        let Some(bold) = &self.bold else { return };
        let s = scale as f32;
        let z = zoom * s;
        let (y, h) = (y * s, h * s);
        let white = |a: f32| [1.0, 1.0, 1.0, a];
        let middle = (y + h / 2.0).round();
        let mut at = x * s + INSET * z;
        for item in &shown.items {
            let icon = if item.card { Icon::Gpu } else { Icon::Cpu };
            let tint = color(item.load, accent);
            match shown.style {
                Style::Full => {
                    ui::draw_icon(out, icon, (at + BOX / 2.0 * z).round(), middle, (ICON * z).round(), white(0.75));
                    at += (BOX + LABEL) * z;
                }
                Style::Ring => {
                    let centre = ((at + RING / 2.0 * z).round(), middle);
                    ring(out, centre, (RING - RING_LINE) / 2.0 * z, RING_LINE * z, item.load, tint);
                    ui::draw_icon(out, icon, centre.0, middle, (RING_ICON * z).round(), white(0.75));
                    at += (RING + LABEL) * z;
                }
                Style::Number => {}
            }
            let unit = if shown.degrees { "\u{b0}" } else { "%" };
            let says = item.value.map_or_else(|| "\u{2013}".to_string(), |v| format!("{v}{unit}"));
            // Without a ring or a curve the number has to say when it is too much.
            let [r, g, b] = if shown.style == Style::Number && item.load > 80 { tint } else { [1.0; 3] };
            bold.draw(&mut out.as_mut(), &says, at.round(), middle, ui::TEXT * z, [r, g, b, 0.97]);
            at += self.number * z;
            if shown.style == Style::Full {
                at += BEFORE_CURVE * z;
                curve(out, [at, y + 11.0 * z, CURVE * z, h - 22.0 * z], &item.curve, 1.6 * z, tint);
                at += CURVE * z;
            }
            at += SPACE * z;
        }
    }

    /// The pill's glass with its content and shadow, in RGBA.
    pub fn picture(&self, pill: usize, look: &Look, geo: &draw::Geometry, scale: u32, accent: [f32; 3]) -> Option<Pixmap> {
        let panel = clock::capsule(geo, geo.pill_width(pill));
        let mut out = panel.paint(look, scale)?;
        let shown = &self.pills[usize::from(pill == TEMPERATURES)].shown;
        self.content(&mut out, shown, panel.rect, geo.zoom, scale, accent);
        Some(out)
    }

    /// [`Self::picture`] as it is now, painted only when it changes, its red and blue already as
    /// `wl_shm` wants them.
    pub fn face(&mut self, pill: usize, geo: draw::Geometry, look: Look, scale: u32, accent: [f32; 3]) -> Option<&Pixmap> {
        let i = usize::from(pill == TEMPERATURES);
        // Only the sizes matter, not how wide the bar is.
        let sizes = draw::Geometry { apps: 0, pins: 0, room: 0, extra: 0, ..geo };
        let key = (sizes, look, scale, self.pills[i].shown.clone(), accent.map(f32::to_bits));
        if self.pills[i].face.as_ref().is_none_or(|(k, _)| *k != key) {
            let mut pixels = self.picture(pill, &look, &geo, scale, accent)?;
            swap_red_blue(pixels.data_mut());
            self.pills[i].face = Some((key, pixels));
            self.changed = true;
        }
        self.pills[i].face.as_ref().map(|(_, p)| p)
    }
}

impl Pill {
    /// Ask for what the settings show, and draw what is new.
    pub(crate) fn meters_changed(&mut self) {
        let mut changed = [false; PILLS];
        let mut resized = false;
        for pill in METERS {
            let (other, wider) = sensors::board().look(|r| self.meters.update(pill, r, &self.config));
            changed[pill] = other;
            resized |= wider;
        }
        if resized {
            self.refit();
            self.redraw();
            return;
        }
        for pill in METERS.into_iter().filter(|&p| changed[p]) {
            if self.in_bar(pill) {
                let callback = !self.frame_pending && !self.settled();
                self.draw(callback);
            } else {
                self.side_draw(pill);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::sensors::Card;

    fn reading() -> Reading {
        let card = |n: u32, name: &str, warm| Card { id: format!("gpu{n}"), name: name.into(), warm };
        let history = [(sensors::CPU_USAGE, 7.4), (sensors::CPU_TEMPERATURE, 100.0), ("gpu/gpu0/usage", 100.0), ("gpu/gpu0/temperature", 62.0)];
        let history = history.into_iter().map(|(id, v)| (id.to_string(), vec![Some(v)])).collect();
        Reading { alive: true, cards: vec![card(0, "Big", true), card(1, "Small", false)], history }
    }

    #[test]
    fn a_pill_shows_what_is_switched_on_and_is_gone_with_nothing() {
        let (reading, mut config) = (reading(), Config::default());
        let values = |pill, config: &Config, f| shown(pill, &reading, config, f).items.iter().map(|i| i.value).collect::<Vec<_>>();
        assert_eq!(values(USAGE, &config, false), [Some(7), Some(100)]);
        assert_eq!(values(TEMPERATURES, &config, false), [Some(100), Some(62)]);
        assert_eq!(values(TEMPERATURES, &config, true), [Some(212), Some(144)]);
        config.gpu = sensors::ALL.into();
        assert_eq!(values(USAGE, &config, false).len(), 3);
        assert_eq!(values(USAGE, &config, false)[2], None, "not read yet");
        assert_eq!(values(TEMPERATURES, &config, false).len(), 2, "a card without one is left out");
        config.set(Key::CpuUsage, 0.0);
        config.set(Key::GpuUsage, 0.0);
        assert!(values(USAGE, &config, false).is_empty());
        assert!(shown(TEMPERATURES, &Reading::default(), &Config::default(), false).items.is_empty(), "no service");
    }

    #[test]
    fn the_width_does_not_move_with_the_numbers_and_only_a_curve_keeps_the_past() {
        let (mut reading, mut config) = (reading(), Config::default());
        let width = |reading: &Reading, config: &Config| shown(USAGE, reading, config, false).width(30.0);
        let was = width(&reading, &config);
        reading.history.insert(sensors::CPU_USAGE.into(), vec![Some(0.0), Some(100.0)]);
        assert_eq!(width(&reading, &config), was);
        assert_eq!(shown(USAGE, &reading, &config, false).items[0].curve, [0, 100]);
        reading.history.insert(sensors::CPU_USAGE.into(), vec![None, None, Some(40.0), None, Some(50.0)]);
        assert_eq!(shown(USAGE, &reading, &config, false).items[0].curve, [40, 0, 50], "nothing before the first value");
        config.set(Key::Meters, 1.0);
        assert!(width(&reading, &config) < was && shown(USAGE, &reading, &config, false).items[0].curve.is_empty());
        let ring = width(&reading, &config);
        config.set(Key::Meters, 2.0);
        assert!(width(&reading, &config) < ring);
        assert_eq!(Shown::default().width(30.0), 0.0);
    }

    #[test]
    fn the_colour_warns_over_80_and_92() {
        let accent = [0.1, 0.2, 0.3];
        assert_eq!([0, 80, 81, 92, 93, 100].map(|v| color(v, accent)), [accent, accent, WARN, WARN, BAD, BAD]);
    }
}

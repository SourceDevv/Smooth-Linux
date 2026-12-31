//! The desktops pill: a dot for each KDE virtual desktop, the current one a longer one.
use crate::paint::draw::{self, Geometry, Look};
use crate::services::windows::Windows;
use crate::{Pill, pills::clock, launcher::magnify, swap_red_blue};
use resvg::tiny_skia::Pixmap;
use smithay_client_toolkit::seat::pointer::AxisScroll;

/// Sizes at zoom 1: each end, one dot's share, how much longer the current one is, a dot.
const PAD: f32 = 10.0;
const SLOT: f32 = 17.0;
const LONG: f32 = 14.0;
const DOT: f32 = 7.0;
/// Past this many desktops the dots stand closer instead of the pill growing.
const MOST: usize = 12;
/// How far a touchpad scrolls for one desktop.
const SWIPE: f64 = 80.0;

#[derive(Default)]
pub struct Dots {
    /// Each desktop's id, and whether a window is on it.
    list: Vec<(String, bool)>,
    current: usize,
    /// How much of the current one each dot is, on its way to 0 or 1.
    shares: Vec<f32>,
    /// Width of the pill at zoom 1; 0 while there is none.
    pub width: f32,
    /// Painted otherwise since it was last put on screen.
    pub changed: bool,
    /// The dot the left button went down on.
    pub pressed: Option<usize>,
    /// Scrolled, not yet a whole desktop.
    wheel: f64,
    /// Asked for and not yet told, so that quick notches add up.
    asked: Option<usize>,
    face: Option<(FaceKey, Pixmap)>,
}

type FaceKey = (Geometry, Look, u32, [f32; 3], Vec<(f32, bool)>);

fn slot(n: usize) -> f32 {
    SLOT * MOST as f32 / n.max(MOST) as f32
}

/// How many desktops a scroll is worth, forward for down or right; the rest is kept in `wheel`.
fn notches(wheel: &mut f64, value120: i32, absolute: f64) -> isize {
    *wheel += if value120 != 0 { f64::from(value120) / 120.0 } else { absolute / SWIPE };
    let whole = wheel.trunc();
    *wheel -= whole;
    whole as isize
}

impl Dots {
    /// Take the desktops of now; false when nothing to show has changed.
    pub fn update(&mut self, windows: &Windows, output: Option<&str>, on: bool) -> bool {
        let list = windows.desktops.iter().map(|d| (d.id.clone(), windows.occupied(&d.id))).collect();
        self.set(list, windows.current(output), on)
    }

    fn set(&mut self, list: Vec<(String, bool)>, current: Option<&str>, on: bool) -> bool {
        let current = current.and_then(|c| list.iter().position(|d| d.0 == c));
        // While the current one goes away, the next is not yet told: the pill stays as it is.
        let show = on && list.len() > 1 && (current.is_some() || self.width > 0.0);
        let current = current.unwrap_or_else(|| self.current.min(list.len().saturating_sub(1)));
        let width = if show { PAD * 2.0 + slot(list.len()) * list.len() as f32 + LONG } else { 0.0 };
        if (&list, current, width) == (&self.list, self.current, self.width) {
            return false;
        }
        if current != self.current {
            self.asked = None;
        }
        // A new pill starts where it is; later, each dot keeps its share by id.
        let fresh = self.width == 0.0;
        self.shares = list.iter().enumerate().map(|(i, d)| {
            let had = self.list.iter().position(|o| o.0 == d.0).and_then(|j| self.shares.get(j).copied());
            had.filter(|_| !fresh).unwrap_or(if fresh && i == current { 1.0 } else { 0.0 })
        }).collect();
        (self.list, self.current, self.width, self.changed) = (list, current, width, true);
        true
    }

    fn target(&self, i: usize) -> f32 {
        if i == self.current { 1.0 } else { 0.0 }
    }

    pub fn settled(&self) -> bool {
        self.width == 0.0 || self.shares.iter().enumerate().all(|(i, &s)| s == self.target(i))
    }

    pub fn step(&mut self, dt: f32, animate: bool) {
        if self.settled() {
            return;
        }
        for i in 0..self.shares.len() {
            let to = self.target(i);
            self.shares[i] = if animate { magnify::ease(self.shares[i], to, dt) } else { to };
        }
        self.changed = true;
    }

    /// Where dot `i`'s share of the pill starts and ends, at zoom 1. The shares add up to the
    /// pill's length, so there is no dead space between them.
    fn spans(&self) -> impl Iterator<Item = (f32, f32)> {
        let slot = slot(self.list.len());
        self.shares.iter().scan(PAD, move |at, share| {
            let from = *at;
            *at += slot + LONG * share;
            Some((from, *at))
        })
    }

    /// The desktop under `x` pixels from the pill's left; its ends belong to the outer dots.
    pub fn at(&self, x: f32, zoom: f32) -> Option<usize> {
        let x = x / zoom;
        self.spans().position(|(_, to)| x < to).or(self.list.len().checked_sub(1))
    }

    pub fn leave(&mut self) {
        (self.pressed, self.wheel, self.asked) = (None, 0.0, None);
    }

    /// The glass with its dots, in RGBA.
    pub fn picture(&self, look: &Look, geo: &Geometry, scale: u32, accent: [f32; 3]) -> Option<Pixmap> {
        let panel = clock::capsule(geo, geo.desk_width());
        let mut out = panel.paint(look, scale)?;
        let [x, y, _, h] = panel.rect;
        let (s, z) = (scale as f32, panel.zoom);
        let dot = DOT.min(slot(self.list.len()) * 0.6);
        for ((from, to), (&share, &(_, occupied))) in self.spans().zip(self.shares.iter().zip(&self.list)) {
            let wide = dot + LONG * share;
            let left = x + ((from + to - wide) / 2.0) * z;
            let rect = [left * s, (y + (h - dot * z) / 2.0) * s, wide * z * s, dot * z * s];
            let faint = if occupied { 0.62 } else { 0.28 };
            let mix = |c: f32| 1.0 + (c - 1.0) * share;
            let color = [mix(accent[0]), mix(accent[1]), mix(accent[2]), faint + (1.0 - faint) * share];
            draw::fill(&mut out.as_mut(), rect, dot * z * s / 2.0, color);
        }
        Some(out)
    }

    /// [`Self::picture`] as `wl_shm` wants it, painted only when it changes.
    pub fn face(&mut self, geo: Geometry, look: Look, scale: u32, accent: [f32; 3]) -> Option<&Pixmap> {
        // Only the sizes matter, not how wide the bar is.
        let sizes = Geometry { apps: 0, pins: 0, room: 0, extra: 0, ..geo };
        let dots = self.shares.iter().zip(&self.list).map(|(&s, d)| (s, d.1)).collect();
        let key = (sizes, look, scale, accent, dots);
        if self.face.as_ref().is_none_or(|(k, _)| *k != key) {
            let mut pixels = self.picture(&look, &geo, scale, accent)?;
            swap_red_blue(pixels.data_mut());
            self.face = Some((key, pixels));
        }
        self.face.as_ref().map(|(_, p)| p)
    }
}

impl Pill {
    /// [`Dots::update`] for this shell's screen.
    pub(crate) fn dots_update(&mut self) -> bool {
        let screen = self.screen();
        let rect = screen.as_ref().and_then(|i| i.logical_position.zip(i.logical_size));
        self.windows.screen = rect.map(|((x, y), (w, h))| [x, y, w, h]);
        self.dots.update(&self.windows, screen.as_ref().and_then(|i| i.name.as_deref()), self.config.on(crate::config::Key::DesktopsPill))
    }

    /// The desktops, or what is on them, may be others.
    pub(crate) fn desktops_changed(&mut self) {
        let width = self.dots.width;
        if !self.dots_update() {
            return;
        }
        if self.dots.width != width {
            self.refit();
        }
        self.redraw();
    }

    fn desktops_go(&mut self, i: usize) {
        let output = self.screen().and_then(|s| s.name);
        if let Some((id, _)) = self.dots.list.get(i) {
            self.windows.activate_desktop(id, output.as_deref());
            self.dots.asked = Some(i).filter(|&i| i != self.dots.current);
        }
    }

    /// The left button came up over `dot`.
    pub(crate) fn desktops_click(&mut self, dot: Option<usize>) {
        if let Some(i) = self.dots.pressed.take().filter(|&p| dot == Some(p)) {
            self.desktops_go(i);
        }
    }

    pub(crate) fn desktops_wheel(&mut self, horizontal: AxisScroll, vertical: AxisScroll) {
        let scroll = if vertical.absolute.abs() >= horizontal.absolute.abs() && (vertical.absolute != 0.0 || vertical.value120 != 0) { vertical } else { horizontal };
        let by = notches(&mut self.dots.wheel, scroll.value120, scroll.absolute);
        let from = self.dots.asked.unwrap_or(self.dots.current);
        // No wrapping: the ends stop.
        let to = from.saturating_add_signed(by).min(self.dots.list.len().saturating_sub(1));
        if to != from {
            self.desktops_go(to);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn dots(n: usize, current: usize, occupied: &[usize]) -> Dots {
        let mut dots = Dots::default();
        let list = (0..n).map(|i| (i.to_string(), occupied.contains(&i))).collect();
        dots.set(list, Some(&current.to_string()), true);
        dots
    }

    #[test]
    fn there_is_no_pill_for_one_desktop_none_known_or_switched_off() {
        assert_eq!(dots(0, 0, &[]).width, 0.0);
        assert_eq!(dots(1, 0, &[]).width, 0.0);
        let two = vec![("a".to_string(), false), ("b".to_string(), false)];
        let mut d = Dots::default();
        assert!(!d.set(two.clone(), None, true) || d.width == 0.0, "no current yet");
        d.set(two.clone(), Some("a"), false);
        assert_eq!(d.width, 0.0);
        d.set(two.clone(), Some("a"), true);
        assert_eq!(d.width, 68.0);
        assert!(!d.set(two.clone(), Some("a"), true), "nothing new");
        d.set(two, None, true);
        assert_eq!(d.width, 68.0, "stays while the current one is being replaced");
    }

    #[test]
    fn many_desktops_do_not_widen_the_pill_for_ever() {
        assert_eq!(dots(12, 0, &[]).width, dots(25, 0, &[]).width);
        assert!(dots(12, 0, &[]).width > dots(5, 0, &[]).width);
    }

    #[test]
    fn every_part_of_the_pill_belongs_to_a_dot() {
        let d = dots(3, 1, &[]);
        // 10 | 17 | 31 | 17 | 10
        for (x, i) in [(0.0, 0), (26.9, 0), (27.1, 1), (57.9, 1), (58.1, 2), (84.9, 2)] {
            assert_eq!(d.at(x, 1.0), Some(i), "{x}");
            assert_eq!(d.at(x * 2.0, 2.0), Some(i), "{x} zoomed");
        }
        assert_eq!(d.width, 85.0);
    }

    #[test]
    fn the_long_dot_moves_over_and_the_length_stays() {
        let mut d = dots(4, 0, &[]);
        assert!(d.settled());
        d.set(d.list.clone(), Some("2"), true);
        assert!(!d.settled());
        d.step(0.016, true);
        assert!(d.shares[0] < 1.0 && d.shares[2] > 0.0);
        assert!((d.shares.iter().sum::<f32>() - 1.0).abs() < 1e-4);
        d.step(0.016, false);
        assert!(d.settled(), "with animations off it is there at once");
        // A desktop added at the end does not move the long dot.
        let mut list = d.list.clone();
        list.push(("4".into(), false));
        d.set(list, Some("2"), true);
        assert_eq!(d.shares, [0.0, 0.0, 1.0, 0.0, 0.0]);
    }

    #[test]
    fn a_notch_is_one_desktop_and_a_swipe_adds_up() {
        let mut wheel = 0.0;
        assert_eq!(notches(&mut wheel, 120, 15.0), 1);
        assert_eq!(notches(&mut wheel, -120, -15.0), -1);
        assert_eq!([notches(&mut wheel, 30, 3.75), notches(&mut wheel, 90, 11.25)], [0, 1], "a fine wheel");
        let steps: isize = (0..16).map(|_| notches(&mut wheel, 0, 10.0)).sum();
        assert_eq!(steps, 2, "160 pixels of touchpad");
    }

    #[test]
    #[ignore = "writes a picture of the pill to look at; run with SHEET=path"]
    fn sheet() {
        let Ok(path) = std::env::var("SHEET") else { return };
        let look = Look { top: [0.09, 0.09, 0.14], bottom: [0.06, 0.06, 0.10], opacity: 0.9, border: 1.0, shadow: 1.0, gloss: 1.0, blur: true };
        let sizes = Geometry::new(3.0, 1, &Config::default());
        let mut out = Pixmap::new(900, 700).unwrap();
        out.fill(resvg::tiny_skia::Color::from_rgba8(90, 100, 120, 255));
        for (row, d) in [dots(2, 0, &[0]), dots(5, 1, &[0, 1, 3]), dots(20, 7, &[0, 7, 8])].iter().enumerate() {
            let geo = sizes.dotted(d.width).side(true);
            let pill = d.picture(&look, &geo, 1, [0.35, 0.65, 1.0]).unwrap();
            out.draw_pixmap(20, 20 + row as i32 * 200, pill.as_ref(), &Default::default(), Default::default(), None);
        }
        out.save_png(path).unwrap();
    }
}

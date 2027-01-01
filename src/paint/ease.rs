//! What moves in the menus: values that ease by id, and the picture of a panel that is made of
//! them, which repaints only what changed, glides its list, fades at the list's edges, grows its
//! small menus and cross-fades its pages. Nothing moves with animations off. No Wayland.
use crate::paint::draw;
use crate::paint::ui::{self, Brush, El, Lit};
use resvg::tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform};
use std::cell::{Cell, RefCell};
use std::fmt::Write as _;
use std::hash::{DefaultHasher, Hasher};
use std::time::{Duration, Instant};

const HOVER: Duration = Duration::from_millis(120);
pub const SWITCH: Duration = Duration::from_millis(160);
const GLIDE: Duration = Duration::from_millis(180);
const PAGE: Duration = Duration::from_millis(180);
/// Changed search results.
const FADE: Duration = Duration::from_millis(90);
const GROW: Duration = Duration::from_millis(140);
const SHRINK: Duration = Duration::from_millis(90);
/// Wheel travel below this is a touchpad's, which is followed directly; a notch is 15.
pub const NOTCH: f32 = 10.0;

#[derive(Clone, Copy)]
struct Tween {
    from: f32,
    to: f32,
    start: Instant,
    takes: Duration,
}

impl Tween {
    fn at(&self, now: Instant) -> f32 {
        let gone = now.saturating_duration_since(self.start);
        if gone >= self.takes {
            return self.to;
        }
        let left = 1.0 - gone.as_secs_f32() / self.takes.as_secs_f32();
        self.from + (self.to - self.from) * (1.0 - left * left * left)
    }

    fn moving(&self, now: Instant) -> bool {
        self.from != self.to && now.saturating_duration_since(self.start) < self.takes
    }
}

/// Values on their way, by what they are of. The time is told from outside.
pub struct Eases<K> {
    pub animate: bool,
    now: Cell<Instant>,
    all: RefCell<Vec<(K, Tween)>>,
}

impl<K: Copy + PartialEq> Eases<K> {
    pub fn new() -> Eases<K> {
        Eases { animate: false, now: Cell::new(Instant::now()), all: RefCell::new(Vec::new()) }
    }

    /// The time of what is asked from now on.
    pub fn tick(&self, now: Instant) {
        self.now.set(now);
    }

    /// The value of `key` on its way to `target`; one seen for the first time starts at `first`.
    /// Another target sets off from where the value is.
    pub fn from(&self, key: K, first: f32, target: f32, takes: Duration) -> f32 {
        let now = self.now.get();
        let takes = if self.animate { takes } else { Duration::ZERO };
        let mut all = self.all.borrow_mut();
        let i = all.iter().position(|e| e.0 == key).unwrap_or_else(|| {
            all.push((key, Tween { from: first, to: first, start: now, takes }));
            all.len() - 1
        });
        let tween = &mut all[i].1;
        if tween.to != target {
            *tween = Tween { from: tween.at(now), to: target, start: now, takes };
        }
        if !self.animate {
            tween.from = target;
        }
        tween.at(now)
    }

    /// As `from`, with no movement at first sight.
    pub fn toward(&self, key: K, target: f32, takes: Duration) -> f32 {
        self.from(key, target, target, takes)
    }

    /// Put a value somewhere at once.
    pub fn set(&self, key: K, value: f32) {
        let tween = Tween { from: value, to: value, start: self.now.get(), takes: Duration::ZERO };
        let mut all = self.all.borrow_mut();
        match all.iter_mut().find(|e| e.0 == key) {
            Some(e) => e.1 = tween,
            None => all.push((key, tween)),
        }
    }

    /// A highlight: in and out, 0 to 1.
    pub fn fade(&self, key: K, on: bool) -> f32 {
        if !on && !self.all.borrow().iter().any(|e| e.0 == key) {
            return 0.0;
        }
        self.from(key, 0.0, if on { 1.0 } else { 0.0 }, HOVER)
    }

    pub fn moving(&self) -> bool {
        let now = self.now.get();
        self.all.borrow().iter().any(|e| e.1.moving(now))
    }

    pub fn keep(&self, keep: impl Fn(K) -> bool) {
        self.all.borrow_mut().retain(|e| keep(e.0));
    }
}

/// What can move in a panel.
#[derive(Clone, Copy, PartialEq)]
pub enum Move<I> {
    Hover(I),
    Press(I),
    Focus(I),
    /// A switch, a tint or a slider.
    Value(I),
    Scroll,
    Change,
    Popup,
}

/// Height of the pieces a long list is painted in as they come into view, in pixels.
const STRIP: u32 = 96;

/// The picture of a list of elements, kept and repainted where they changed.
#[derive(Default)]
struct Sheet {
    pixels: Option<Pixmap>,
    /// Where each element was and what it looked like.
    shown: Vec<([i32; 4], u64)>,
    /// Which strips have been painted.
    painted: Vec<bool>,
}

/// All that shows of an element, to notice a change.
fn look<I: Copy + PartialEq>(el: &El<I>, lit: Lit, brush: &Brush<I>) -> u64 {
    struct Hashing(DefaultHasher);
    impl std::fmt::Write for Hashing {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            self.0.write(s.as_bytes());
            Ok(())
        }
    }
    let mut hash = Hashing(DefaultHasher::new());
    let h = &mut hash.0;
    let numbers = |h: &mut DefaultHasher, v: &[f32]| v.iter().for_each(|v| h.write_u32(v.to_bits()));
    numbers(h, &el.rect);
    numbers(h, &[el.radius, lit.fill, lit.ring, lit.knob, el.slider.unwrap_or(-1.0)]);
    numbers(h, &brush.accent);
    for color in [el.fill, el.ring] {
        numbers(h, &color.unwrap_or([-1.0; 4]));
    }
    if let Some(l) = &el.label {
        h.write(l.text.as_bytes());
        numbers(h, &[l.size]);
        numbers(h, &l.color);
        h.write_u8(u8::from(l.bold) + 2 * l.align as u8);
    }
    h.write_usize(el.image.as_ref().map_or(0, |i| std::sync::Arc::as_ptr(i) as usize));
    h.write_u8(u8::from(el.slim) + 2 * u8::from(el.id.is_some() && el.id == brush.focus));
    if let Some(f) = &el.field {
        h.write(f.value.text.as_bytes());
        h.write(f.placeholder.as_bytes());
        h.write_usize(f.value.caret);
        let (a, b) = f.value.selection().unwrap_or_default();
        h.write_usize(a);
        h.write_usize(b);
        h.write_u8(u8::from(f.mask));
        numbers(h, &[f.size]);
    }
    if let Some((icon, size, color)) = el.icon {
        numbers(h, &[size]);
        numbers(h, &color);
        let _ = write!(hash, "{icon:?}");
    }
    hash.0.finish()
}

fn overlap(a: [i32; 4], b: [i32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

impl Sheet {
    /// Bring the rows `window` of a picture `size` logical pixels large up to date. `origin` is
    /// where its top left is in the pixels of the elements.
    fn update<I: Copy + PartialEq>(&mut self, elements: &[El<I>], (width, height): (f32, f32), origin: (i32, i32), brush: &Brush<I>, lit: &dyn Fn(&El<I>) -> Lit, window: (i32, i32)) -> Option<&Pixmap> {
        let s = brush.scale as f32;
        let (w, h) = ((width * s).ceil().max(1.0) as u32, (height * s).ceil().max(1.0) as u32);
        let pad = (3.0_f32 * brush.zoom * s).ceil() as i32;
        // Boxes as left, top, right, bottom in the pixels of the picture.
        let now: Vec<([i32; 4], u64)> = elements
            .iter()
            .map(|el| {
                let [x, y, ew, eh] = el.rect.map(|v| v * s);
                let at = [x.floor() as i32 - pad - origin.0, y.floor() as i32 - pad - origin.1, (x + ew).ceil() as i32 + pad - origin.0, (y + eh).ceil() as i32 + pad - origin.1];
                (at, look(el, lit(el), brush))
            })
            .collect();
        let mut dirty: Vec<[i32; 4]> = Vec::new();
        if self.pixels.as_ref().is_none_or(|p| (p.width(), p.height()) != (w, h)) {
            self.pixels = Some(Pixmap::new(w, h)?);
            self.painted = vec![false; h.div_ceil(STRIP) as usize];
        } else {
            for i in 0..now.len().max(self.shown.len()) {
                let (old, new) = (self.shown.get(i), now.get(i));
                if old != new {
                    dirty.extend(old.into_iter().chain(new).map(|e| e.0));
                }
            }
        }
        self.shown = now;
        // Those that touch are painted in one go.
        let mut merged: Vec<[i32; 4]> = Vec::new();
        for mut r in dirty {
            while let Some(i) = merged.iter().position(|&m| overlap(m, r)) {
                let m = merged.swap_remove(i);
                r = [r[0].min(m[0]), r[1].min(m[1]), r[2].max(m[2]), r[3].max(m[3])];
            }
            merged.push(r);
        }
        let area: i64 = merged.iter().map(|r| i64::from(r[2] - r[0]) * i64::from(r[3] - r[1])).sum();
        // With much of it changed, once over is cheaper.
        if area * 2 > i64::from(w) * i64::from(h) {
            self.painted.fill(false);
            merged.clear();
        }
        let strips = (window.0.max(0) as u32 / STRIP) as usize..(window.1.max(0) as u32).div_ceil(STRIP) as usize;
        let strips = strips.start.min(self.painted.len())..strips.end.min(self.painted.len());
        let missing: Vec<usize> = strips.clone().filter(|&i| !self.painted[i]).collect();
        if let (Some(&first), Some(&last)) = (missing.first(), missing.last()) {
            merged.push([0, (first as u32 * STRIP) as i32, w as i32, ((last as u32 + 1) * STRIP) as i32]);
            self.painted[first..=last].fill(true);
        }
        for r in merged {
            self.repaint(elements, r, origin, brush, lit)?;
        }
        self.pixels.as_ref()
    }

    fn repaint<I: Copy + PartialEq>(&mut self, elements: &[El<I>], r: [i32; 4], origin: (i32, i32), brush: &Brush<I>, lit: &dyn Fn(&El<I>) -> Lit) -> Option<()> {
        let out = self.pixels.as_mut()?;
        let (w, h) = (out.width() as i32, out.height() as i32);
        let [x0, y0, x1, y1] = [r[0].max(0), r[1].max(0), r[2].min(w), r[3].min(h)];
        if x1 <= x0 || y1 <= y0 {
            return Some(());
        }
        let touching = elements.iter().zip(&self.shown).filter(|(_, shown)| overlap(shown.0, [x0, y0, x1, y1])).map(|(el, _)| el);
        let s = brush.scale as f32;
        let part = ui::paint_lit(touching, ((x1 - x0) as f32 / s, (y1 - y0) as f32 / s), (origin.0 + x0, origin.1 + y0), brush, lit)?;
        let wide = (x1 - x0) as usize * 4;
        for (row, from) in part.data().chunks_exact(part.width() as usize * 4).take((y1 - y0) as usize).enumerate() {
            let at = ((y0 as usize + row) * w as usize + x0 as usize) * 4;
            out.data_mut()[at..at + wide].copy_from_slice(&from[..wide]);
        }
        Some(())
    }
}

/// What a panel shows, in logical pixels, all of it in its final place.
pub struct Scene<'a, I> {
    pub size: (f32, f32),
    pub fixed: &'a [El<I>],
    /// The part that scrolls, from its own top, how tall it is, where on the panel it shows and
    /// how far it is scrolled.
    pub list: &'a [El<I>],
    pub tall: f32,
    pub view: [f32; 4],
    pub scroll: f32,
    /// The small menu over it, the plate first, and the point it grows from.
    pub over: &'a [El<I>],
    pub anchor: (f32, f32),
    /// Which page this is and how deep, to cross-fade and slide between them.
    pub page: (u64, usize),
    /// What is below this height fades when it changes, as search results do.
    pub results: u64,
    pub below: f32,
}

/// A small menu's picture, where it is and what it grew from, in pixels.
struct Popup {
    pixels: Pixmap,
    at: (f32, f32),
    anchor: (f32, f32),
    /// Its corners, for the shadow.
    radius: f32,
}

/// The picture on the way out.
struct Change {
    old: Pixmap,
    /// Where the travel goes: 1 deeper, -1 back, 0 only a fade.
    way: f32,
    /// Rows above this are the new picture at once.
    below: usize,
    takes: Duration,
}

/// The picture of a panel, made anew for each frame from what it keeps.
pub struct Stage<I> {
    pub eases: Eases<Move<I>>,
    fixed: Sheet,
    list: Sheet,
    over: Sheet,
    popup: Option<Popup>,
    change: Option<Change>,
    last: Option<Pixmap>,
    /// The next scroll is taken at once.
    direct: bool,
    page: (u64, usize),
    results: u64,
}

impl<I: Copy + PartialEq> Stage<I> {
    pub fn new() -> Stage<I> {
        Stage { eases: Eases::new(), fixed: Sheet::default(), list: Sheet::default(), over: Sheet::default(), popup: None, change: None, last: None, direct: false, page: (0, 0), results: 0 }
    }

    /// Whether the next frame looks different by itself.
    pub fn moving(&self) -> bool {
        self.eases.moving()
    }

    /// The next scroll is followed, not glided to: a touchpad's.
    pub fn follow(&mut self) {
        self.direct = true;
    }

    pub fn compose(&mut self, scene: &Scene<I>, brush: &Brush<I>, hover: Option<I>, pressed: Option<I>, ring: Option<I>) -> Option<Pixmap> {
        let s = brush.scale as f32;
        let turned = self.last.is_some() && scene.page != self.page;
        let renewed = self.last.is_some() && !turned && scene.results != self.results;
        if turned {
            // Nothing carries over to another page.
            self.eases.keep(|k| matches!(k, Move::Popup));
        }
        let eases = &self.eases;
        let lit = |el: &El<I>| match el.id {
            Some(id) => {
                let over = eases.fade(Move::Hover(id), hover == Some(id));
                let down = eases.fade(Move::Press(id), pressed == Some(id) && hover == Some(id));
                Lit { fill: 0.09 * over + 0.05 * down, ring: eases.fade(Move::Focus(id), ring == Some(id)), knob: over }
            }
            None => Lit::default(),
        };
        let (_, height) = scene.size;
        let whole = (0, (height * s).ceil() as i32);
        let mut out = self.fixed.update(scene.fixed, scene.size, (0, 0), brush, &lit, whole)?.clone();

        let [vx, vy, vw, vh] = scene.view.map(|v| (v * s).round());
        if vw >= 1.0 && vh >= 1.0 && !scene.list.is_empty() {
            let to = (scene.scroll * s).round();
            if std::mem::take(&mut self.direct) {
                eases.set(Move::Scroll, to);
            }
            let at = eases.toward(Move::Scroll, to, GLIDE).round();
            let tall = (scene.tall * s).ceil().max(vh);
            let window = (at as i32, (at + vh) as i32);
            let list = self.list.update(scene.list, (scene.view[2], tall / s), (0, 0), brush, &lit, window)?;
            let fade = (14.0_f32 * brush.zoom * s).round();
            let edges = (if at > 0.5 { fade } else { 0.0 }, if at + vh + 1.5 < tall { fade } else { 0.0 });
            blit(&mut out, list, at as i32, [vx as i32, vy as i32, vw as i32, vh as i32], edges);
        }

        if let Some(plate) = scene.over.first() {
            let [x, y, w, h] = plate.rect.map(|v| v * s);
            let at = (x.floor(), y.floor());
            if self.popup.as_ref().is_none_or(|p| p.at != at) {
                eases.set(Move::Popup, 0.0);
                self.over = Sheet::default();
            }
            let size = ((w + x.fract()).ceil() / s, (h + y.fract()).ceil() / s);
            let pixels = self.over.update(scene.over, size, (at.0 as i32, at.1 as i32), brush, &lit, (0, i32::MAX))?.clone();
            self.popup = Some(Popup { pixels, at, anchor: (scene.anchor.0 * s, scene.anchor.1 * s), radius: plate.radius * s });
        }
        if let Some(popup) = &self.popup {
            let shown = !scene.over.is_empty();
            let t = eases.toward(Move::Popup, if shown { 1.0 } else { 0.0 }, if shown { GROW } else { SHRINK });
            if !shown && t <= 0.0 {
                (self.popup, self.over) = (None, Sheet::default());
            } else {
                let k = 0.9 + 0.1 * t;
                let (ax, ay) = popup.anchor;
                let paint = PixmapPaint { opacity: t, quality: FilterQuality::Bilinear, ..Default::default() };
                let grown = Transform::from_row(k, 0.0, 0.0, k, ax + (popup.at.0 - ax) * k, ay + (popup.at.1 - ay) * k);
                // A soft shadow under it: wider and fainter rounds, a little lower.
                let unit = brush.zoom * s;
                let [x, y, w, h] = [grown.tx, grown.ty, popup.pixels.width() as f32 * k, popup.pixels.height() as f32 * k];
                for (reach, alpha) in [(1.5, 0.16), (4.0, 0.09), (7.0, 0.05)] {
                    let g = reach * unit;
                    draw::fill(&mut out.as_mut(), [x - g, y - g + 3.0 * unit, w + g * 2.0, h + g * 2.0], popup.radius + g, [0.0, 0.0, 0.0, alpha * t]);
                }
                out.draw_pixmap(0, 0, popup.pixels.as_ref(), &paint, grown, None);
            }
        }

        if turned || renewed {
            // Interrupted or not, what is on screen is where it starts from.
            let way = if turned { (scene.page.1 as f32 - self.page.1 as f32).signum() * f32::from(scene.page.1 != self.page.1) } else { 0.0 };
            let below = if turned { 0 } else { (scene.below * s) as usize };
            self.change = self.last.take().filter(|_| eases.animate).map(|old| Change { old, way, below, takes: if turned { PAGE } else { FADE } });
            eases.set(Move::Change, 0.0);
        }
        (self.page, self.results) = (scene.page, scene.results);
        if let Some(change) = &self.change {
            let t = eases.toward(Move::Change, 1.0, change.takes);
            if t >= 1.0 {
                self.change = None;
            } else if t <= 0.0 {
                // The first frame paints the new one and still shows the old.
                out = change.old.clone();
            } else {
                let travel = change.way * 28.0 * brush.zoom * s;
                out = mix(&change.old, &out, t, (-travel * t) as i32, (travel * (1.0 - t)) as i32, change.below)?;
            }
        }
        self.last = eases.animate.then(|| out.clone());
        Some(out)
    }
}

/// Copy `src` from its row `from` on into `[x, y, w, h]` of `out`, source over, its rows near the
/// top and the bottom thinned over `edges` pixels.
fn blit(out: &mut Pixmap, src: &Pixmap, from: i32, [x, y, w, h]: [i32; 4], (top, bottom): (f32, f32)) {
    let (width, height) = (out.width() as i32, out.height() as i32);
    let wide = w.min(src.width() as i32).min(width - x).max(0) as usize * 4;
    let data = out.data_mut();
    for row in 0..h {
        let (to, of) = (y + row, from + row);
        if to < 0 || to >= height || of < 0 || of >= src.height() as i32 {
            continue;
        }
        let near = |edge: f32, away: i32| if edge > 0.0 { ((away as f32 + 0.5) / edge).min(1.0) } else { 1.0 };
        let alpha = (near(top, row) * near(bottom, h - 1 - row) * 256.0) as u32;
        let start = (to * width + x) as usize * 4;
        let line = &src.data()[of as usize * src.width() as usize * 4..][..wide];
        // Sixteen empty pixels are passed over at once.
        let runs = data[start..start + wide].chunks_mut(64).zip(line.chunks(64)).filter(|(_, f)| f != &&[0; 64][..f.len()]);
        for (t, f) in runs.flat_map(|(t, f)| t.as_chunks_mut::<4>().0.iter_mut().zip(f.as_chunks::<4>().0)) {
            if f[3] == 0 {
                continue;
            }
            let keep = 255 - ((u32::from(f[3]) * alpha) >> 8);
            for (t, &f) in t.iter_mut().zip(f) {
                *t = (((u32::from(f) * alpha) >> 8) + (u32::from(*t) * keep + 127) / 255).min(255) as u8;
            }
        }
    }
}

/// `old` turning into `new`, each moved across by some pixels; as large as the larger.
fn mix(old: &Pixmap, new: &Pixmap, t: f32, old_by: i32, new_by: i32, below: usize) -> Option<Pixmap> {
    let (w, h) = (old.width().max(new.width()), old.height().max(new.height()));
    let mut out = Pixmap::new(w, h)?;
    let t = (t.clamp(0.0, 1.0) * 256.0) as u16;
    let wide = w as usize * 4;
    for (y, row) in out.data_mut().chunks_exact_mut(wide).enumerate() {
        let parts = if y < below { [(new, 0, 256), (old, 0, 0)] } else { [(new, new_by, t), (old, old_by, 256 - t)] };
        // Where nothing changes and nothing moves there is nothing to work out.
        let of = |p: &'_ Pixmap| (y < p.height() as usize && p.width() == w).then(|| y * wide..(y + 1) * wide);
        if old_by == 0
            && new_by == 0
            && let (Some(a), Some(b)) = (of(old), of(new))
            && old.data()[a] == new.data()[b.clone()]
        {
            row.copy_from_slice(&new.data()[b]);
            continue;
        }
        for (src, by, share) in parts {
            if share == 0 || y >= src.height() as usize {
                continue;
            }
            // A picture of another width stays in the middle.
            let by = by + (w as i32 - src.width() as i32) / 2;
            let (left, right) = (by.max(0), (by + src.width() as i32).min(w as i32));
            if right <= left {
                continue;
            }
            let n = (right - left) as usize * 4;
            let from = &src.data()[(y * src.width() as usize + (left - by) as usize) * 4..][..n];
            for (to, &f) in row[left as usize * 4..][..n].iter_mut().zip(from) {
                *to = to.saturating_add(((u16::from(f) * share) >> 8) as u8);
            }
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paint::ui::white;

    fn eases() -> (Eases<u8>, impl Fn(u64) -> Instant) {
        let mut eases = Eases::new();
        eases.animate = true;
        let start = Instant::now();
        eases.tick(start);
        (eases, move |ms| start + Duration::from_millis(ms))
    }

    #[test]
    fn a_value_ends_exactly_and_turns_round_from_where_it_is() {
        let (e, at) = eases();
        assert_eq!(e.toward(1, 0.3, SWITCH), 0.3, "nothing moves at first sight");
        assert!(!e.moving());
        assert_eq!(e.toward(1, 1.0, SWITCH), 0.3);
        assert!(e.moving());
        e.tick(at(80));
        let half = e.toward(1, 1.0, SWITCH);
        assert!(half > 0.65 && half < 1.0, "{half}");
        assert_eq!(e.toward(1, 0.0, SWITCH), half, "interrupted, no jump");
        e.tick(at(240));
        assert_eq!(e.toward(1, 0.0, SWITCH), 0.0);
        assert!(!e.moving(), "no frame is asked for at rest");
        assert_eq!(e.fade(2, false), 0.0);
        assert_eq!(e.fade(2, true), 0.0);
        e.tick(at(400));
        assert_eq!(e.fade(2, true), 1.0);
        assert!(!e.moving());
    }

    #[test]
    fn with_animations_off_everything_is_there_at_once() {
        let e = Eases::<u8>::new();
        e.toward(1, 0.0, SWITCH);
        assert_eq!(e.toward(1, 1.0, SWITCH), 1.0);
        assert_eq!(e.fade(2, true), 1.0);
        assert!(!e.moving());
    }

    fn row(y: f32, id: u8) -> El<u8> {
        El { rect: [0.0, y, 40.0, 20.0], fill: Some(white(0.5)), id: Some(id), ..Default::default() }
    }

    fn brush(font: &crate::paint::text::Font) -> Brush<'_, u8> {
        Brush { regular: font, bold: font, accent: [0.5; 3], zoom: 1.0, scale: 1, hover: None, focus: None }
    }

    #[test]
    fn a_sheet_repainted_in_parts_is_the_one_painted_at_once() {
        let Some(font) = crate::paint::text::Font::load("sans") else { return };
        let brush = brush(&font);
        let lit = |_: &El<u8>| Lit::default();
        let mut list: Vec<El<u8>> = (0..30).map(|i| row(i as f32 * 24.0, i)).collect();
        let mut kept = Sheet::default();
        kept.update(&list, (40.0, 720.0), (0, 0), &brush, &lit, (0, 100)).unwrap();
        assert_eq!(kept.painted.iter().filter(|p| **p).count(), 2, "only what is in view");
        list[1].fill = Some(white(1.0));
        list[2].rect[1] += 3.0;
        let part = kept.update(&list, (40.0, 720.0), (0, 0), &brush, &lit, (0, 720)).unwrap().clone();
        let mut fresh = Sheet::default();
        assert!(fresh.update(&list, (40.0, 720.0), (0, 0), &brush, &lit, (0, 720)).unwrap().data() == part.data());
    }

    #[test]
    fn a_stage_glides_fades_and_comes_to_rest() {
        let Some(font) = crate::paint::text::Font::load("sans") else { return };
        let brush = brush(&font);
        let list: Vec<El<u8>> = (0..30).map(|i| row(i as f32 * 24.0, i)).collect();
        let mut stage = Stage::new();
        stage.eases.animate = true;
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut scene = Scene { size: (40.0, 100.0), fixed: &[], list: &list, tall: 720.0, view: [0.0, 0.0, 40.0, 100.0], scroll: 0.0, over: &[], anchor: (0.0, 0.0), page: (1, 0), results: 0, below: 0.0 };
        let draw = |stage: &mut Stage<u8>, scene: &Scene<u8>, ms| {
            stage.eases.tick(at(ms));
            stage.compose(scene, &brush, None, None, None).unwrap()
        };
        let top = draw(&mut stage, &scene, 0);
        assert!(!stage.moving());
        // The bottom edge thins out while there is more below, and the top does not.
        let alpha = |p: &Pixmap, y: usize| p.data()[(y * 40 + 20) * 4 + 3];
        assert!(alpha(&top, 99) < alpha(&top, 2));
        scene.scroll = 620.0;
        draw(&mut stage, &scene, 10);
        assert!(stage.moving());
        let end = draw(&mut stage, &scene, 500);
        assert!(!stage.moving());
        assert_eq!(alpha(&end, 95), alpha(&end, 80), "at the end the bottom is whole");
        scene.page = (2, 1);
        draw(&mut stage, &scene, 600);
        assert!(stage.moving(), "the page changes over");
        draw(&mut stage, &scene, 900);
        assert!(!stage.moving() && stage.change.is_none());
    }
}

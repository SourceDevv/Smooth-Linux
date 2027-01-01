//! Th elements panels are made of. Each panel builds a list from its state, and both painting and
//! hit testing walk it. Ids are the panel's own. No Wayland.
use crate::paint::draw;
use crate::panels::edit::Field;
use crate::panels::preview::ellipsize;
use crate::paint::text::Font;
use resvg::tiny_skia::{BlendMode, FillRule, FilterQuality, LineCap, LineJoin, Paint, PathBuilder, Pixmap, PixmapPaint, Stroke, Transform};
use std::borrow::Cow;
use std::sync::Arc;

// The text sizes of every surface, in the pill's zoom; one with its own zoom divides by it.
/// A panel's title.
pub const HEAD: f32 = 12.5;
/// Bold titles and all normal text.
pub const TEXT: f32 = 10.0;
/// Second lines, times, section headings, hints and captions.
pub const SMALL: f32 = 8.6;

// What every dropdown is made of, as Windows 11 has them, in the same units.
pub const MENU_TEXT: f32 = SMALL;
pub const MENU_ROW: f32 = 24.0;
/// Between the edge of the menu and the highlight under the pointer.
pub const MENU_PAD: f32 = 4.0;
/// The room a separator takes, its line in the middle.
pub const MENU_SEPARATOR: f32 = 7.0;
pub const MENU_RADIUS: f32 = 8.0;
pub const MENU_HOVER_RADIUS: f32 = 4.0;

/// The shell's own icons.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Icon {
    Check,
    Cross,
    Left,
    Right,
    Down,
    Up,
    /// An arrow up, to send.
    Send,
    Play,
    Pause,
    Previous,
    Next,
    Note,
    Plus,
    Search,
    Settings,
    Lock,
    Power,
    /// Bars of signal, 0 to 3; the missing ones are faint.
    Wifi(u8),
    WifiOff,
    /// Waves, 0 to 3; the missing ones are faint.
    Volume(u8),
    VolumeMuted,
    Mic,
    MicMuted,
    /// Brightness.
    Sun,
    /// Night light.
    Moon,
    /// Charge from 0.0 to 1.0.
    Battery { level: f32, charging: bool },
    /// A gauge, for performance.
    Speed,
    Leaf,
    Headphones,
    Speaker,
    /// A mouse, for what is typed or pointed with.
    Mouse,
    Screen,
    Back,
    Bluetooth,
    BluetoothOff,
    /// A cable.
    Wired,
    File,
    Pin,
    Eye,
    EyeOff,
    Logout,
    Restart,
    Sleep,
    Info,
    Phone,
    /// A USB stick.
    Usb,
    Eject,
    Camera,
    /// A processor.
    Cpu,
    /// A graphics card.
    Gpu,
    Keyboard,
    Cloud,
    Rain,
    Snow,
    Storm,
    Fog,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Align {
    Left,
    Centre,
    Right,
}

#[derive(Clone)]
pub struct Label {
    pub text: String,
    pub size: f32,
    pub bold: bool,
    pub align: Align,
    pub color: [f32; 4],
}

/// What a text field shows. Its text scrolls to keep the caret in view.
#[derive(Clone)]
pub struct TextBox {
    pub value: Field,
    pub placeholder: Cow<'static, str>,
    /// Before the text.
    pub icon: Option<Icon>,
    /// Text size in logical pixels; 12 per unit of zoom is the time panel's, and the rest follows.
    pub size: f32,
    /// Shown as dots, for passwords.
    pub mask: bool,
}

impl TextBox {
    /// The text as shown, up to byte `end` of the real one.
    fn shown(&self, end: usize) -> String {
        let text = &self.value.text[..end];
        if self.mask { "•".repeat(text.chars().count()) } else { text.to_string() }
    }

    /// The left edge of the text and the part of it scrolled out of view, in a box at `rect`
    /// with `size` and `unit` (one logical pixel at zoom 1) in the same pixels as it.
    fn text_at(&self, [x, _, w, _]: [f32; 4], font: &Font, size: f32, unit: f32) -> (f32, f32) {
        let icon = if self.icon.is_some() { 18.0 * unit } else { 0.0 };
        let room = w - 24.0 * unit - icon;
        let caret = font.width(&self.shown(self.value.caret), size);
        (x + 12.0 * unit + icon, (caret - room).max(0.0))
    }

    /// The caret position nearest to a click at `x`, in a box at `rect`, in logical pixels.
    pub fn caret_at(&self, x: f32, rect: [f32; 4], font: &Font) -> usize {
        let (start, hidden) = self.text_at(rect, font, self.size, self.size / 12.0);
        let ends = self.value.text.char_indices().map(|(i, c)| i + c.len_utf8());
        let away = |i: usize| (start + font.width(&self.shown(i), self.size) - hidden - x).abs();
        std::iter::once(0).chain(ends).min_by(|&a, &b| away(a).total_cmp(&away(b))).unwrap_or(0)
    }
}

#[derive(Clone)]
pub struct El<I> {
    /// Logical pixels of the content.
    pub rect: [f32; 4],
    pub radius: f32,
    pub fill: Option<[f32; 4]>,
    pub ring: Option<[f32; 4]>,
    pub label: Option<Label>,
    /// The icon, its size and its colour.
    pub icon: Option<(Icon, f32, [f32; 4])>,
    /// A picture stretched over the rect, its corners cut to `radius`.
    pub image: Option<Arc<Pixmap>>,
    /// The picture fills the rect without being stretched, and what sticks out is cut off.
    pub cover: bool,
    /// A slider at this value, 0 to 1: the rect is its track, the icon sits at its left end.
    pub slider: Option<f32>,
    /// A thin track with a knob rather than a thick bar; the rect is what takes the pointer.
    pub slim: bool,
    /// What can be hovered, clicked and focused.
    pub id: Option<I>,
    pub field: Option<TextBox>,
    /// Left out of the Tab order.
    pub skip: bool,
}

impl<I> Default for El<I> {
    fn default() -> El<I> {
        El { rect: [0.0; 4], radius: 0.0, fill: None, ring: None, label: None, icon: None, image: None, cover: false, slider: None, slim: false, id: None, field: None, skip: false }
    }
}

impl<I> El<I> {
    /// The same element with its id as `id` says, for a panel that holds several of one kind.
    pub fn map<J>(self, id: impl FnOnce(I) -> J) -> El<J> {
        let El { rect, radius, fill, ring, label, icon, image, cover, slider, slim, id: old, field, skip } = self;
        El { rect, radius, fill, ring, label, icon, image, cover, slider, slim, id: old.map(id), field, skip }
    }

    pub fn moved(mut self, x: f32, y: f32) -> El<I> {
        self.rect[0] += x;
        self.rect[1] += y;
        self
    }
}

pub const fn white(a: f32) -> [f32; 4] {
    [1.0, 1.0, 1.0, a]
}

pub fn label(text: impl Into<String>, size: f32, bold: bool, align: Align, color: [f32; 4]) -> Option<Label> {
    Some(Label { text: text.into(), size, bold, align, color })
}

/// The value of a slider at `rect` with the pointer at `x`: the middle of its round end follows
/// the pointer.
pub fn slider_value(x: f32, [left, _, w, h]: [f32; 4]) -> f32 {
    ((x - left - h / 2.0) / (w - h).max(1.0)).clamp(0.0, 1.0)
}

/// How wide the filled part of a slider is: a round knob even at 0.
fn filled(value: f32, w: f32, h: f32) -> f32 {
    h + (w - h) * value.clamp(0.0, 1.0)
}

/// What painting a list of elements needs besides the elements.
pub struct Brush<'a, I> {
    pub regular: &'a Font,
    pub bold: &'a Font,
    pub accent: [f32; 3],
    pub zoom: f32,
    pub scale: u32,
    pub hover: Option<I>,
    pub focus: Option<I>,
}

/// How lit an element is: the opacity of the white laid over it, and of the focus ring, and how
/// far a slider under the pointer shows it, 0 to 1.
#[derive(Clone, Copy, Default)]
pub struct Lit {
    pub fill: f32,
    pub ring: f32,
    pub knob: f32,
}

/// Paint the elements into a picture of `size` logical pixels, in RGBA.
pub fn paint<I: Copy + PartialEq>(elements: &[El<I>], size: (f32, f32), brush: &Brush<I>) -> Option<Pixmap> {
    let is = |el: &El<I>, what: Option<I>| el.id.is_some() && el.id == what;
    paint_lit(elements, size, (0, 0), brush, &|el| Lit { fill: if is(el, brush.hover) { 0.09 } else { 0.0 }, ring: if is(el, brush.focus) { 1.0 } else { 0.0 }, knob: 0.0 })
}

/// As `paint`, lit as `lit` says, the picture's top left at `from` in the pixels of the elements.
pub fn paint_lit<'a, I: Copy + PartialEq + 'a>(elements: impl IntoIterator<Item = &'a El<I>>, (width, height): (f32, f32), from: (i32, i32), brush: &Brush<I>, lit: &dyn Fn(&El<I>) -> Lit) -> Option<Pixmap> {
    let s = brush.scale as f32;
    let z = brush.zoom;
    let accent = |a: f32| [brush.accent[0], brush.accent[1], brush.accent[2], a];
    let mut out = Pixmap::new((width * s).ceil() as u32, (height * s).ceil() as u32)?;
    // Entries scrolled out of view are there for the keyboard only.
    for el in elements.into_iter().filter(|e| e.rect[2] > 0.0) {
        let lit = lit(el);
        let [px, py, pw, ph] = el.rect.map(|v| v * s);
        let physical = [px - from.0 as f32, py - from.1 as f32, pw, ph];
        let [x, y, w, h] = physical;
        let radius = el.radius * s;
        if let Some(fill) = el.fill {
            draw::fill(&mut out.as_mut(), physical, radius, fill);
        }
        if let Some(value) = el.slider.filter(|_| el.slim) {
            let track = [x, y + h / 2.0 - 3.0 * z * s, w, 6.0 * z * s];
            let knob = x + h / 2.0 + (w - h) * value.clamp(0.0, 1.0);
            draw::fill(&mut out.as_mut(), track, track[3] / 2.0, white(0.13));
            draw::fill(&mut out.as_mut(), [x, track[1], knob - x, track[3]], track[3] / 2.0, accent(1.0));
            let r = (7.0 + 1.5 * lit.knob) * z * s;
            draw::fill(&mut out.as_mut(), [knob - r, y + h / 2.0 - r, r * 2.0, r * 2.0], r, white(0.95));
        }
        if let Some(value) = el.slider.filter(|_| !el.slim) {
            draw::fill(&mut out.as_mut(), physical, h / 2.0, white(0.13));
            draw::fill(&mut out.as_mut(), [x, y, filled(value, w, h), h], h / 2.0, accent(1.0));
            if lit.knob > 0.0 {
                draw::fill(&mut out.as_mut(), physical, h / 2.0, white(0.06 * lit.knob));
            }
        }
        if lit.fill > 0.0 && el.field.is_none() && el.slider.is_none() {
            draw::fill(&mut out.as_mut(), physical, radius, white(lit.fill));
        }
        if let Some(ring) = el.ring {
            draw::ring(&mut out.as_mut(), physical, radius, z * s * 1.2, ring);
        }
        if let Some(image) = &el.image {
            draw_image(&mut out, image, physical, radius, el.cover);
        }
        if let Some((icon, size, color)) = el.icon {
            // On a slider at its left end, beside a label after the text, alone in the middle.
            let cx = match &el.label {
                _ if el.slider.is_some() => x + h / 2.0,
                Some(l) => x + brush.bold.width(&l.text, l.size * s) + 14.0 * z * s,
                None => x + w / 2.0,
            };
            draw_icon(&mut out, icon, cx, y + h / 2.0, size * s, color);
        }
        if let Some(l) = &el.label {
            let font = if l.bold { brush.bold } else { brush.regular };
            let size = l.size * s;
            let text = ellipsize(font, &l.text, size, w.max(1.0));
            let width = font.width(&text, size);
            let left = match l.align {
                Align::Left => x,
                Align::Centre => x + (w - width) / 2.0,
                Align::Right => x + w - width,
            };
            font.draw(&mut out.as_mut(), &text, left.round(), y + h / 2.0, size, l.color);
        }
        let focused = el.id.is_some() && el.id == brush.focus;
        if let Some(field) = &el.field {
            paint_field(&mut out, field, physical, brush.regular, brush.accent, focused, s);
        }
        // A field left out of the Tab order has the keyboard by itself, and shows no ring.
        if lit.ring > 0.0 && !(el.field.is_some() && el.skip) {
            draw::ring(&mut out.as_mut(), physical, radius, 1.6 * z * s, accent(lit.ring));
        }
    }
    Some(out)
}

fn draw_image(out: &mut Pixmap, image: &Pixmap, [x, y, w, h]: [f32; 4], radius: f32, cover: bool) {
    let paint = PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() };
    let (mut kx, mut ky) = (w / image.width() as f32, h / image.height() as f32);
    if cover {
        (kx, ky) = (kx.max(ky), kx.max(ky));
    }
    // Where the picture starts in the rect: before it when a part of it is cut off.
    let (dx, dy) = ((w - image.width() as f32 * kx) / 2.0, (h - image.height() as f32 * ky) / 2.0);
    if radius <= 0.0 && !cover {
        out.draw_pixmap(0, 0, image.as_ref(), &paint, Transform::from_row(kx, 0.0, 0.0, ky, x, y), None);
        return;
    }
    let size = (w.round() as u32, h.round() as u32);
    let (Some(mut cut), Some(mut cover)) = (Pixmap::new(size.0, size.1), Pixmap::new(size.0, size.1)) else { return };
    cut.draw_pixmap(0, 0, image.as_ref(), &paint, Transform::from_row(kx, 0.0, 0.0, ky, dx, dy), None);
    draw::fill(&mut cover.as_mut(), [0.0, 0.0, w, h], radius, white(1.0));
    let inside = PixmapPaint { blend_mode: BlendMode::DestinationIn, ..Default::default() };
    cut.draw_pixmap(0, 0, cover.as_ref(), &inside, Transform::identity(), None);
    out.draw_pixmap(x.round() as i32, y.round() as i32, cut.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
}

fn paint_field(out: &mut Pixmap, field: &TextBox, rect: [f32; 4], font: &Font, accent: [f32; 3], focused: bool, s: f32) {
    let [x, y, w, h] = rect;
    let size = field.size * s;
    // One logical pixel of the field's design, on the screen.
    let unit = field.size / 12.0 * s;
    if let Some(icon) = field.icon {
        draw_icon(out, icon, x + 16.0 * unit, y + h / 2.0, 11.0 * unit, white(0.55));
    }
    let (start, hidden) = field.text_at(rect, font, size, unit);
    // The text is painted on its own strip, which cuts what does not fit.
    let room = (x + w - 8.0 * unit - start).max(1.0);
    let Some(mut strip) = Pixmap::new(room.ceil() as u32, h.ceil() as u32) else { return };
    let target = &mut strip.as_mut();
    let upto = |i: usize| font.width(&field.shown(i), size) - hidden;
    if let Some((a, b)) = field.value.selection()
        && focused
    {
        draw::fill(target, [upto(a), h / 2.0 - 9.0 * unit, upto(b) - upto(a), 18.0 * unit], 3.0 * s, [accent[0], accent[1], accent[2], 0.5]);
    }
    if field.value.text.is_empty() {
        font.draw(target, &field.placeholder, 0.0, h / 2.0, size, white(0.4));
    } else {
        font.draw(target, &field.shown(field.value.text.len()), -hidden.round(), h / 2.0, size, white(0.95));
    }
    if focused {
        draw::fill(target, [upto(field.value.caret).round(), h / 2.0 - 8.0 * unit, 1.5 * s, 16.0 * unit], 0.0, white(0.9));
    }
    out.draw_pixmap(start.round() as i32, y.round() as i32, strip.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
}

/// What is under a point of the content.
pub fn hit<I: Copy>(elements: &[El<I>], x: f32, y: f32) -> Option<(I, [f32; 4])> {
    elements.iter().rev().find_map(|el| {
        let [ex, ey, w, h] = el.rect;
        el.id.filter(|_| (ex..ex + w).contains(&x) && (ey..ey + h).contains(&y)).map(|id| (id, el.rect))
    })
}

/// Where the focused element is, to scroll it into view.
pub fn focused<I: Copy + PartialEq>(elements: &[El<I>], focus: Option<I>) -> Option<[f32; 4]> {
    elements.iter().find(|el| el.id.is_some() && el.id == focus && el.rect[2] > 0.0).map(|el| el.rect)
}

/// The paths of an icon, in a square from -1 to 1 around its middle.
struct Pen {
    at: (f32, f32),
    half: f32,
    paths: [PathBuilder; 7],
}

/// What a path of the pen is: stroked, stroked faintly, stroked thinner (a container), filled, or
/// filled faintly. A mark, stroked or filled, lies over the rest with a clear gap around it.
const LINE: usize = 0;
const FAINT: usize = 1;
const THIN: usize = 2;
const FILL: usize = 3;
const FAINT_FILL: usize = 4;
const MARK: usize = 5;
const MARK_FILL: usize = 6;

impl Pen {
    fn point(&self, x: f32, y: f32) -> (f32, f32) {
        (self.at.0 + x * self.half, self.at.1 + y * self.half)
    }

    fn move_to(&mut self, to: usize, (x, y): (f32, f32)) {
        let (x, y) = self.point(x, y);
        self.paths[to].move_to(x, y);
    }

    fn line_to(&mut self, to: usize, (x, y): (f32, f32)) {
        let (x, y) = self.point(x, y);
        self.paths[to].line_to(x, y);
    }

    fn curve_to(&mut self, to: usize, a: (f32, f32), b: (f32, f32), end: (f32, f32)) {
        let ((ax, ay), (bx, by), (x, y)) = (self.point(a.0, a.1), self.point(b.0, b.1), self.point(end.0, end.1));
        self.paths[to].cubic_to(ax, ay, bx, by, x, y);
    }

    fn path(&mut self, to: usize, points: &[(f32, f32)]) {
        for (i, &at) in points.iter().enumerate() {
            if i == 0 { self.move_to(to, at) } else { self.line_to(to, at) }
        }
    }

    fn line(&mut self, points: &[(f32, f32)]) {
        self.path(LINE, points);
    }

    /// A closed outline with its corners rounded; a side gives at most half of itself to one, so a
    /// radius of half the width makes a capsule.
    fn shape(&mut self, to: usize, points: &[(f32, f32)], radius: f32) {
        let n = points.len();
        let toward = |(x, y): (f32, f32), (tx, ty): (f32, f32), part: f32| (x + (tx - x) * part, y + (ty - y) * part);
        for (i, &corner) in points.iter().enumerate() {
            let cut = |next: (f32, f32)| toward(corner, next, (radius / (next.0 - corner.0).hypot(next.1 - corner.1)).min(0.5));
            let (a, b) = (cut(points[(i + n - 1) % n]), cut(points[(i + 1) % n]));
            if i == 0 { self.move_to(to, a) } else { self.line_to(to, a) }
            self.curve_to(to, toward(a, corner, 0.55), toward(b, corner, 0.55), b);
        }
        self.paths[to].close();
    }

    fn rect(&mut self, to: usize, [left, top, right, bottom]: [f32; 4], radius: f32) {
        self.shape(to, &[(left, top), (right, top), (right, bottom), (left, bottom)], radius);
    }

    /// An arc, angles in degrees clockwise from the right; `join` draws on to it from where the
    /// path is.
    fn arc(&mut self, to: usize, (x, y): (f32, f32), r: f32, from: f32, end: f32, join: bool) {
        let steps = ((end - from).abs() / 90.0).ceil().max(1.0);
        let step = (end - from).to_radians() / steps;
        let k = 4.0 / 3.0 * (step / 4.0).tan();
        let on = |a: f32| (x + r * a.cos(), y + r * a.sin());
        let mut a = from.to_radians();
        if join { self.line_to(to, on(a)) } else { self.move_to(to, on(a)) }
        for _ in 0..steps as u32 {
            let (p, q) = (on(a), on(a + step));
            let first = (p.0 - k * r * a.sin(), p.1 + k * r * a.cos());
            let second = (q.0 + k * r * (a + step).sin(), q.1 - k * r * (a + step).cos());
            self.curve_to(to, first, second, q);
            a += step;
        }
    }

    fn circle(&mut self, to: usize, (x, y): (f32, f32), r: f32) {
        let (x, y) = self.point(x, y);
        self.paths[to].push_circle(x, y, r * self.half);
    }

    /// A loudspeaker seen from the side, its flat end at `left`.
    fn cone(&mut self, left: f32, grow: f32) {
        let at = |x: f32, y: f32| (left + x * grow, y * grow);
        self.shape(FILL, &[at(0.0, -0.38), at(0.34, -0.38), at(0.82, -0.82), at(0.82, 0.82), at(0.34, 0.38), at(0.0, 0.38)], 0.17);
    }

    /// The fan of the Wi-Fi signal: a wedge and two arcs, those from `bars` on faint.
    fn fan(&mut self, bars: u8) {
        const FOOT: (f32, f32) = (0.0, 0.7);
        let wedge = if bars > 0 { FILL } else { FAINT_FILL };
        self.move_to(wedge, (FOOT.0, FOOT.1 + 0.04));
        self.arc(wedge, FOOT, 0.48, 225.0, 315.0, true);
        self.paths[wedge].close();
        for (i, r) in [(1, 0.9), (2, 1.42)] {
            self.arc(if i < bars { LINE } else { FAINT }, FOOT, r, 225.0, 315.0, false);
        }
    }

    fn microphone(&mut self) {
        self.rect(FILL, [-0.36, -0.98, 0.36, 0.22], 0.36);
        self.arc(LINE, (0.0, -0.14), 0.66, 0.0, 180.0, false);
        self.line(&[(0.0, 0.52), (0.0, 0.88)]);
        self.line(&[(-0.34, 0.88), (0.34, 0.88)]);
    }

    fn eye(&mut self) {
        self.move_to(LINE, (-0.95, 0.0));
        self.curve_to(LINE, (-0.45, -0.82), (0.45, -0.82), (0.95, 0.0));
        self.curve_to(LINE, (0.45, 0.82), (-0.45, 0.82), (-0.95, 0.0));
        self.paths[LINE].close();
        self.circle(FILL, (0.0, 0.0), 0.28);
    }

    /// A cloud, `up` from the middle, to leave room for what falls from it.
    fn cloud(&mut self, up: f32) {
        self.move_to(FILL, (-0.62, 0.42 - up));
        self.curve_to(FILL, (-1.14, 0.42 - up), (-1.14, -0.3 - up), (-0.56, -0.3 - up));
        self.curve_to(FILL, (-0.46, -0.92 - up), (0.42, -0.96 - up), (0.56, -0.32 - up));
        self.curve_to(FILL, (1.16, -0.3 - up), (1.16, 0.42 - up), (0.6, 0.42 - up));
        self.paths[FILL].close();
    }

    fn slash(&mut self) {
        self.path(MARK, &[(-0.82, -0.82), (0.82, 0.82)]);
    }
}

/// Icons drawn by hand in a square of `size` around a centre, all of one weight.
pub fn draw_icon(target: &mut Pixmap, icon: Icon, cx: f32, cy: f32, size: f32, color: [f32; 4]) {
    let mut pen = Pen { at: (cx, cy), half: size / 2.0, paths: Default::default() };
    match icon {
        Icon::Check => pen.line(&[(-0.74, 0.08), (-0.24, 0.58), (0.74, -0.54)]),
        Icon::Cross => {
            pen.line(&[(-0.66, -0.66), (0.66, 0.66)]);
            pen.line(&[(0.66, -0.66), (-0.66, 0.66)]);
        }
        Icon::Left => pen.line(&[(0.38, -0.74), (-0.38, 0.0), (0.38, 0.74)]),
        Icon::Right => pen.line(&[(-0.38, -0.74), (0.38, 0.0), (-0.38, 0.74)]),
        Icon::Down => pen.line(&[(-0.74, -0.38), (0.0, 0.38), (0.74, -0.38)]),
        Icon::Up => pen.line(&[(-0.74, 0.38), (0.0, -0.38), (0.74, 0.38)]),
        Icon::Send => {
            pen.line(&[(0.0, 0.8), (0.0, -0.8)]);
            pen.line(&[(-0.7, -0.1), (0.0, -0.8), (0.7, -0.1)]);
        }
        Icon::Plus => {
            pen.line(&[(-0.8, 0.0), (0.8, 0.0)]);
            pen.line(&[(0.0, -0.8), (0.0, 0.8)]);
        }
        Icon::Note => {
            pen.line(&[(-0.24, 0.6), (-0.24, -0.62), (0.76, -0.86), (0.76, 0.36)]);
            pen.circle(FILL, (-0.52, 0.62), 0.34);
            pen.circle(FILL, (0.48, 0.38), 0.34);
        }
        Icon::Play => pen.shape(FILL, &[(-0.56, -0.88), (0.86, 0.0), (-0.56, 0.88)], 0.26),
        Icon::Pause => {
            pen.rect(FILL, [-0.66, -0.82, -0.18, 0.82], 0.18);
            pen.rect(FILL, [0.18, -0.82, 0.66, 0.82], 0.18);
        }
        Icon::Previous | Icon::Next => {
            let way = if icon == Icon::Next { 1.0 } else { -1.0 };
            pen.shape(FILL, &[(-0.82 * way, -0.76), (0.42 * way, 0.0), (-0.82 * way, 0.76)], 0.22);
            pen.rect(FILL, [0.82 * way - 0.17, -0.76, 0.82 * way + 0.17, 0.76], 0.17);
        }
        Icon::Search => {
            pen.circle(LINE, (-0.17, -0.17), 0.63);
            pen.line(&[(0.29, 0.29), (0.82, 0.82)]);
        }
        Icon::Settings => {
            // Eight blunt teeth around a hole.
            let teeth: Vec<_> = (0..8)
                .flat_map(|i| {
                    let a = i as f32 * 45.0;
                    [(0.66, a - 18.0), (0.93, a - 11.0), (0.93, a + 11.0), (0.66, a + 18.0)]
                })
                .map(|(r, a): (f32, f32)| (r * a.to_radians().cos(), r * a.to_radians().sin()))
                .collect();
            pen.shape(LINE, &teeth, 0.12);
            pen.circle(LINE, (0.0, 0.0), 0.24);
        }
        Icon::Lock => {
            pen.rect(FILL, [-0.7, -0.14, 0.7, 0.94], 0.24);
            pen.move_to(LINE, (-0.43, 0.0));
            pen.arc(LINE, (0.0, -0.46), 0.43, 180.0, 360.0, true);
            pen.line_to(LINE, (0.43, 0.0));
        }
        Icon::Power => {
            pen.arc(LINE, (0.0, 0.08), 0.8, -54.0, 234.0, false);
            pen.line(&[(0.0, -0.9), (0.0, -0.08)]);
        }
        Icon::Wifi(bars) => pen.fan(bars),
        Icon::WifiOff => {
            pen.fan(3);
            pen.slash();
        }
        Icon::Volume(waves) => {
            pen.cone(-1.08, 1.0);
            for (i, r) in [0.4, 0.79, 1.18].into_iter().enumerate() {
                pen.arc(if (i as u8) < waves { LINE } else { FAINT }, (-0.36, 0.0), r, -42.0, 42.0, false);
            }
        }
        // A slash would hide most of the speaker at the size of the pill.
        Icon::VolumeMuted => {
            pen.cone(-1.08, 1.0);
            pen.line(&[(0.26, -0.36), (0.98, 0.36)]);
            pen.line(&[(0.98, -0.36), (0.26, 0.36)]);
        }
        Icon::Mic => pen.microphone(),
        Icon::MicMuted => {
            pen.microphone();
            pen.slash();
        }
        Icon::Sun => {
            pen.circle(FILL, (0.0, 0.0), 0.42);
            for i in 0..8 {
                let (y, x) = (i as f32 * 45.0).to_radians().sin_cos();
                pen.line(&[(0.74 * x, 0.74 * y), (0.92 * x, 0.92 * y)]);
            }
        }
        Icon::Moon => {
            pen.arc(FILL, (0.0, 0.0), 0.92, 8.0, 268.5, false);
            pen.arc(FILL, (0.491, -0.429), 0.7, 224.0, 53.0, true);
            pen.paths[FILL].close();
        }
        Icon::Battery { level, charging } => {
            pen.rect(THIN, [-1.1, -0.58, 0.86, 0.58], 0.3);
            pen.rect(FILL, [1.02, -0.22, 1.16, 0.22], 0.07);
            if level > 0.0 {
                // Never so thin that a low charge is lost in the outline.
                let right = -0.86 + (1.48 * level.min(1.0)).max(0.24);
                pen.rect(FILL, [-0.86, -0.34, right, 0.34], 0.12);
            }
            if charging {
                pen.shape(MARK_FILL, &[(0.06, -0.96), (-0.6, 0.12), (-0.18, 0.12), (-0.3, 0.96), (0.36, -0.12), (-0.06, -0.12)], 0.07);
            }
        }
        Icon::Speed => {
            pen.arc(LINE, (0.0, 0.14), 0.86, 145.0, 395.0, false);
            pen.line(&[(0.0, 0.14), (0.38, -0.3)]);
            pen.circle(FILL, (0.0, 0.14), 0.2);
        }
        Icon::Leaf => {
            pen.move_to(FILL, (-0.54, 0.54));
            pen.curve_to(FILL, (-1.06, -0.28), (-0.26, -0.88), (0.92, -0.9));
            pen.curve_to(FILL, (0.92, 0.3), (0.26, 1.04), (-0.54, 0.54));
            // The stalk, cut into the blade as its vein.
            pen.path(MARK, &[(-0.88, 0.88), (0.14, -0.14)]);
        }
        Icon::Headphones => {
            pen.move_to(LINE, (-0.78, 0.4));
            pen.arc(LINE, (0.0, -0.04), 0.78, 180.0, 360.0, true);
            pen.line_to(LINE, (0.78, 0.4));
            pen.rect(FILL, [-0.9, 0.04, -0.42, 0.88], 0.2);
            pen.rect(FILL, [0.42, 0.04, 0.9, 0.88], 0.2);
        }
        Icon::Speaker => {
            pen.rect(LINE, [-0.68, -0.9, 0.68, 0.9], 0.3);
            pen.circle(LINE, (0.0, 0.3), 0.29);
            pen.circle(FILL, (0.0, -0.44), 0.17);
        }
        Icon::Mouse => {
            pen.rect(LINE, [-0.58, -0.92, 0.58, 0.92], 0.56);
            pen.line(&[(0.0, -0.52), (0.0, -0.16)]);
        }
        Icon::Screen => {
            pen.rect(LINE, [-0.9, -0.74, 0.9, 0.42], 0.2);
            pen.line(&[(0.0, 0.42), (0.0, 0.82)]);
            pen.line(&[(-0.42, 0.84), (0.42, 0.84)]);
        }
        Icon::Back => {
            pen.line(&[(-0.76, 0.0), (0.76, 0.0)]);
            pen.line(&[(-0.14, -0.62), (-0.76, 0.0), (-0.14, 0.62)]);
        }
        Icon::Bluetooth | Icon::BluetoothOff => {
            let rune = [(-0.54, -0.48), (0.54, 0.48), (0.0, 0.94), (0.0, -0.94), (0.54, -0.48), (-0.54, 0.48)];
            pen.path(if icon == Icon::Bluetooth { LINE } else { FAINT }, &rune);
        }
        // A cable's two ends around what goes through it.
        Icon::Wired => {
            pen.line(&[(-0.66, -0.5), (-1.08, 0.0), (-0.66, 0.5)]);
            pen.line(&[(0.66, -0.5), (1.08, 0.0), (0.66, 0.5)]);
            for x in [-0.38, 0.0, 0.38] {
                pen.circle(FILL, (x, 0.0), 0.13);
            }
        }
        Icon::File => {
            pen.shape(LINE, &[(-0.68, -0.9), (0.2, -0.9), (0.68, -0.42), (0.68, 0.9), (-0.68, 0.9)], 0.16);
            pen.line(&[(0.18, -0.86), (0.18, -0.42), (0.64, -0.42)]);
        }
        Icon::Pin => {
            pen.shape(FILL, &[(-0.4, -0.94), (0.4, -0.94), (0.3, -0.24), (0.66, 0.26), (-0.66, 0.26), (-0.3, -0.24)], 0.14);
            pen.line(&[(0.0, 0.26), (0.0, 0.92)]);
        }
        Icon::Eye => pen.eye(),
        Icon::EyeOff => {
            pen.eye();
            pen.slash();
        }
        Icon::Logout => {
            pen.move_to(LINE, (0.1, -0.84));
            pen.line_to(LINE, (-0.54, -0.84));
            pen.arc(LINE, (-0.54, -0.54), 0.3, 270.0, 180.0, true);
            pen.arc(LINE, (-0.54, 0.54), 0.3, 180.0, 90.0, true);
            pen.line_to(LINE, (0.1, 0.84));
            pen.line(&[(-0.2, 0.0), (0.86, 0.0)]);
            pen.line(&[(0.44, -0.44), (0.88, 0.0), (0.44, 0.44)]);
        }
        Icon::Restart => {
            pen.arc(LINE, (0.0, 0.08), 0.78, -8.0, 270.0, false);
            pen.shape(FILL, &[(-0.02, -1.08), (0.52, -0.7), (-0.02, -0.32)], 0.12);
        }
        Icon::Sleep => {
            pen.line(&[(-0.82, -0.1), (0.08, -0.1), (-0.82, 0.82), (0.08, 0.82)]);
            pen.line(&[(0.28, -0.84), (0.84, -0.84), (0.28, -0.26), (0.84, -0.26)]);
        }
        Icon::Info => {
            pen.circle(LINE, (0.0, 0.0), 0.88);
            pen.line(&[(0.0, -0.04), (0.0, 0.44)]);
            pen.circle(FILL, (0.0, -0.42), 0.16);
        }
        Icon::Phone => {
            pen.rect(LINE, [-0.56, -0.94, 0.56, 0.94], 0.26);
            pen.line(&[(-0.16, 0.58), (0.16, 0.58)]);
        }
        Icon::Usb => {
            pen.rect(FILL, [-0.6, -0.2, 0.6, 0.94], 0.24);
            pen.rect(LINE, [-0.34, -0.92, 0.34, -0.2], 0.08);
        }
        Icon::Eject => {
            pen.shape(FILL, &[(0.0, -0.84), (0.84, 0.18), (-0.84, 0.18)], 0.18);
            pen.rect(FILL, [-0.84, 0.48, 0.84, 0.82], 0.16);
        }
        Icon::Cpu => {
            pen.rect(LINE, [-0.62, -0.62, 0.62, 0.62], 0.2);
            pen.rect(FILL, [-0.22, -0.22, 0.22, 0.22], 0.06);
            for at in [-0.26, 0.26] {
                pen.line(&[(at, -0.62), (at, -0.96)]);
                pen.line(&[(at, 0.62), (at, 0.96)]);
                pen.line(&[(-0.62, at), (-0.96, at)]);
                pen.line(&[(0.62, at), (0.96, at)]);
            }
        }
        // A board with two fans, and its connector below.
        Icon::Gpu => {
            pen.rect(LINE, [-0.98, -0.66, 0.98, 0.48], 0.2);
            pen.circle(LINE, (-0.44, -0.09), 0.28);
            pen.circle(LINE, (0.44, -0.09), 0.28);
            pen.rect(FILL, [-0.64, 0.68, 0.24, 0.9], 0.06);
        }
        Icon::Camera => {
            pen.rect(LINE, [-0.96, -0.56, 0.96, 0.8], 0.26);
            pen.line(&[(-0.34, -0.58), (-0.2, -0.82), (0.2, -0.82), (0.34, -0.58)]);
            pen.circle(LINE, (0.0, 0.12), 0.3);
        }
        Icon::Keyboard => {
            pen.rect(LINE, [-1.08, -0.68, 1.08, 0.68], 0.26);
            for x in [-0.6, -0.2, 0.2, 0.6] {
                pen.circle(FILL, (x, -0.22), 0.11);
            }
            pen.line(&[(-0.46, 0.28), (0.46, 0.28)]);
        }
        Icon::Cloud => pen.cloud(0.0),
        Icon::Rain => {
            pen.cloud(0.28);
            for x in [-0.46, 0.06, 0.58] {
                pen.line(&[(x, 0.5), (x - 0.18, 0.9)]);
            }
        }
        Icon::Snow => {
            pen.cloud(0.28);
            for at in [(-0.52, 0.56), (0.0, 0.84), (0.52, 0.56)] {
                pen.circle(FILL, at, 0.14);
            }
        }
        Icon::Storm => {
            pen.cloud(0.28);
            pen.line(&[(0.14, 0.34), (-0.2, 0.68), (0.18, 0.66), (-0.14, 1.0)]);
        }
        Icon::Fog => {
            for (y, from, to) in [(-0.6, -0.5, 0.82), (-0.2, -0.86, 0.56), (0.2, -0.56, 0.86), (0.6, -0.82, 0.46)] {
                pen.line(&[(from, y), (to, y)]);
            }
        }
    }
    pen.paint(target, size, color);
}

impl Pen {
    fn paint(self, target: &mut Pixmap, size: f32, [r, g, b, a]: [f32; 4]) {
        let width = (size * 0.12).max(1.25);
        let gap = (size * 0.08).max(1.0);
        let stroke = |width| Stroke { width, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() };
        let mut paths = self.paths.map(PathBuilder::finish);
        let marks = [paths[MARK].take(), paths[MARK_FILL].take()];
        // What a mark cuts away must not be what lies under the icon, so such a one is made apart.
        let mut apart = None;
        if marks.iter().any(Option::is_some) {
            let side = (size * 2.0).ceil() as u32 + 2;
            let corner = ((self.at.0 - size).floor(), (self.at.1 - size).floor());
            apart = Pixmap::new(side, side).map(|p| (p, corner));
        }
        let (sheet, shift) = match &mut apart {
            Some((sheet, (x, y))) => (sheet.as_mut(), Transform::from_translate(-*x, -*y)),
            None => (target.as_mut(), Transform::identity()),
        };
        let mut sheet = sheet;
        let ink = |faint: bool| {
            let mut paint = Paint { anti_alias: true, ..Default::default() };
            let alpha = if faint { a * 0.32 } else { a };
            paint.set_color_rgba8((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8, (alpha * 255.0) as u8);
            paint
        };
        for (i, path) in paths.iter().enumerate() {
            let Some(path) = path else { continue };
            let paint = ink(i == FAINT || i == FAINT_FILL);
            match i {
                FILL | FAINT_FILL => sheet.fill_path(path, &paint, FillRule::Winding, shift, None),
                THIN => sheet.stroke_path(path, &paint, &stroke((width * 0.7).max(1.0)), shift, None),
                _ => sheet.stroke_path(path, &paint, &stroke(width), shift, None),
            }
        }
        let [line, fill] = marks;
        let clear = Paint { blend_mode: BlendMode::Clear, anti_alias: true, ..Default::default() };
        if let Some(line) = line {
            sheet.stroke_path(&line, &clear, &stroke(width + gap * 2.0), shift, None);
            sheet.stroke_path(&line, &ink(false), &stroke(width), shift, None);
        }
        if let Some(fill) = fill {
            sheet.stroke_path(&fill, &clear, &stroke(gap * 2.0), shift, None);
            sheet.fill_path(&fill, &clear, FillRule::Winding, shift, None);
            sheet.fill_path(&fill, &ink(false), FillRule::Winding, shift, None);
        }
        if let Some((sheet, (x, y))) = apart {
            target.draw_pixmap(x as i32, y as i32, sheet.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chevrons_and_arrows_are_centred_on_their_ink() {
        for icon in [Icon::Left, Icon::Right, Icon::Up, Icon::Down] {
            let mut out = Pixmap::new(40, 40).unwrap();
            draw_icon(&mut out, icon, 20.0, 20.0, 24.0, white(1.0));
            let inked = |i: u32| out.pixels()[i as usize].alpha() > 0;
            let across: Vec<u32> = (0..1600).filter(|&i| inked(i)).map(|i| i % 40).collect();
            let down: Vec<u32> = (0..1600).filter(|&i| inked(i)).map(|i| i / 40).collect();
            let middle = |v: &[u32]| (v.iter().min().unwrap() + v.iter().max().unwrap() + 1) as f32 / 2.0;
            assert_eq!((middle(&across), middle(&down)), (20.0, 20.0), "{icon:?}");
        }
    }

    #[test]
    fn a_slider_follows_the_pointer_between_its_round_ends() {
        let rect = [10.0, 0.0, 238.0, 38.0];
        for (x, value) in [(0.0, 0.0), (29.0, 0.0), (129.0, 0.5), (229.0, 1.0), (400.0, 1.0)] {
            assert_eq!(slider_value(x, rect), value, "{x}");
        }
        assert_eq!(filled(0.0, 238.0, 38.0), 38.0, "a round knob at nothing");
        assert_eq!(filled(1.0, 238.0, 38.0), 238.0);
    }

    #[test]
    #[ignore = "writes a sheet of the icons to look at; run with SHEET=path"]
    fn sheet() {
        let Ok(path) = std::env::var("SHEET") else { return };
        use Icon::*;
        let battery = |level, charging| Battery { level, charging };
        let icons = [
            Check, Cross, Left, Right, Down, Up, Send, Play, Pause, Previous, Next, Note, Plus, Search, Settings, Lock, Power, Wifi(0), Wifi(1), Wifi(2), Wifi(3), WifiOff, Volume(0), Volume(1), Volume(2), Volume(3), VolumeMuted, Mic, MicMuted, Sun, Moon,
            battery(0.0, false), battery(0.05, false), battery(0.4, false), battery(1.0, false), battery(0.6, true), battery(1.0, true), Speed, Leaf, Headphones, Speaker, Mouse, Screen, Back, Bluetooth, BluetoothOff, Wired, File, Pin, Eye, EyeOff, Logout, Restart, Sleep, Info, Phone, Usb, Eject, Camera, Keyboard, Cloud, Rain, Snow, Storm, Fog,
        ];
        let columns = 10;
        let rows = icons.len().div_ceil(columns) as u32;
        let mut out = Pixmap::new(columns as u32 * 80, rows * 56).unwrap();
        out.fill(resvg::tiny_skia::Color::from_rgba8(22, 24, 30, 255));
        for (i, icon) in icons.into_iter().enumerate() {
            let (x, y) = ((i % columns) as f32 * 80.0, (i / columns) as f32 * 56.0);
            draw_icon(&mut out, icon, x + 20.0, y + 28.0, 16.0, white(0.95));
            draw_icon(&mut out, icon, x + 54.0, y + 28.0, 32.0, white(0.95));
        }
        out.save_png(path).unwrap();
    }
}

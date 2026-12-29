//! Th elements panels are made of. Each panel builds a list from its state, and both painting and
//! hit testing walk it. Ids are the panel's own. No Wayland.
use crate::{draw, icons};
use crate::edit::Field;
use crate::preview::ellipsize;
use crate::text::Font;
use resvg::tiny_skia::{BlendMode, FillRule, FilterQuality, LineCap, LineJoin, Paint, PathBuilder, Pixmap, PixmapPaint, Stroke, Transform};
use std::rc::Rc;

/// Icons drawn as lines.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Icon {
    Check,
    Cross,
    Left,
    Right,
    Down,
    Up,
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
    Screen,
    Back,
    Globe,
    File,
    Pin,
    Eye,
    EyeOff,
    Logout,
    Restart,
    Sleep,
    Info,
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
    pub placeholder: &'static str,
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
    pub image: Option<Rc<Pixmap>>,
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
        El { rect: [0.0; 4], radius: 0.0, fill: None, ring: None, label: None, icon: None, image: None, slider: None, slim: false, id: None, field: None, skip: false }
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
            draw_image(&mut out, image, physical, radius);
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

fn draw_image(out: &mut Pixmap, image: &Pixmap, [x, y, w, h]: [f32; 4], radius: f32) {
    let paint = PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() };
    let (kx, ky) = (w / image.width() as f32, h / image.height() as f32);
    if radius <= 0.0 {
        out.draw_pixmap(0, 0, image.as_ref(), &paint, Transform::from_row(kx, 0.0, 0.0, ky, x, y), None);
        return;
    }
    let size = (w.round() as u32, h.round() as u32);
    let (Some(mut cut), Some(mut cover)) = (Pixmap::new(size.0, size.1), Pixmap::new(size.0, size.1)) else { return };
    cut.draw_pixmap(0, 0, image.as_ref(), &paint, Transform::from_scale(kx, ky), None);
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
        font.draw(target, field.placeholder, 0.0, h / 2.0, size, white(0.4));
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
    /// Stroked, stroked faintly, filled, filled faintly.
    paths: [PathBuilder; 4],
}

const LINE: usize = 0;
const FAINT: usize = 1;
const FILL: usize = 2;
const FAINT_FILL: usize = 3;

impl Pen {
    fn point(&self, x: f32, y: f32) -> (f32, f32) {
        (self.at.0 + x * self.half, self.at.1 + y * self.half)
    }

    fn path(&mut self, to: usize, points: &[(f32, f32)], close: bool) {
        for (i, &(x, y)) in points.iter().enumerate() {
            let (x, y) = self.point(x, y);
            if i == 0 { self.paths[to].move_to(x, y) } else { self.paths[to].line_to(x, y) }
        }
        if close {
            self.paths[to].close();
        }
    }

    fn line(&mut self, points: &[(f32, f32)]) {
        self.path(LINE, points, false);
    }

    fn shape(&mut self, points: &[(f32, f32)]) {
        self.path(LINE, points, true);
    }

    fn rect(&mut self, to: usize, left: f32, top: f32, right: f32, bottom: f32) {
        self.path(to, &[(left, top), (right, top), (right, bottom), (left, bottom)], true);
    }

    /// Points of an arc, angles in degrees clockwise from the right.
    fn around((x, y): (f32, f32), r: f32, from: f32, to: f32) -> Vec<(f32, f32)> {
        let steps = ((to - from).abs() / 12.0).ceil().max(1.0) as usize;
        (0..=steps)
            .map(|i| {
                let a = (from + (to - from) * i as f32 / steps as f32).to_radians();
                (x + r * a.cos(), y + r * a.sin())
            })
            .collect()
    }

    fn arc(&mut self, to: usize, centre: (f32, f32), r: f32, from: f32, end: f32) {
        self.path(to, &Pen::around(centre, r, from, end), false);
    }

    fn circle(&mut self, to: usize, centre: (f32, f32), r: f32) {
        self.path(to, &Pen::around(centre, r, 0.0, 360.0), true);
    }

    /// A loudspeaker seen from the side.
    fn cone(&mut self) {
        self.shape(&[(-0.95, -0.32), (-0.58, -0.32), (-0.12, -0.75), (-0.12, 0.75), (-0.58, 0.32), (-0.95, 0.32)]);
    }

    fn microphone(&mut self) {
        let mut body = Pen::around((0.0, -0.5), 0.34, 180.0, 360.0);
        body.extend(Pen::around((0.0, -0.05), 0.34, 0.0, 180.0));
        self.shape(&body);
        self.arc(LINE, (0.0, -0.05), 0.68, 0.0, 180.0);
        self.line(&[(0.0, 0.63), (0.0, 0.95)]);
    }

    fn eye(&mut self) {
        // Two arcs that meet in the corners.
        let mut lids = Pen::around((0.0, 0.7), 1.18, 218.0, 322.0);
        lids.extend(Pen::around((0.0, -0.7), 1.18, 38.0, 142.0));
        self.shape(&lids);
        self.circle(LINE, (0.0, 0.0), 0.26);
    }

    fn slash(&mut self) {
        self.line(&[(-0.85, -0.85), (0.85, 0.85)]);
    }
}

/// The names a status icon has in an icon theme, the best first, and the size of its picture for
/// each unit of the drawn one's, whose margins differ. `None` for what stays ours.
fn themed(icon: Icon) -> Option<(Vec<String>, f32)> {
    let names: &[&str] = match icon {
        Icon::Wifi(0) => &["network-wireless-connected-00", "network-wireless-signal-none", "network-wireless-0"],
        Icon::Wifi(1) => &["network-wireless-connected-25", "network-wireless-signal-ok", "network-wireless-connected-20", "network-wireless-20"],
        Icon::Wifi(2) => &["network-wireless-connected-60", "network-wireless-connected-50", "network-wireless-signal-good", "network-wireless-60"],
        Icon::Wifi(_) => &["network-wireless-connected-100", "network-wireless-signal-excellent", "network-wireless-100"],
        Icon::WifiOff => &["network-wireless-offline", "network-wireless-disconnected", "network-wireless-disabled"],
        Icon::Globe => &["network-wired-activated", "network-wired"],
        Icon::Volume(0 | 1) => &["audio-volume-low"],
        Icon::Volume(2) => &["audio-volume-medium"],
        Icon::Volume(_) => &["audio-volume-high"],
        Icon::VolumeMuted => &["audio-volume-muted-blocking-symbolic", "audio-volume-muted"],
        Icon::Mic => &["audio-input-microphone", "microphone-sensitivity-high"],
        Icon::MicMuted => &["microphone-sensitivity-muted-symbolic", "microphone-sensitivity-muted", "audio-input-microphone-muted"],
        Icon::Sun => &["display-brightness-symbolic", "brightness-high"],
        Icon::Moon => &["night-light-symbolic", "redshift-status-on"],
        Icon::Search => &["system-search", "search", "edit-find"],
        Icon::Settings => &["configure", "settings-configure", "preferences-system"],
        Icon::Lock => &["system-lock-screen"],
        Icon::Power => &["system-shutdown"],
        Icon::Restart => &["system-reboot"],
        Icon::Sleep => &["system-suspend"],
        Icon::Battery { level, charging } => {
            // The nearest step to the charge first.
            let percent = (level.clamp(0.0, 1.0) * 100.0).round() as i32;
            let mut steps: Vec<i32> = (0..=10).map(|t| t * 10).collect();
            steps.sort_by_key(|step| (step - percent).abs());
            let suffix = if charging { "-charging" } else { "" };
            // Themes draw a full charging battery heavier than the rest.
            let share = if charging && steps[0] == 100 { 1.15 } else { 1.3 };
            return Some((steps.iter().map(|step| format!("battery-{step:03}{suffix}")).collect(), share));
        }
        _ => return None,
    };
    // The speaker fills less of its box than the others.
    let share = if matches!(icon, Icon::Volume(_) | Icon::VolumeMuted) { 1.45 } else { 1.3 };
    Some((names.iter().map(|n| n.to_string()).collect(), share))
}

/// Icons drawn as lines in a square of `size` around a centre.
pub fn draw_icon(target: &mut Pixmap, icon: Icon, cx: f32, cy: f32, size: f32, [r, g, b, a]: [f32; 4]) {
    if let Some((names, share)) = themed(icon)
        && let px = (size * share).round().max(1.0) as u32
        && let Some(picture) = icons::status(&names, px)
    {
        // On whole pixels, or it blurs.
        let at = |c: f32| (c - px as f32 / 2.0).round() as i32;
        // A muted speaker some themes paint in a warning colour is plain like the rest.
        let picture = icons::tint(&picture, [r, g, b, a], icon != Icon::VolumeMuted);
        target.draw_pixmap(at(cx), at(cy), picture.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
        return;
    }
    let mut pen = Pen { at: (cx, cy), half: size / 2.0, paths: Default::default() };
    // The levels not reached.
    let level = |i: u8, of: u8| if i < of { LINE } else { FAINT };
    match icon {
        Icon::Check => pen.line(&[(-0.8, 0.05), (-0.25, 0.6), (0.85, -0.55)]),
        Icon::Cross => {
            pen.line(&[(-0.8, -0.8), (0.8, 0.8)]);
            pen.line(&[(0.8, -0.8), (-0.8, 0.8)]);
        }
        Icon::Left => pen.line(&[(0.35, -0.8), (-0.45, 0.0), (0.35, 0.8)]),
        Icon::Right => pen.line(&[(-0.35, -0.8), (0.45, 0.0), (-0.35, 0.8)]),
        Icon::Down => pen.line(&[(-0.8, -0.35), (0.0, 0.45), (0.8, -0.35)]),
        Icon::Up => pen.line(&[(-0.8, 0.35), (0.0, -0.45), (0.8, 0.35)]),
        Icon::Plus => {
            pen.line(&[(-0.9, 0.0), (0.9, 0.0)]);
            pen.line(&[(0.0, -0.9), (0.0, 0.9)]);
        }
        Icon::Note => {
            pen.line(&[(-0.3, 0.55), (-0.3, -0.7), (0.75, -0.95), (0.75, 0.3)]);
            pen.shape(&[(-0.75, 0.55), (-0.55, 0.35), (-0.3, 0.55), (-0.55, 0.8)]);
            pen.shape(&[(0.3, 0.3), (0.5, 0.1), (0.75, 0.3), (0.5, 0.55)]);
        }
        Icon::Play => pen.path(FILL, &[(-0.55, -0.85), (0.85, 0.0), (-0.55, 0.85)], true),
        Icon::Pause => {
            pen.path(FILL, &[(-0.7, -0.8), (-0.2, -0.8), (-0.2, 0.8), (-0.7, 0.8)], true);
            pen.path(FILL, &[(0.2, -0.8), (0.7, -0.8), (0.7, 0.8), (0.2, 0.8)], true);
        }
        Icon::Previous | Icon::Next => {
            let way = if icon == Icon::Next { 1.0 } else { -1.0 };
            pen.path(FILL, &[(-0.8 * way, -0.8), (0.45 * way, 0.0), (-0.8 * way, 0.8)], true);
            pen.path(FILL, &[(0.5 * way, -0.8), (0.85 * way, -0.8), (0.85 * way, 0.8), (0.5 * way, 0.8)], true);
        }
        Icon::Search => {
            pen.circle(LINE, (-0.18, -0.18), 0.66);
            pen.line(&[(0.3, 0.3), (0.88, 0.88)]);
        }
        Icon::Settings => {
            // Eight teeth around a hole.
            let teeth: Vec<_> = (0..8)
                .flat_map(|i| {
                    let a = i as f32 * 45.0;
                    [(0.68, a - 17.0), (0.95, a - 10.0), (0.95, a + 10.0), (0.68, a + 17.0)]
                })
                .map(|(r, a): (f32, f32)| (r * a.to_radians().cos(), r * a.to_radians().sin()))
                .collect();
            pen.shape(&teeth);
            pen.circle(LINE, (0.0, 0.0), 0.27);
        }
        Icon::Lock => {
            pen.rect(LINE, -0.68, -0.08, 0.68, 0.9);
            let mut shackle = vec![(-0.42, -0.08)];
            shackle.extend(Pen::around((0.0, -0.48), 0.42, 180.0, 360.0));
            shackle.push((0.42, -0.08));
            pen.line(&shackle);
        }
        Icon::Power => {
            pen.arc(LINE, (0.0, 0.08), 0.8, -55.0, 235.0);
            pen.line(&[(0.0, -0.95), (0.0, -0.05)]);
        }
        Icon::Wifi(bars) => {
            pen.circle(FILL, (0.0, 0.62), 0.17);
            for (i, r) in [0.55, 1.0, 1.45].into_iter().enumerate() {
                pen.arc(level(i as u8, bars), (0.0, 0.65), r, 225.0, 315.0);
            }
        }
        Icon::WifiOff => {
            pen.circle(FILL, (0.0, 0.62), 0.17);
            for r in [0.55, 1.0, 1.45] {
                pen.arc(FAINT, (0.0, 0.65), r, 225.0, 315.0);
            }
            pen.slash();
        }
        Icon::Volume(waves) => {
            pen.cone();
            for (i, r) in [0.38, 0.7, 1.04].into_iter().enumerate() {
                pen.arc(level(i as u8, waves), (-0.08, 0.0), r, -48.0, 48.0);
            }
        }
        Icon::VolumeMuted => {
            pen.cone();
            pen.line(&[(0.3, -0.32), (0.94, 0.32)]);
            pen.line(&[(0.94, -0.32), (0.3, 0.32)]);
        }
        Icon::Mic => pen.microphone(),
        Icon::MicMuted => {
            pen.microphone();
            pen.slash();
        }
        Icon::Sun => {
            pen.circle(LINE, (0.0, 0.0), 0.36);
            for i in 0..8 {
                let (y, x) = (i as f32 * 45.0).to_radians().sin_cos();
                pen.line(&[(0.7 * x, 0.7 * y), (0.94 * x, 0.94 * y)]);
            }
        }
        Icon::Moon => {
            let mut crescent = Pen::around((0.0, 0.0), 0.88, 8.0, 268.5);
            crescent.extend(Pen::around((0.47, -0.41), 0.67, 224.0, 53.0));
            pen.shape(&crescent);
        }
        Icon::Battery { level, charging } => {
            pen.rect(LINE, -0.95, -0.52, 0.68, 0.52);
            pen.line(&[(0.95, -0.18), (0.95, 0.18)]);
            let full = -0.68 + 1.09 * level.clamp(0.0, 1.0);
            if level > 0.0 {
                pen.rect(if charging { FAINT_FILL } else { FILL }, -0.68, -0.25, full, 0.25);
            }
            if charging {
                pen.path(FILL, &[(0.05, -0.85), (-0.55, 0.12), (-0.14, 0.12), (-0.32, 0.85), (0.3, -0.12), (-0.11, -0.12)], true);
            }
        }
        Icon::Speed => {
            pen.arc(LINE, (0.0, 0.2), 0.9, 150.0, 390.0);
            pen.line(&[(0.0, 0.2), (0.42, -0.28)]);
            pen.circle(FILL, (0.0, 0.2), 0.16);
        }
        Icon::Leaf => {
            let mut leaf = Pen::around((0.62, 0.52), 1.3, 176.0, 268.0);
            leaf.extend(Pen::around((-0.52, -0.62), 1.3, -4.0, 88.0));
            pen.shape(&leaf);
            pen.line(&[(-0.9, 0.9), (0.25, -0.25)]);
        }
        Icon::Headphones => {
            let mut band = vec![(-0.8, 0.45)];
            band.extend(Pen::around((0.0, -0.05), 0.8, 180.0, 360.0));
            band.push((0.8, 0.45));
            pen.line(&band);
            pen.rect(FILL, -0.82, 0.1, -0.45, 0.85);
            pen.rect(FILL, 0.45, 0.1, 0.82, 0.85);
        }
        Icon::Speaker => {
            pen.rect(LINE, -0.66, -0.92, 0.66, 0.92);
            pen.circle(LINE, (0.0, 0.3), 0.32);
            pen.circle(FILL, (0.0, -0.48), 0.14);
        }
        Icon::Screen => {
            pen.rect(LINE, -0.92, -0.72, 0.92, 0.42);
            pen.line(&[(0.0, 0.42), (0.0, 0.8)]);
            pen.line(&[(-0.45, 0.82), (0.45, 0.82)]);
        }
        Icon::Back => {
            pen.line(&[(-0.82, 0.0), (0.85, 0.0)]);
            pen.line(&[(-0.15, -0.68), (-0.85, 0.0), (-0.15, 0.68)]);
        }
        Icon::Globe => {
            pen.circle(LINE, (0.0, 0.0), 0.9);
            pen.line(&[(-0.9, 0.0), (0.9, 0.0)]);
            let meridians: Vec<_> = Pen::around((0.0, 0.0), 0.9, 0.0, 360.0).into_iter().map(|(x, y)| (x * 0.44, y)).collect();
            pen.shape(&meridians);
        }
        Icon::File => {
            pen.shape(&[(-0.68, -0.92), (0.18, -0.92), (0.68, -0.42), (0.68, 0.92), (-0.68, 0.92)]);
            pen.line(&[(0.18, -0.92), (0.18, -0.42), (0.68, -0.42)]);
        }
        Icon::Pin => {
            pen.shape(&[(-0.36, -0.9), (0.36, -0.9), (0.28, -0.22), (0.62, 0.22), (-0.62, 0.22), (-0.28, -0.22)]);
            pen.line(&[(0.0, 0.22), (0.0, 0.95)]);
        }
        Icon::Eye => pen.eye(),
        Icon::EyeOff => {
            pen.eye();
            pen.slash();
        }
        Icon::Logout => {
            pen.line(&[(0.05, -0.85), (-0.8, -0.85), (-0.8, 0.85), (0.05, 0.85)]);
            pen.line(&[(-0.22, 0.0), (0.88, 0.0)]);
            pen.line(&[(0.45, -0.45), (0.9, 0.0), (0.45, 0.45)]);
        }
        Icon::Restart => {
            pen.arc(LINE, (0.0, 0.05), 0.78, -10.0, 270.0);
            pen.line(&[(-0.3, -1.02), (0.06, -0.73), (-0.3, -0.42)]);
        }
        Icon::Sleep => {
            pen.line(&[(-0.85, -0.15), (0.1, -0.15), (-0.85, 0.85), (0.1, 0.85)]);
            pen.line(&[(0.25, -0.88), (0.88, -0.88), (0.25, -0.22), (0.88, -0.22)]);
        }
        Icon::Info => {
            pen.circle(LINE, (0.0, 0.0), 0.9);
            pen.line(&[(0.0, -0.05), (0.0, 0.45)]);
            pen.circle(FILL, (0.0, -0.42), 0.15);
        }
    }
    let target = &mut target.as_mut();
    let stroke = Stroke { width: (size / 8.0).max(1.2), line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() };
    for (i, path) in pen.paths.into_iter().enumerate() {
        let Some(path) = path.finish() else { continue };
        let alpha = if i == FAINT || i == FAINT_FILL { a * 0.3 } else { a };
        let mut paint = Paint { anti_alias: true, ..Default::default() };
        paint.set_color_rgba8((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8, (alpha * 255.0) as u8);
        if i < FILL {
            target.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
        } else {
            target.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn themed_names_step_to_the_nearest_battery_and_leave_marks_ours() {
        let names = |icon| themed(icon).map(|(n, _)| n);
        let battery = names(Icon::Battery { level: 0.67, charging: true }).unwrap();
        assert_eq!(battery[..4], ["battery-070-charging", "battery-060-charging", "battery-080-charging", "battery-050-charging"]);
        assert_eq!(names(Icon::Battery { level: 1.0, charging: false }).unwrap().len(), 11);
        assert_eq!(names(Icon::Battery { level: 0.12, charging: false }).unwrap()[..2], ["battery-010", "battery-020"], "20 is nearer 12 than 0 is");
        assert_eq!(names(Icon::Wifi(3)).unwrap()[0], "network-wireless-connected-100");
        for ours in [Icon::Left, Icon::Down, Icon::Check, Icon::Cross, Icon::Back, Icon::Play, Icon::Next, Icon::Logout] {
            assert_eq!(names(ours), None, "{ours:?}");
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
        if let Ok(theme) = std::env::var("SHEET_THEME") {
            let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
            icons::use_theme(&theme, &[home.join(".local/share/icons"), "/usr/share/icons".into()]);
        }
        use Icon::*;
        let battery = |level, charging| Battery { level, charging };
        let icons = [
            Check, Cross, Left, Right, Down, Up, Play, Pause, Previous, Next, Note, Plus, Search, Settings, Lock, Power, Wifi(0), Wifi(1), Wifi(2), Wifi(3), WifiOff, Volume(0), Volume(1), Volume(2), Volume(3), VolumeMuted, Mic, MicMuted, Sun, Moon,
            battery(0.0, false), battery(0.4, false), battery(1.0, false), battery(0.6, true), Speed, Leaf, Headphones, Speaker, Screen, Back, Globe, File, Pin, Eye, EyeOff, Logout, Restart, Sleep, Info,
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

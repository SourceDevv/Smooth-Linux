//! The pictures of an app's windows, shown after resting the pointer on its icon.
use crate::services::capture::{self, Shot};
use crate::paint::draw::{self, Panel};
use crate::paint::text::Font;
use crate::paint::ui;
use crate::config::Key;
use crate::panels::volume::{self, Overlay};
use crate::{Pill, swap_red_blue};
use resvg::tiny_skia::{FilterQuality, LineCap, Paint, PathBuilder, Pixmap, PixmapMut, PixmapPaint, Stroke, Transform};
use smithay_client_toolkit::{
    compositor::{FrameCallbackData, Region},
    seat::pointer::{AxisScroll, BTN_LEFT, BTN_RIGHT, CursorIcon, PointerEvent, PointerEventKind},
    shell::{
        xdg::{XdgPositioner, popup::Popup},
    },
    shm::slot::SlotPool,
};
use std::collections::HashMap;
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};
use wayland_client::{
    Connection,
    protocol::{wl_shm, wl_surface},
};
use wayland_protocols::ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1;
use wayland_protocols::xdg::shell::client::xdg_positioner::ConstraintAdjustment;

/// How long the pointer rests on an icon before its windows show.
const REST: Duration = Duration::from_millis(1000);
/// Time to travel from the icon to the preview, or back.
const GRACE: Duration = Duration::from_millis(300);
/// The same after a window was closed there, as the preview may shrink away from the pointer.
const LINGER: Duration = Duration::from_millis(1500);
const FADE: f32 = 0.12;

/// When the preview opens and closes. No Wayland here.
#[derive(Default)]
pub struct Hover {
    resting: Option<(String, Instant)>,
    open: Option<String>,
    leaving: Option<Instant>,
    /// The preview just shrank, and the pointer has not moved on it since.
    shrank: bool,
    /// Closed by a click: stays closed until the pointer leaves this icon.
    spent: Option<String>,
}

impl Hover {
    pub fn open(&self) -> Option<&str> {
        self.open.as_deref()
    }

    /// `over` is the app with windows whose icon is under the pointer, `inside` whether the pointer
    /// is on the preview, `windows` whether the open app still has any.
    pub fn update(&mut self, over: Option<&str>, inside: bool, button: bool, windows: bool, now: Instant) {
        if self.spent.as_deref() != over {
            self.spent = None;
        }
        if self.open.is_some() && !windows {
            (self.open, self.leaving) = (None, None);
        }
        let rest = over.filter(|&k| !button && self.spent.as_deref() != Some(k));
        if self.open.is_none() {
            match rest {
                None => self.resting = None,
                Some(k) => match &self.resting {
                    Some((resting, since)) if resting == k => {
                        if now >= *since + REST {
                            (self.open, self.resting, self.leaving) = (Some(k.to_string()), None, None);
                            self.shrank = false;
                        }
                    }
                    _ => self.resting = Some((k.to_string(), now)),
                },
            }
        } else if let Some(k) = over {
            // Once one is open, the next icon takes over at once.
            (self.open, self.leaving) = (Some(k.to_string()), None);
        } else if inside {
            self.leaving = None;
        } else if now >= *self.leaving.get_or_insert(now + if std::mem::take(&mut self.shrank) { LINGER } else { GRACE }) {
            (self.open, self.leaving) = (None, None);
        }
    }

    pub fn dismiss(&mut self, over: Option<&str>) {
        *self = Hover { spent: over.map(str::to_string), ..Default::default() };
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.leaving.or_else(|| self.resting.as_ref().map(|(_, since)| *since + REST))
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Hit {
    Card(usize),
    Close(usize),
    New,
}

/// What a click is aimed at, by window and not by position.
#[derive(Clone, PartialEq, Debug)]
pub enum Target {
    Card(String),
    Close(String),
    New,
}

impl Target {
    pub fn of(hit: Hit, uuids: &[String]) -> Option<Target> {
        match hit {
            Hit::Card(i) => uuids.get(i).cloned().map(Target::Card),
            Hit::Close(i) => uuids.get(i).cloned().map(Target::Close),
            Hit::New => Some(Target::New),
        }
    }
}

/// Where everything goes, in logical pixels.
#[derive(Clone, Copy, Debug)]
pub struct Cards {
    pub shown: usize,
    /// Windows left out.
    pub more: usize,
    pub thumb: (i32, i32),
    title: i32,
    pad: i32,
    /// Width of the "+" column and of the "+N" one.
    side: i32,
    pub margin: i32,
    zoom: f32,
    /// Panel width the popup was made for, and the panel in it now while it shrinks: left, width.
    room: i32,
    inset: i32,
    width: i32,
}

impl Cards {
    /// Fit `windows` cards in `max` logical pixels: smaller ones first, then fewer of them.
    pub fn new(windows: usize, zoom: f32, max: i32) -> Cards {
        let px = |v: f32| (v * zoom).round() as i32;
        let (pad, side, margin) = (px(4.0), px(30.0), px(12.0));
        let room = |count: usize, extra: i32| (max - margin * 2 - pad * 2 - side - extra) / count.max(1) as i32 - pad * 3;
        let (full, least) = (px(140.0), px(90.0));
        let mut shown = windows;
        while shown > 1 && room(shown, if shown < windows { side } else { 0 }) < least {
            shown -= 1;
        }
        let width = room(shown, if shown < windows { side } else { 0 }).clamp(1, full);
        let thumb = (width, (width as f32 * 0.625).round() as i32);
        Cards { shown, more: windows - shown, thumb, title: px(28.0), pad, side, margin, zoom, room: 0, inset: 0, width: 0 }
    }

    /// The same popup with `windows` cards of the same size, its panel still as wide as before.
    pub fn after_closing(self, windows: usize) -> Cards {
        let width = self.panel()[2];
        let shown = windows.min(self.shown);
        Cards { shown, more: windows - shown, room: self.room.max(width), width, ..self }
    }

    /// The panel is wider than its cards need.
    fn loose(&self) -> bool {
        self.width > self.content_width()
    }

    /// Bring the panel a step closer to what its cards need, over `anchor` as far as the popup reaches.
    fn shrink(&mut self, anchor: i32, step: impl Fn(f32, f32) -> f32) {
        let next = crate::launcher::magnify::pixels(self.width as f32, self.content_width() as f32, step);
        // Rounded down, so it always moves.
        self.width = (next.floor() as i32).max(self.content_width());
        self.inset = (anchor - self.width / 2).clamp(0, self.room - self.width);
    }

    /// Width of the panel that the cards need.
    fn content_width(&self) -> i32 {
        let cards = (self.thumb.0 + self.pad * 3) * self.shown as i32;
        self.pad * 2 + cards + if self.more > 0 { self.side } else { 0 } + self.side
    }

    /// The close button of card `i` as drawn: at the right of the title row.
    pub fn close(&self, i: usize) -> [i32; 4] {
        self.close_in(self.card(i))
    }

    fn close_in(&self, [x, y, w, _]: [i32; 4]) -> [i32; 4] {
        let side = (24.0 * self.zoom).round() as i32;
        [x + w - self.pad - side, y + (self.title + self.pad - side) / 2, side, side]
    }

    /// What takes the clicks for it: a little more than what is drawn.
    pub fn close_hit(&self, i: usize) -> [i32; 4] {
        let [x, y, w, h] = self.close(i);
        let extra = (3.0 * self.zoom).round() as i32;
        [x - extra, y - extra, w + extra * 2, h + extra * 2]
    }

    /// Where the picture of the card at `rect` goes, under its title row.
    fn picture(&self, [x, y, _, _]: [i32; 4]) -> [i32; 4] {
        [x + self.pad, y + self.pad + self.title, self.thumb.0, self.thumb.1]
    }

    /// `[x, y, w, h]` of card `i`, inside the surface.
    pub fn card(&self, i: usize) -> [i32; 4] {
        let width = self.thumb.0 + self.pad * 2;
        let centred = self.inset + (self.width - self.content_width()).max(0) / 2;
        [self.margin + self.pad + centred + (width + self.pad) * i as i32, self.margin + self.pad, width, self.thumb.1 + self.title + self.pad * 2]
    }

    fn after_cards(&self) -> i32 {
        self.card(self.shown)[0]
    }

    pub fn plus(&self) -> [i32; 4] {
        let [_, y, _, h] = self.card(0);
        let x = self.after_cards() + if self.more > 0 { self.side } else { 0 };
        [x, y, self.side, h]
    }

    /// The panel, inside the surface.
    fn panel(&self) -> [i32; 4] {
        let [_, y, _, h] = self.card(0);
        [self.margin + self.inset, self.margin, self.content_width().max(self.width), y + h + self.pad - self.margin]
    }

    pub fn size(&self) -> (i32, i32) {
        let [_, _, w, h] = self.panel();
        (w.max(self.room) + self.margin * 2, h + self.margin * 2)
    }

    pub fn hit(&self, x: f64, y: f64) -> Option<Hit> {
        let inside = |[rx, ry, rw, rh]: [i32; 4]| (f64::from(rx)..f64::from(rx + rw)).contains(&x) && (f64::from(ry)..f64::from(ry + rh)).contains(&y);
        let card = (0..self.shown).find(|&i| inside(self.card(i)));
        // The close button lies on the card and wins.
        card.map(|i| if inside(self.close_hit(i)) { Hit::Close(i) } else { Hit::Card(i) }).or_else(|| inside(self.plus()).then_some(Hit::New))
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Button {
    Rest,
    Hover,
    Pressed,
}

/// What one card shows.
struct Card<'a> {
    close: Button,
    title: &'a str,
    active: bool,
    picture: Option<&'a Pixmap>,
}

/// What all cards of a preview are drawn with.
#[derive(Clone, Copy)]
struct Style<'a> {
    icon: Option<&'a Pixmap>,
    font: Option<&'a Font>,
    /// The icon theme's close glyph, white.
    glyph: Option<&'a Pixmap>,
    accent: [f32; 3],
    negative: [f32; 3],
}

pub fn ellipsize(font: &Font, text: &str, size: f32, width: f32) -> String {
    if font.width(text, size) <= width {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(200).collect();
    while !cut.is_empty() && font.width(&cut, size) + font.width("…", size) > width {
        cut.pop();
    }
    cut.push('…');
    cut
}

/// An app's icon in RGBA: its sprite is in the buffer's byte order.
fn plain_icon(app: &crate::App) -> Option<Pixmap> {
    app.sprite.as_ref().map(|s| {
        let mut icon = s.large.clone();
        swap_red_blue(icon.data_mut());
        icon
    })
}

/// One card of the preview on glass of its own, as it is under the pointer, for a drag.
fn lone_card(layout: Cards, card: &Card, style: Style, look: &draw::Look, scale: u32) -> Option<crate::panels::haul::Card> {
    let z = layout.zoom;
    let m = layout.margin;
    let [_, _, w, h] = layout.card(0);
    let panel = Panel { size: (w + m * 2, h + m * 2), rect: [m, m, w, h].map(|v| v as f32), radius: 8.0 * z, reach: m as f32, drop: 3.0 * z, zoom: z };
    let look = draw::Look { opacity: look.opacity.max(0.7), ..*look };
    let mut out = panel.paint(&look, scale)?;
    paint_card(&mut out.as_mut(), layout, [m, m, w, h], card, style, scale, true);
    swap_red_blue(out.data_mut());
    Some(crate::panels::haul::Card { picture: out, margin: m, size: (w, h), radius: (8.0 * z).round() as i32 })
}

fn draw_at(out: &mut PixmapMut, icon: &Pixmap, [x, y, side]: [f32; 3]) {
    let k = side / icon.width() as f32;
    let paint = PixmapPaint { quality: FilterQuality::Bicubic, ..Default::default() };
    out.draw_pixmap(0, 0, icon.as_ref(), &paint, Transform::from_row(k, 0.0, 0.0, k, x, y), None);
}

/// What is in the card at `rect`: its highlight, the title row and the picture or icon under it.
fn paint_card(out: &mut PixmapMut, layout: Cards, rect: [i32; 4], card: &Card, style: Style, scale: u32, hover: bool) {
    let z = layout.zoom;
    let s = scale as f32;
    let white = |a: f32| [1.0, 1.0, 1.0, a];
    let physical = rect.map(|v| v as f32 * s);
    draw::fill(out, physical, 8.0 * z * s, white(if hover { 0.14 } else { 0.05 }));
    if card.active {
        let [r, g, b] = style.accent;
        draw::ring(out, physical, 8.0 * z * s, 2.0 * z * s, [r, g, b, 1.0]);
    }
    let [px, py, pw, ph] = layout.picture(rect).map(|v| v as f32 * s);
    let (cx, cy) = (px + pw / 2.0, py + ph / 2.0);
    match (card.picture, style.icon) {
        (Some(picture), _) => {
            let at = |c: f32, side: u32| (c - side as f32 / 2.0).round() as i32;
            out.draw_pixmap(at(cx, picture.width()), at(cy, picture.height()), picture.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
        }
        (None, Some(icon)) => {
            let side = ph * 0.45;
            draw_at(out, icon, [cx - side / 2.0, cy - side / 2.0, side]);
        }
        (None, None) => {}
    }
    let close = layout.close_in(rect).map(|v| v as f32 * s);
    let middle = close[1] + close[3] / 2.0;
    let mut left = (rect[0] + layout.pad) as f32 * s + 2.0 * z * s;
    if let Some(icon) = style.icon {
        let side = 14.0 * z * s;
        draw_at(out, icon, [left, middle - side / 2.0, side]);
        left += side + 5.0 * z * s;
    }
    if let Some(font) = style.font {
        let size = ui::TEXT * z * s;
        let text = ellipsize(font, card.title, size, (close[0] - left - 3.0 * z * s).max(0.0));
        font.draw(out, &text, left, middle, size, white(0.92));
    }
    close_button(out, close, z * s, card.close, style);
}

/// The whole preview, in RGBA. Pictures arrive in logical-times-scale pixels already.
#[allow(clippy::too_many_arguments)]
fn render(layout: Cards, cards: &[Card], style: Style, look: &draw::Look, scale: u32, hover: Option<Hit>, launchable: bool) -> Option<Pixmap> {
    let z = layout.zoom;
    let s = scale as f32;
    let m = layout.margin as f32;
    let [px, py, pw, ph] = layout.panel().map(|v| v as f32);
    let panel = Panel { size: layout.size(), rect: [px, py, pw, ph], radius: 10.0 * z, reach: m, drop: 3.0 * z, zoom: z };
    let look = draw::Look { opacity: look.opacity.max(0.7), ..*look };
    let mut out = panel.paint(&look, scale)?;
    let white = |a: f32| [1.0, 1.0, 1.0, a];
    for (i, card) in cards.iter().enumerate() {
        let over = matches!(hover, Some(Hit::Card(n) | Hit::Close(n)) if n == i);
        paint_card(&mut out.as_mut(), layout, layout.card(i), card, style, scale, over);
    }
    let target: &mut PixmapMut = &mut out.as_mut();
    let [x, y, w, h] = layout.plus().map(|v| v as f32 * s);
    if hover == Some(Hit::New) && launchable {
        draw::fill(target, [x, y, w, h], 9.0 * z * s, white(0.14));
    }
    let (cx, cy, arm, bar) = (x + w / 2.0, y + h / 2.0, 6.0 * z * s, 1.8 * z * s);
    let ink = white(if launchable { 0.92 } else { 0.25 });
    draw::fill(target, [cx - arm, cy - bar / 2.0, arm * 2.0, bar], bar / 2.0, ink);
    draw::fill(target, [cx - bar / 2.0, cy - arm, bar, arm * 2.0], bar / 2.0, ink);
    if let Some(font) = style.font
        && layout.more > 0
    {
        let text = format!("+{}", layout.more);
        let size = ui::TEXT * z * s;
        let left = layout.after_cards() as f32 * s + (layout.side as f32 * s - font.width(&text, size)) / 2.0;
        font.draw(target, &text, left, cy, size, white(0.7));
    }
    Some(out)
}

/// Like the Klassy decoration's: a bare glyph, on a rounded square of the scheme's negative
/// colour under the pointer.
fn close_button(target: &mut PixmapMut, rect: [f32; 4], z: f32, state: Button, style: Style) {
    let [r, g, b] = style.negative;
    let face = match state {
        Button::Rest => 0.0,
        Button::Hover => 0.45,
        Button::Pressed => 0.6,
    };
    if face > 0.0 {
        draw::fill(target, rect, 8.0 * z, [r, g, b, face]);
    }
    let [x, y, w, h] = rect;
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    if let Some(glyph) = style.glyph {
        let side = glyph.width() as f32;
        let paint = PixmapPaint { opacity: 0.92, ..Default::default() };
        target.draw_pixmap((cx - side / 2.0).round() as i32, (cy - side / 2.0).round() as i32, glyph.as_ref(), &paint, Transform::identity(), None);
        return;
    }
    let arm = 4.0 * z;
    let mut path = PathBuilder::new();
    path.move_to(cx - arm, cy - arm);
    path.line_to(cx + arm, cy + arm);
    path.move_to(cx + arm, cy - arm);
    path.line_to(cx - arm, cy + arm);
    if let Some(path) = path.finish() {
        let mut paint = Paint { anti_alias: true, ..Default::default() };
        paint.set_color_rgba8(255, 255, 255, 235);
        let stroke = Stroke { width: 1.4 * z, line_cap: LineCap::Round, ..Default::default() };
        target.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

/// The icon theme's `window-close-symbolic` at `side` pixels, in white whatever its own colour.
fn close_glyph(path: &std::path::Path, side: u32) -> Option<Pixmap> {
    let mut glyph = crate::paint::icons::load(path, side)?;
    for p in glyph.data_mut().as_chunks_mut::<4>().0 {
        // Premultiplied: the colour of white is its alpha.
        *p = [p[3]; 4];
    }
    Some(glyph)
}

struct View {
    popup: Popup,
    effect: Option<ExtBackgroundEffectSurfaceV1>,
    /// Its own buffers, so they leave memory with it.
    pool: SlotPool,
    layout: Cards,
    key: String,
    uuids: Vec<String>,
    pictures: HashMap<String, Pixmap>,
    font: Option<Font>,
    glyph: Option<Pixmap>,
    /// The volume bar, while it shows.
    volume: Option<Overlay>,
    /// Wheel travel not yet a whole notch.
    wheel: f32,
    /// The rendered preview, in the buffer's byte order.
    painted: Option<Pixmap>,
    scale: u32,
    alpha: f32,
    last_frame: Option<u32>,
    frame_pending: bool,
    configured: bool,
    /// Horizontal centre of the icon, first on the bar's surface, then from the popup's left.
    icon: i32,
    anchor: i32,
    hover: Option<Hit>,
    pressed: Option<Target>,
    /// Where that press was.
    from: (f64, f64),
    /// A card is being dragged out: the popup is not seen, but holds the pointer until the button
    /// is up.
    dragged: bool,
    /// Where the compositor put its window geometry, from the bar's surface.
    at: (i32, i32),
    /// Last pointer position on the popup.
    pointer: (f64, f64),
}

impl View {
    fn shrink(&mut self, step: impl Fn(f32, f32) -> f32) {
        self.layout.shrink(self.anchor, step);
        self.hover = self.layout.hit(self.pointer.0, self.pointer.1);
        self.painted = None;
    }
}

impl Drop for View {
    fn drop(&mut self) {
        // Before the popup takes its surface with it.
        if let Some(effect) = self.effect.take() {
            effect.destroy();
        }
    }
}

pub struct State {
    hover: Hover,
    view: Option<View>,
    inside: bool,
    generation: u64,
    to: Sender<Shot>,
    shots: Receiver<Shot>,
    /// Readable when a picture arrived.
    pub wake: UnixStream,
    waker: UnixStream,
    /// KWin does not let us capture, so it is not asked again.
    refused: bool,
}

impl State {
    pub fn new() -> std::io::Result<State> {
        let (wake, waker) = UnixStream::pair()?;
        wake.set_nonblocking(true)?;
        let (to, shots) = channel();
        Ok(State { hover: Hover::default(), view: None, inside: false, generation: 0, to, shots, wake, waker, refused: false })
    }

    pub fn open(&self) -> bool {
        self.view.is_some()
    }

    pub fn owns(&self, surface: &wl_surface::WlSurface) -> bool {
        self.view.as_ref().is_some_and(|v| v.popup.wl_surface() == surface)
    }

    pub fn deadline(&self) -> Option<Instant> {
        let volume = self.view.as_ref().and_then(|v| v.volume.as_ref()).and_then(Overlay::deadline);
        self.hover.deadline().into_iter().chain(volume).min()
    }

    fn dragged(&self) -> bool {
        self.view.as_ref().is_some_and(|v| v.dragged)
    }

    /// The pointer is gone from the popup without saying so.
    pub fn left(&mut self) {
        self.inside = false;
    }
}

impl Pill {
    /// The app with windows whose icon is under the pointer.
    fn hovered(&self) -> Option<String> {
        let i = self.under_pointer()?;
        self.windows_of(i).next()?;
        Some(self.apps[i].key.clone())
    }

    pub(crate) fn preview_update(&mut self, now: Instant) {
        // Nothing may replace the popup that holds a drag.
        if self.preview.dragged() {
            return;
        }
        if self.preview.view.as_mut().and_then(|v| v.volume.as_mut()).is_some_and(|v| v.expire(now)) {
            self.preview_repaint();
        }
        let over = self.hovered().filter(|_| self.menu.is_none());
        let windows = self.preview.hover.open().and_then(|k| self.index_of(k)).is_some_and(|i| self.windows_of(i).next().is_some());
        self.preview.hover.update(over.as_deref(), self.preview.inside, self.held, windows, now);
        let open = self.preview.hover.open().map(str::to_string);
        if open.as_deref() != self.preview.view.as_ref().map(|v| v.key.as_str()) {
            match open {
                Some(key) => self.preview_show(key),
                None => self.preview_close(),
            }
        }
    }

    fn preview_close(&mut self) {
        // A drag still on ends here, changing nothing.
        self.haul.cancel(&self.compositor, &self.qh);
        self.preview.view = None;
        self.preview.inside = false;
        self.preview.generation += 1;
    }

    /// A click, or a right click: gone until the pointer leaves the icon.
    pub(crate) fn preview_dismiss(&mut self) {
        let over = self.hovered();
        self.preview.hover.dismiss(over.as_deref());
        self.preview_close();
    }

    /// Put the popup for `key` beside its icon, replacing any other.
    fn preview_show(&mut self, key: String) {
        let old = self.preview.view.take();
        self.preview.generation += 1;
        self.preview.inside = false;
        let Some(i) = self.index_of(&key) else { return };
        let uuids: Vec<String> = self.windows_of(i).map(|w| w.uuid.clone()).collect();
        let Some(xdg) = &self.xdg else { return };
        let zoom = self.geo.zoom;
        let width = self.screen().and_then(|s| s.logical_size).map_or(1280, |s| s.0);
        let layout = Cards::new(uuids.len(), zoom, width);
        let (w, h) = layout.size();
        let Ok(positioner) = XdgPositioner::new(xdg) else { return };
        positioner.set_size(w - layout.margin * 2, h - layout.margin * 2);
        let icon = (self.geo.icon_center(i) as i32).clamp(0, self.geo.surface_size().0 - 1);
        let (row, anchor, gravity, away) = Self::popup_side(&self.geo);
        positioner.set_anchor_rect(icon, row, 1, 1);
        positioner.set_anchor(anchor);
        positioner.set_gravity(gravity);
        positioner.set_offset(0, (away * 8.0 * zoom).round() as i32);
        positioner.set_constraint_adjustment(ConstraintAdjustment::SlideX | ConstraintAdjustment::FlipY);
        let surface = self.compositor.create_surface(&self.qh);
        let effect = self.effects.get_background_effect(&surface, &self.qh).ok();
        // No grab: the pill keeps taking input.
        let Ok(popup) = Popup::from_surface(None, &positioner, &self.qh, surface, xdg) else { return };
        let Ok(pool) = SlotPool::new((w * h * 4) as usize * (self.scale * self.scale) as usize, &self.shm) else { return };
        self.layer.get_popup(popup.xdg_popup());
        popup.xdg_surface().set_window_geometry(layout.margin, layout.margin, w - layout.margin * 2, h - layout.margin * 2);
        popup.wl_surface().commit();
        // Pictures already taken stay, and switching apps does not fade again.
        let (mut pictures, alpha) = old.map_or((HashMap::new(), 0.0), |mut v| (std::mem::take(&mut v.pictures), v.alpha));
        pictures.retain(|uuid, _| uuids.contains(uuid));
        let alpha = if self.theme.animate { alpha } else { 1.0 };
        let font = Font::load(&self.theme.font);
        let scale = self.scale;
        let glyph = self.catalog.icon("window-close-symbolic").and_then(|p| close_glyph(&p, (16.0 * zoom).round() as u32 * scale));
        self.preview.view = Some(View { popup, effect, pool, layout, key, uuids, pictures, font, glyph, volume: None, wheel: 0.0, painted: None, scale, alpha, last_frame: None, frame_pending: false, configured: false, icon, anchor: w / 2 - layout.margin, hover: None, pressed: None, from: (0.0, 0.0), dragged: false, at: (0, 0), pointer: (0.0, 0.0) });
        self.preview_capture();
    }

    /// Ask for the pictures the shown cards are missing.
    fn preview_capture(&mut self) {
        let Some(view) = &self.preview.view else { return };
        let wanted: Vec<String> = view
            .uuids
            .iter()
            .take(view.layout.shown)
            .filter(|u| !view.pictures.contains_key(*u) && self.windows.list.iter().any(|w| &w.uuid == *u && !w.minimized))
            .cloned()
            .collect();
        if !wanted.is_empty() && !self.preview.refused && let Ok(waker) = self.preview.waker.try_clone() {
            let max = (view.layout.thumb.0 as u32 * view.scale, view.layout.thumb.1 as u32 * view.scale);
            capture::spawn(wanted, max, self.preview.generation, self.preview.to.clone(), waker);
        }
    }

    /// Windows came, went or changed while the preview is open.
    pub(crate) fn preview_windows_changed(&mut self) {
        let Some(view) = &self.preview.view else { return };
        if view.dragged {
            if self.haul.carried().is_some_and(|c| !self.windows.list.iter().any(|w| w.uuid == c && w.shown())) {
                self.haul.cancel(&self.compositor, &self.qh);
            }
            return;
        }
        let (key, uuids) = (view.key.clone(), view.uuids.clone());
        let now: Vec<String> = self.index_of(&key).map(|i| self.windows_of(i).map(|w| w.uuid.clone()).collect()).unwrap_or_default();
        if now.is_empty() {
            self.preview_close();
        } else if now.iter().any(|u| !uuids.contains(u)) {
            self.preview_show(key);
        } else {
            // A title, which one is active, or windows gone: the popup stays where it is.
            if let Some(view) = &mut self.preview.view
                && now.len() != uuids.len()
            {
                view.layout = view.layout.after_closing(now.len());
                view.pictures.retain(|uuid, _| now.contains(uuid));
                view.hover = view.layout.hit(view.pointer.0, view.pointer.1);
                view.uuids = now;
                self.preview.hover.shrank = self.preview.inside;
                self.preview_capture();
            }
            self.preview_repaint();
        }
    }

    pub(crate) fn preview_captured(&mut self) {
        let mut buffer = [0; 64];
        while (&self.preview.wake).read(&mut buffer).is_ok_and(|n| n > 0) {}
        let mut arrived = false;
        while let Ok(shot) = self.preview.shots.try_recv() {
            match shot.picture {
                Ok(picture) => {
                    if let Some(view) = &mut self.preview.view
                        && shot.generation == self.preview.generation
                    {
                        view.pictures.insert(shot.uuid, picture);
                        arrived = true;
                    }
                }
                // Cards keep their icon; the refusal is only said once.
                Err(e) => {
                    if !self.preview.refused {
                        eprintln!("smooth-linux: cannot capture windows: {e}");
                    }
                    self.preview.refused |= e.contains("NoAuthorized");
                }
            }
        }
        if arrived {
            self.preview_repaint();
        }
    }

    pub(crate) fn preview_repaint(&mut self) {
        if let Some(view) = &mut self.preview.view {
            view.painted = None;
        }
        self.preview_draw();
    }

    pub(crate) fn preview_configured(&mut self, at: (i32, i32)) {
        if let Some(view) = &mut self.preview.view {
            view.configured = true;
            view.anchor = view.icon - at.0;
            view.at = at;
        }
        self.preview_draw();
    }

    pub(crate) fn preview_frame(&mut self, surface: &wl_surface::WlSurface, time: u32) {
        let Some(view) = self.preview.view.as_mut().filter(|v| v.popup.wl_surface() == surface) else { return };
        view.frame_pending = false;
        let dt = view.last_frame.map_or(0.008, |last| (time.wrapping_sub(last) as f32 / 1000.0).min(0.034));
        view.last_frame = Some(time);
        view.alpha = if view.dragged { (view.alpha - dt / FADE).max(0.0) } else { (view.alpha + dt / FADE).min(1.0) };
        let fading = view.dragged && view.alpha > 0.0;
        if view.volume.is_some() {
            view.painted = None;
        }
        if view.layout.loose() {
            view.shrink(|a, b| crate::launcher::magnify::ease(a, b, dt));
        } else if !fading {
            view.last_frame = None;
        }
        self.preview_draw();
    }

    fn preview_draw(&mut self) {
        let blur = self.blurs();
        let look = self.look(blur);
        let animate = self.theme.animate;
        let Some(view) = self.preview.view.as_mut().filter(|v| v.configured) else { return };
        if !animate && view.layout.loose() {
            view.shrink(|_, to| to);
        }
        if view.volume.as_mut().is_some_and(|v| v.gone(Instant::now())) {
            view.volume = None;
            view.painted = None;
        }
        let moving = view.layout.loose() || view.volume.as_ref().is_some_and(Overlay::moving);
        if view.painted.is_none() {
            let i = self.apps.iter().position(|a| a.key == view.key);
            let icon = i.and_then(|i| plain_icon(&self.apps[i]));
            let launchable = i.is_some_and(|i| self.apps[i].path.is_some() && self.launches.opening(&view.key).is_none());
            let cards: Vec<Card> = view
                .uuids
                .iter()
                .enumerate()
                .take(view.layout.shown)
                .map(|(n, uuid)| {
                    let window = self.windows.list.iter().find(|w| &w.uuid == uuid);
                    let close = match (view.hover == Some(Hit::Close(n)), &view.pressed) {
                        (true, Some(Target::Close(p))) if p == uuid => Button::Pressed,
                        (true, _) => Button::Hover,
                        _ => Button::Rest,
                    };
                    Card { close, title: window.map_or("", |w| &w.title), active: window.is_some_and(|w| w.active), picture: view.pictures.get(uuid) }
                })
                .collect();
            let style = Style { icon: icon.as_ref(), font: view.font.as_ref(), glyph: view.glyph.as_ref(), accent: self.theme.accent, negative: self.theme.negative };
            view.painted = render(view.layout, &cards, style, &look, view.scale, view.hover, launchable).map(|mut p| {
                if let Some(volume) = &view.volume
                    && let Some(n) = view.uuids.iter().take(view.layout.shown).position(|u| u == volume.uuid())
                {
                    volume.paint(&mut p, view.layout.picture(view.layout.card(n)), view.layout.zoom, view.scale, view.font.as_ref(), self.theme.accent);
                }
                swap_red_blue(p.data_mut());
                p
            });
        }
        // While a frame is pending, the next one picks the change up.
        if view.frame_pending {
            return;
        }
        let Some(painted) = &view.painted else { return };
        let (w, h) = (painted.width() as i32, painted.height() as i32);
        let Ok((buffer, canvas)) = view.pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888) else { return };
        let fade = (view.alpha * 256.0) as u32;
        if fade >= 256 {
            canvas[..painted.data().len()].copy_from_slice(painted.data());
        } else {
            for (to, &from) in canvas.iter_mut().zip(painted.data()) {
                *to = ((u32::from(from) * fade) >> 8) as u8;
            }
        }
        let surface = view.popup.wl_surface();
        let [px, py, pw, ph] = view.layout.panel();
        if let Ok(card) = Region::new(&self.compositor) {
            for [x, y, w, h] in draw::rounded_rows([px, py, pw, ph], (10.0 * view.layout.zoom).round() as i32) {
                card.add(x, y, w, h);
            }
            surface.set_input_region(Some(card.wl_region()));
            if let Some(effect) = &view.effect {
                effect.set_blur_region((blur && !view.dragged).then(|| card.wl_region()));
            }
        }
        surface.set_buffer_scale(view.scale as i32);
        surface.damage_buffer(0, 0, w, h);
        if view.alpha != if view.dragged { 0.0 } else { 1.0 } || moving {
            surface.frame(&self.qh, FrameCallbackData(surface.clone()));
            view.frame_pending = true;
        }
        if buffer.attach_to(surface).is_ok() {
            surface.commit();
        }
    }

    pub(crate) fn preview_pointer(&mut self, conn: &Connection, event: &PointerEvent) {
        let Some(view) = &mut self.preview.view else { return };
        if view.dragged {
            return self.haul_pointer(event);
        }
        if let (PointerEventKind::Motion { .. }, Some(Target::Card(uuid))) = (&event.kind, &view.pressed)
            && crate::panels::haul::hauls(view.from, event.position, self.geo.zoom)
        {
            let uuid = uuid.clone();
            view.pressed = None;
            if self.haul_start(&uuid, event.position) {
                return self.set_cursor(conn, CursorIcon::Grabbing);
            }
        }
        let Some(view) = &mut self.preview.view else { return };
        let leaving = matches!(event.kind, PointerEventKind::Leave { .. });
        let hit = view.layout.hit(event.position.0, event.position.1).filter(|_| !leaving);
        self.preview.inside = !leaving;
        let changed = view.hover != hit;
        view.hover = hit;
        view.pointer = event.position;
        if matches!(event.kind, PointerEventKind::Motion { .. }) {
            self.preview.hover.shrank = false;
        }
        let target = hit.and_then(|h| Target::of(h, &view.uuids));
        let mut chosen = None;
        match event.kind {
            PointerEventKind::Press { button: BTN_RIGHT, .. } => return self.preview_dismiss(),
            PointerEventKind::Press { button: BTN_LEFT, .. } => (view.pressed, view.from) = (target, event.position),
            PointerEventKind::Release { button: BTN_LEFT, serial, .. } => {
                chosen = view.pressed.take().filter(|p| target.as_ref() == Some(p)).map(|p| (p, serial));
            }
            PointerEventKind::Enter { .. } => self.cursor = None,
            PointerEventKind::Axis { vertical, .. } => return self.preview_wheel(hit, vertical),
            _ => {}
        }
        // The close button looks pressed while it is.
        let pressing = matches!(event.kind, PointerEventKind::Press { .. } | PointerEventKind::Release { .. }) && matches!(hit, Some(Hit::Close(_)));
        if let Some((target, serial)) = chosen {
            let key = view.key.clone();
            let window = |windows: &crate::Windows, uuid: &str| windows.list.iter().position(|w| w.uuid == uuid);
            match target {
                // A polite request; the card goes when the window does.
                Target::Close(uuid) => {
                    if let Some(i) = window(&self.windows, &uuid) {
                        self.windows.list[i].close();
                    }
                }
                Target::Card(uuid) => {
                    self.preview_dismiss();
                    if let Some(i) = window(&self.windows, &uuid) {
                        self.windows.list[i].activate();
                    }
                }
                Target::New => {
                    self.preview_dismiss();
                    if let Some(i) = self.index_of(&key) {
                        self.launch(i, serial, true);
                    }
                }
            }
            return;
        }
        if !leaving {
            self.set_cursor(conn, if hit.is_some() { CursorIcon::Pointer } else { CursorIcon::Default });
        }
        if changed || pressing {
            self.preview_repaint();
        }
    }

    /// The wheel over a card, with the volume modifier held: that app's own volume.
    fn preview_wheel(&mut self, hit: Option<Hit>, scroll: AxisScroll) {
        let held = self.panel.modifiers;
        let held = match self.config.get(Key::VolumeModifier).round() as u8 {
            1 => held.alt,
            2 => held.shift,
            _ => held.ctrl,
        };
        let animate = self.theme.animate;
        let Some(system) = &self.system else { return };
        let Some(view) = &mut self.preview.view else { return };
        let Some(Hit::Card(n) | Hit::Close(n)) = hit.filter(|_| held) else { return };
        let Some(uuid) = view.uuids.get(n).cloned() else { return };
        // Scrolling down is positive.
        view.wheel -= if scroll.value120 != 0 { scroll.value120 as f32 / 120.0 } else { (scroll.absolute / 15.0) as f32 };
        let whole = view.wheel.trunc();
        view.wheel -= whole;
        if whole == 0.0 {
            return;
        }
        let Some(i) = self.apps.iter().position(|a| a.key == view.key) else { return };
        let windows: Vec<&crate::services::windows::Window> = self.windows.list.iter().filter(|w| view.uuids.contains(&w.uuid)).collect();
        let pids: Vec<u32> = windows.iter().map(|w| w.pid).filter(|&p| p != 0).collect();
        let stem = self.apps[i].names.stem.as_str();
        let names: Vec<&str> = windows.iter().flat_map(|w| [w.app_id.as_str(), w.resource.as_str()]).chain([stem]).collect();
        let streams = system.state().sound.as_ref().map_or(&[][..], |s| &s.streams);
        let matched = volume::matching(streams, &pids, &names, volume::parent);
        // The levels it set stand until the bar goes: what is read back lags behind the wheel.
        let mut overlay = view.volume.take().filter(|v| v.uuid() == uuid).unwrap_or_else(|| Overlay::new(uuid, animate));
        for command in overlay.scroll(&matched, whole, Instant::now()) {
            system.send(command);
        }
        view.volume = Some(overlay);
        self.preview_repaint();
    }

    /// Where the popup's surface starts, on all the screens together.
    fn preview_origin(&self) -> Option<(f64, f64)> {
        let view = self.preview.view.as_ref()?;
        let (left, top) = self.screen()?.logical_position?;
        // The bar's surface, from where its capsule is on the screen and in the surface.
        let on_screen = self.pill_rect_in(crate::pills::place::BAR, self.geo);
        let (x, y) = self.geo.origin();
        let margin = view.layout.margin;
        Some((f64::from(left + on_screen[0] - x + view.at.0 - margin), f64::from(top + on_screen[1] - y + view.at.1 - margin)))
    }

    /// Take the card of `uuid` out of the preview; false when it cannot be carried.
    fn haul_start(&mut self, uuid: &str, pointer: (f64, f64)) -> bool {
        let Some(origin) = self.preview_origin() else { return false };
        let blur = self.blurs();
        let look = self.look(blur);
        let Some(view) = &self.preview.view else { return false };
        let Some(i) = view.uuids.iter().position(|u| u == uuid) else { return false };
        let Some(window) = self.windows.list.iter().find(|w| w.uuid == uuid) else { return false };
        let icon = self.index_of(&view.key).and_then(|i| plain_icon(&self.apps[i]));
        let card = Card { close: Button::Rest, title: &window.title, active: window.active, picture: view.pictures.get(uuid) };
        let style = Style { icon: icon.as_ref(), font: view.font.as_ref(), glyph: view.glyph.as_ref(), accent: self.theme.accent, negative: self.theme.negative };
        let Some(card) = lone_card(view.layout, &card, style, &look, view.scale) else { return false };
        let [x, y, ..] = view.layout.card(i);
        let [px, py, pw, ph] = view.layout.panel();
        let mut blockers = self.link.pills();
        blockers.push([origin.0 as i32 + px, origin.1 as i32 + py, pw, ph]);
        let outputs = self
            .outputs
            .outputs()
            .filter_map(|output| {
                let info = self.outputs.info(&output)?;
                let ((x, y), (w, h)) = (info.logical_position?, info.logical_size?);
                Some(crate::panels::haul::Output { output, name: info.name, rect: [x, y, w, h], scale: info.scale_factor.max(1) as u32 })
            })
            .collect();
        let cargo = crate::panels::haul::Cargo {
            uuid: uuid.to_string(),
            card,
            grip: (view.from.0 - f64::from(x), view.from.1 - f64::from(y)),
            at: (origin.0 + pointer.0, origin.1 + pointer.1),
            window: window.rect(),
            blockers,
        };
        let effect = |surface: &wl_surface::WlSurface| blur.then(|| self.effects.get_background_effect(surface, &self.qh).ok()).flatten();
        if !self.haul.take(cargo, outputs, (&self.compositor, &self.layer_shell, &self.shm), effect, &self.qh, (self.theme.animate, self.theme.accent)) {
            return false;
        }
        if let Some(view) = &mut self.preview.view {
            view.dragged = true;
            // Nothing would ever end its time while the drag is on.
            view.volume = None;
            view.painted = None;
            if !self.theme.animate {
                view.alpha = 0.0;
            }
        }
        self.preview_draw();
        true
    }

    /// The pointer while it drags a card: a right click calls it off, letting go drops it.
    fn haul_pointer(&mut self, event: &PointerEvent) {
        let Some(origin) = self.preview_origin() else { return self.preview_dismiss() };
        let at = (origin.0 + event.position.0, origin.1 + event.position.1);
        match event.kind {
            PointerEventKind::Motion { .. } => self.haul.follow(at, &self.compositor, &self.qh),
            // The popup stays, unseen, until the left button is up.
            PointerEventKind::Press { button: BTN_RIGHT, .. } => self.haul.cancel(&self.compositor, &self.qh),
            PointerEventKind::Release { button: BTN_LEFT, .. } => {
                self.haul.follow(at, &self.compositor, &self.qh);
                if let Some(to) = self.haul.release(&self.compositor, &self.qh)
                    && let Some(window) = self.windows.list.iter().find(|w| w.uuid == to.uuid)
                {
                    let desktop = self.windows.current(to.name.as_deref());
                    window.bring(desktop, to.crosses.then_some(&to.output));
                    window.activate();
                }
                self.preview_dismiss();
            }
            // The compositor took the pointer away.
            PointerEventKind::Leave { .. } => self.preview_dismiss(),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_after_resting_and_closes_after_the_grace() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut h = Hover::default();
        h.update(Some("a"), false, false, true, at(0));
        assert_eq!(h.deadline(), Some(at(1000)));
        h.update(Some("a"), false, false, true, at(999));
        assert_eq!(h.open(), None);
        h.update(Some("a"), false, false, true, at(1000));
        assert_eq!(h.open(), Some("a"));
        h.update(None, false, false, true, at(1600));
        assert_eq!(h.deadline(), Some(at(1900)));
        h.update(None, true, false, true, at(1700));
        assert_eq!((h.open(), h.deadline()), (Some("a"), None), "reached the preview");
        h.update(Some("b"), false, false, true, at(1800));
        assert_eq!(h.open(), Some("b"), "switches at once");
        h.update(None, false, false, true, at(2000));
        h.update(None, false, false, true, at(2300));
        assert_eq!(h.open(), None);
    }

    #[test]
    fn a_click_keeps_it_closed_and_it_needs_windows_and_no_button() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut h = Hover::default();
        h.update(Some("a"), false, true, true, at(0));
        assert_eq!(h.deadline(), None, "a held button does not rest");
        h.update(Some("a"), false, false, true, at(10));
        h.update(Some("a"), false, false, true, at(1600));
        h.dismiss(Some("a"));
        h.update(Some("a"), false, false, true, at(1700));
        h.update(Some("a"), false, false, true, at(9000));
        assert_eq!(h.open(), None);
        h.update(None, false, false, false, at(9100));
        h.update(Some("a"), false, false, true, at(9200));
        h.update(Some("a"), false, false, true, at(10700));
        assert_eq!(h.open(), Some("a"));
        h.update(Some("a"), false, false, false, at(10800));
        assert_eq!(h.open(), None, "its windows went away");
    }

    #[test]
    fn cards_shrink_then_get_counted() {
        let one = Cards::new(1, 1.0, 1920);
        assert_eq!((one.shown, one.more, one.thumb), (1, 0, (140, 88)));
        let [x, y, w, h] = one.card(0);
        assert_eq!(one.hit(f64::from(x + w / 2), f64::from(y + h / 2)), Some(Hit::Card(0)));
        let [px, py, pw, ph] = one.plus();
        assert_eq!(one.hit(f64::from(px + pw / 2), f64::from(py + ph / 2)), Some(Hit::New));
        assert_eq!(one.hit(0.0, 0.0), None);
        for n in [2, 8, 12, 40] {
            let cards = Cards::new(n, 1.0, 1280);
            assert!(cards.size().0 <= 1280, "{n}: {cards:?}");
            assert_eq!(cards.shown + cards.more, n);
            assert!(cards.thumb.0 >= 90);
        }
        assert!(Cards::new(8, 1.0, 1280).thumb.0 <= 140);
        assert!(Cards::new(40, 1.0, 1280).more > 0);
    }

    #[test]
    fn the_title_and_close_button_sit_above_the_picture() {
        for zoom in [1.0, 1.48] {
            for n in [1, 3, 40] {
                let cards = Cards::new(n, zoom, 1280);
                let [cx, cy, cw, ch] = cards.card(0);
                let [bx, by, bw, bh] = cards.close(0);
                let [px, py, pw, ph] = cards.picture(cards.card(0));
                assert!(bw >= (24.0 * zoom) as i32 && bw == bh, "{bw}x{bh}");
                assert!(bx > cx + cw / 2 && bx + bw <= cx + cw && by >= cy, "at the right, on top");
                assert!(by + bh <= py, "clear of the picture");
                assert_eq!((px, pw, ph), (cx + (cw - pw) / 2, cards.thumb.0, cards.thumb.1));
                assert!(py + ph <= cy + ch, "the picture is at the bottom");
            }
        }
    }

    #[test]
    fn the_close_button_wins_over_its_card() {
        let cards = Cards::new(2, 1.0, 1920);
        let [x, y, w, h] = cards.close_hit(1);
        let [bx, by, bw, bh] = cards.close(1);
        assert_eq!((bw, bh), (24, 24));
        assert!(x < bx && x + w > bx + bw && y < by && y + h > by + bh);
        assert_eq!(cards.hit(f64::from(x + w / 2), f64::from(y + h / 2)), Some(Hit::Close(1)));
        let [cx, cy, cw, ch] = cards.card(1);
        assert!(x >= cx && x + w <= cx + cw && y >= cy && cy + ch > y + h, "inside its card");
        assert_eq!(cards.hit(f64::from(cx + cw / 2), f64::from(cy + ch / 2)), Some(Hit::Card(1)));
        assert_eq!(cards.hit(f64::from(cx + 10), f64::from(cy + 10)), Some(Hit::Card(1)), "the title is the card's");
    }

    #[test]
    fn a_click_stays_with_its_window_when_the_cards_move() {
        let ids = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let pressed = Target::of(Hit::Close(1), &ids(&["a", "b", "c"]));
        assert_eq!(pressed, Some(Target::Close("b".into())));
        // "a" goes before the release: the same place now holds "c".
        assert_ne!(Target::of(Hit::Close(1), &ids(&["b", "c"])), pressed);
        assert_eq!(Target::of(Hit::Close(0), &ids(&["b", "c"])), pressed);
        assert_eq!(Target::of(Hit::Card(2), &ids(&["b", "c"])), None);
        assert_ne!(Target::of(Hit::Card(0), &ids(&["b"])), pressed, "the card is not the button");
    }

    #[test]
    fn closing_a_window_shrinks_the_panel_inside_the_same_popup() {
        for n in [2, 3, 40] {
            let before = Cards::new(n, 1.0, 1280);
            let [_, _, full, _] = before.panel();
            for anchor in [0, full / 2, full] {
                let mut after = before.after_closing(n - 1);
                assert_eq!(after.panel(), before.panel(), "starts from where it was");
                let mut steps = 0;
                while after.loose() {
                    let was = after.panel()[2];
                    after.shrink(anchor, |a, b| crate::launcher::magnify::ease(a, b, 0.007));
                    let [x, _, w, _] = after.panel();
                    assert!(w < was && x >= after.margin && x + w <= after.margin + full);
                    assert_eq!((after.size(), after.thumb), (before.size(), before.thumb));
                    steps += 1;
                    assert!(steps < 200, "never settles");
                }
                assert_eq!(after.panel()[2], after.content_width());
                assert_eq!(after.shown + after.more, n - 1);
                assert_eq!(after.card(0)[0], after.panel()[0] + after.pad);
            }
        }
        // Closing another one on the way carries on from there.
        let mut cards = Cards::new(3, 1.0, 1280).after_closing(2);
        cards.shrink(200, |a, b| (a + b) / 2.0);
        let on_the_way = cards.panel();
        assert_eq!(cards.after_closing(1).panel(), on_the_way);
    }

    #[test]
    fn it_lingers_when_it_shrank_away_from_the_pointer() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut h = Hover { open: Some("a".into()), shrank: true, ..Default::default() };
        h.update(None, true, false, true, at(0));
        h.update(None, false, false, true, at(10));
        assert_eq!(h.deadline(), Some(at(1510)));
        h.update(None, true, false, true, at(500));
        h.update(None, false, false, true, at(600));
        assert_eq!(h.deadline(), Some(at(900)), "only once");
    }
}

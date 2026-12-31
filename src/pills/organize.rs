//! The overlay that arranges the pills: a picture of each over the dimmed screen, to drag or move
//! with arrows. [`Board`] is what it does, with no Wayland in it.
use crate::config::{self, Config, Key as Setting};
use crate::paint::draw::{self, Geometry, Look, Panel};
use crate::pills::meters::METERS;
use crate::pills::place::{self, Align, BAR, CLOCK, DESKTOPS, ISLAND, PILLS, Place, SYSTEM, TEMPERATURES, USAGE};
use std::rc::Rc;
use crate::screens;
use crate::paint::text::Font;
use crate::paint::ui;
use crate::{FIRST_STEP, Pill, pills::clock, launcher::magnify, swap_red_blue};
use resvg::tiny_skia::{LineCap, Paint, PathBuilder, Pixmap, PixmapMut, PixmapPaint, Stroke, Transform};
use smithay_client_toolkit::{
    compositor::{FrameCallbackData, Region},
    seat::{
        keyboard::{KeyEvent, Keysym},
        pointer::{BTN_LEFT, BTN_RIGHT, CursorIcon, PointerEvent, PointerEventKind},
    },
    shell::{
        WaylandSurface,
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerSurface},
    },
    shm::slot::{Buffer, SlotPool},
};
use wayland_client::{
    Connection,
    protocol::{wl_shm, wl_surface},
};
use wayland_protocols::ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1;

/// How far a press moves, at zoom 1, before it is a drag.
const DRAG: f32 = 8.0;
/// Seconds the backdrop takes to come and go.
const FADE: f32 = 0.16;
/// Seconds of one pulse of the drop spots.
const PULSE: f32 = 1.2;
const NAMES: [&str; PILLS] = ["Desktops", "Clock", "Taskbar", "System", "Usage", "Temperatures", "Island"];
const HINT: &str = "Drag a pill to an outlined spot, or use the arrows";
/// The card at zoom 1.
const CARD: (f32, f32) = (400.0, 128.0);

type Rect = [i32; 4];

/// The bar's sizes by which side pills it holds. All have every pill's width.
#[derive(Clone)]
pub struct Sizes {
    pub fit: Rc<dyn Fn([bool; PILLS]) -> Geometry>,
    /// Width of the screen.
    pub screen: i32,
}

impl Sizes {
    fn of(&self, with_bar: [bool; PILLS]) -> Geometry {
        (self.fit)(with_bar)
    }

    /// The side pills in the bar's surface. What the bar holds makes it smaller, and only ever
    /// gains pills, so this ends.
    pub fn joined(&self, places: [Place; PILLS]) -> [bool; PILLS] {
        let mut with_bar = [false; PILLS];
        loop {
            let geo = self.of(with_bar);
            let groups = place::groups(self.screen, places, &geo, with_bar);
            let next = std::array::from_fn(|i| i != BAR && geo.pill_width(i) > 0 && groups[i] == BAR);
            if next == with_bar {
                return with_bar;
            }
            with_bar = next;
        }
    }

    pub fn geo(&self, places: [Place; PILLS]) -> Geometry {
        self.of(self.joined(places))
    }

    fn rects(&self, places: [Place; PILLS], order: [u8; PILLS], area: (i32, i32)) -> [Rect; PILLS] {
        place::layout(area, places, &Geometry { order, ..self.geo(places) }, self.joined(places))
    }
}

/// What the overlay decides.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Choice {
    pub place: [Place; PILLS],
    pub auto: [bool; PILLS],
    /// By pill, its position from left to right.
    pub order: [u8; PILLS],
    /// Shows and hides with the other marked pills of its edge.
    pub together: [bool; PILLS],
}

impl Choice {
    const TOGETHER: [Setting; PILLS] = [Setting::DesktopsTogether, Setting::ClockTogether, Setting::BarTogether, Setting::SystemTogether, Setting::UsageTogether, Setting::TemperaturesTogether, Setting::IslandTogether];
    const AUTO: [Setting; PILLS] = [Setting::DesktopsAutoHide, Setting::ClockAutoHide, Setting::AutoHide, Setting::SystemAutoHide, Setting::UsageAutoHide, Setting::TemperaturesAutoHide, Setting::IslandAutoHide];

    pub fn read(config: &Config) -> Choice {
        Choice { place: Place::all(config), auto: Self::AUTO.map(|k| config.on(k)), order: place::order(config), together: Self::TOGETHER.map(|k| config.on(k)) }
    }

    pub fn write(self, config: &mut Config) {
        place::write_order(self.order, config);
        for pill in 0..PILLS {
            self.place[pill].write(config, pill);
            config.set(Self::AUTO[pill], f32::from(u8::from(self.auto[pill])));
            config.set(Self::TOGETHER[pill], f32::from(u8::from(self.together[pill])));
        }
    }
}

/// One arrow of the toolbar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Dir {
    Left,
    /// To the other edge.
    Flip,
    Right,
}

const ARROWS: [Dir; 3] = [Dir::Left, Dir::Flip, Dir::Right];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hit {
    Pill(usize),
    Move(Dir),
    Auto,
    Together,
    /// The toolbar or the card between their controls.
    Panel,
    Reset,
    Cancel,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Outcome {
    Done,
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    Left,
    Right,
    Up,
    Down,
    Tab,
    Auto,
    Together,
    Done,
    Cancel,
}

#[derive(Clone, Copy, Debug)]
pub struct Drag {
    pub pill: usize,
    /// Pointer minus the pill's corner when it was taken.
    grab: (f32, f32),
    at: (f32, f32),
    /// Where it goes if let go now, and the order it makes there.
    pub spot: Place,
    pub order: [u8; PILLS],
}

pub struct Toolbar {
    pub rect: Rect,
    pub arrows: [Rect; 3],
    /// The label and its switch.
    pub auto: Rect,
    pub together: Rect,
}

pub struct Card {
    pub rect: Rect,
    pub zoom: f32,
    /// Reset, Cancel, Done.
    pub buttons: [Rect; 3],
}

/// The part of `spot` beside `other`, `gap` away from it: the wider one, or all when they are apart.
fn free_of([x, y, w, h]: Rect, [ox, oy, ow, oh]: Rect, gap: i32) -> Rect {
    if x >= ox + ow + gap || ox >= x + w + gap || y >= oy + oh || oy >= y + h {
        return [x, y, w, h];
    }
    let (left, right) = (ox - gap - x, x + w - (ox + ow + gap));
    if left >= right { [x, y, left.max(0), h] } else { [x + w - right, y, right.max(0), h] }
}

fn inside([x, y, w, h]: Rect, px: f32, py: f32) -> bool {
    (x as f32..(x + w) as f32).contains(&px) && (y as f32..(y + h) as f32).contains(&py)
}

pub struct Board {
    pub sizes: Sizes,
    /// Size of the usable screen area, where the pills are placed.
    pub area: (i32, i32),
    pub now: Choice,
    pub selected: usize,
    pub hover: Option<Hit>,
    pub drag: Option<Drag>,
    /// What the button went down on, and where.
    pressed: Option<(Hit, (f32, f32))>,
    /// Width at zoom 1 of the longest pill name and of the longer switch label.
    words: (f32, f32),
}

impl Board {
    pub fn new(sizes: Sizes, area: (i32, i32), now: Choice, words: (f32, f32)) -> Board {
        Board { sizes, area, now, selected: CLOCK, hover: None, drag: None, pressed: None, words }
    }

    pub fn zoom(&self) -> f32 {
        self.sizes.geo(self.now.place).zoom
    }

    /// The places as shown: with the dragged pill on the spot it would take.
    pub fn places(&self) -> [Place; PILLS] {
        let mut places = self.now.place;
        if let Some(drag) = self.drag {
            places[drag.pill] = drag.spot;
        }
        places
    }

    /// The order as shown, like [`Board::places`].
    fn order(&self) -> [u8; PILLS] {
        self.drag.map_or(self.now.order, |drag| drag.order)
    }

    /// Every pill's place on the screen as shown, the dragged one where it would land.
    fn landing(&self) -> [Rect; PILLS] {
        self.sizes.rects(self.places(), self.order(), self.area)
    }

    /// The pills beside `pill` when the pills are at `places`, from left to right.
    fn beside(&self, places: [Place; PILLS], pill: usize) -> Vec<usize> {
        let geo = self.sizes.geo(places);
        let groups = place::groups(self.sizes.screen, places, &geo, self.sizes.joined(places));
        let widths = place::widths(&geo);
        place::in_order(self.now.order).into_iter().filter(|&i| i != pill && groups[i] == groups[pill] && widths[i] > 0).collect()
    }

    /// Where each pill is heading. A dragged one follows the pointer; the others make room.
    pub fn rects(&self) -> [Rect; PILLS] {
        let mut rects = self.landing();
        if let Some(drag) = self.drag {
            let r = &mut rects[drag.pill];
            (r[0], r[1]) = ((drag.at.0 - drag.grab.0).round() as i32, (drag.at.1 - drag.grab.1).round() as i32);
        }
        rects
    }

    /// The rectangle of pill `pill` on each of the six spots.
    pub fn spots(&self, pill: usize) -> [(Place, Rect); 6] {
        Place::ALL.map(|spot| {
            let mut places = self.now.place;
            places[pill] = spot;
            let order = self.drag.filter(|d| d.spot == spot).map_or(self.now.order, |d| d.order);
            (spot, self.sizes.rects(places, order, self.area)[pill])
        })
    }

    /// Whether `pill` is in the bar's surface, the bar included, and so hides with it.
    fn with_bar(&self, pill: usize) -> bool {
        pill == BAR || self.sizes.joined(self.now.place)[pill]
    }

    /// Whether `pill` hides by itself; in the bar's surface the bar's setting rules.
    pub fn auto_of(&self, pill: usize) -> bool {
        self.now.auto[if self.with_bar(pill) { BAR } else { pill }]
    }

    /// Whether `pill` hides with the others marked on its edge; in the bar's surface as the bar.
    pub fn together_of(&self, pill: usize) -> bool {
        self.now.together[if self.with_bar(pill) { BAR } else { pill }]
    }

    /// `pill`, and with it the rest of the bar's surface when it is in it.
    fn with_it(&self, pill: usize) -> Vec<usize> {
        if self.with_bar(pill) { (0..PILLS).filter(|&i| self.with_bar(i)).collect() } else { vec![pill] }
    }

    fn toggle_auto(&mut self) {
        let on = !self.auto_of(self.selected);
        let mut pills = self.with_it(self.selected);
        if self.together_of(self.selected) {
            let top = self.now.place[self.selected].top;
            let marked = (0..PILLS).filter(|&i| self.together_of(i) && self.now.place[i].top == top);
            pills.extend(marked.flat_map(|i| self.with_it(i)));
        }
        pills.into_iter().for_each(|i| self.now.auto[i] = on);
    }

    fn toggle_together(&mut self) {
        let on = !self.together_of(self.selected);
        self.with_it(self.selected).into_iter().for_each(|i| self.now.together[i] = on);
    }

    /// The choice after moving `pill`, or `None` when it has nowhere to go that way: past one pill
    /// beside it, or from the end of its group to the next spot.
    pub fn moved(&self, pill: usize, dir: Dir) -> Option<Choice> {
        let mut next = self.now;
        if dir == Dir::Flip {
            next.place[pill].top = !next.place[pill].top;
            return Some(next);
        }
        let right = dir == Dir::Right;
        let others = self.beside(next.place, pill);
        let at = others.iter().filter(|&&i| next.order[i] < next.order[pill]).count();
        if if right { at < others.len() } else { at > 0 } {
            next.order = place::inserted(next.order, pill, &others, if right { at + 1 } else { at - 1 });
            return Some(next);
        }
        let here = self.sizes.rects(self.now.place, self.now.order, self.area)[pill];
        loop {
            next.place[pill] = next.place[pill].beside(right)?;
            let there = self.beside(next.place, pill);
            // In at the near end; still in the same group, it stays at the far one.
            next.order = if there == others { self.now.order } else { place::inserted(self.now.order, pill, &there, if right { 0 } else { there.len() }) };
            // Past sides that would leave it where it is, joined as before.
            if self.sizes.rects(next.place, next.order, self.area)[pill] != here {
                return Some(next);
            }
        }
    }

    fn move_selected(&mut self, dir: Dir) {
        if let Some(next) = self.moved(self.selected, dir) {
            self.now = next;
        }
    }

    /// Beside the selected pill, on the side away from its edge.
    pub fn toolbar(&self) -> Toolbar {
        let z = self.zoom();
        let px = |v: f32| (v * z).round() as i32;
        let (name, label) = (px(self.words.0), px(self.words.1));
        let (arrow, pad, h) = (px(28.0), px(10.0), px(40.0));
        let auto = label + px(8.0) + px(34.0);
        let w = pad + name + pad + arrow * 3 + px(2.0) * 2 + (px(12.0) + auto) * 2 + pad;
        let [x, y, pw, ph] = self.landing()[self.selected];
        let left = (x + pw / 2 - w / 2).clamp(px(8.0), (self.area.0 - w - px(8.0)).max(px(8.0)));
        let top = if self.places()[self.selected].top { y + ph + px(8.0) } else { y - px(8.0) - h };
        let first = left + pad + name + pad;
        let row = top + (h - arrow) / 2;
        let arrows = [0, 1, 2].map(|i| [first + (arrow + px(2.0)) * i, row, arrow, arrow]);
        let after = first + arrow * 3 + px(2.0) * 2 + px(12.0);
        Toolbar { rect: [left, top, w, h], arrows, auto: [after, row, auto, arrow], together: [after + auto + px(12.0), row, auto, arrow] }
    }

    /// The corner radius of a pill `height` high: the smaller ones are those apart from the bar.
    fn radius(&self, height: i32) -> i32 {
        let geo = self.sizes.geo(self.now.place);
        if height < geo.height { geo.side(true).radius } else { geo.radius }
    }

    /// In the middle, small enough to stay clear of pills and toolbars at both edges.
    pub fn card(&self) -> Card {
        let geo = self.sizes.geo(self.now.place);
        let reserve = geo.gap + geo.height + (56.0 * geo.zoom).round() as i32;
        let room = ((self.area.1 - reserve * 2) as f32 / CARD.1).min((self.area.0 - 16) as f32 / CARD.0);
        let z = geo.zoom.min(room).max(0.5);
        let px = |v: f32| (v * z).round() as i32;
        let (w, h) = (px(CARD.0), px(CARD.1));
        let (x, y) = ((self.area.0 - w) / 2, (self.area.1 - h) / 2);
        let (bw, space) = (px(100.0), px(12.0));
        let first = x + (w - bw * 3 - space * 2) / 2;
        Card { rect: [x, y, w, h], zoom: z, buttons: [0, 1, 2].map(|i| [first + (bw + space) * i, y + px(80.0), bw, px(30.0)]) }
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        let tool = self.toolbar();
        if inside(tool.rect, x, y) {
            let arrow = (0..3).find(|&i| inside(tool.arrows[i], x, y)).map(|i| Hit::Move(ARROWS[i]));
            let switch = || [(tool.auto, Hit::Auto), (tool.together, Hit::Together)].into_iter().find(|s| inside(s.0, x, y)).map(|s| s.1);
            return arrow.or_else(switch).or(Some(Hit::Panel));
        }
        let rects = self.rects();
        if let Some(pill) = [BAR, CLOCK, SYSTEM, DESKTOPS, USAGE, TEMPERATURES, ISLAND].into_iter().find(|&i| inside(rects[i], x, y)) {
            return Some(Hit::Pill(pill));
        }
        let card = self.card();
        let button = (0..3).find(|&i| inside(card.buttons[i], x, y)).map(|i| [Hit::Reset, Hit::Cancel, Hit::Done][i]);
        button.or_else(|| inside(card.rect, x, y).then_some(Hit::Panel))
    }

    pub fn motion(&mut self, x: f32, y: f32) {
        if let Some((Hit::Pill(pill), from)) = self.pressed
            && self.drag.is_none()
            && (x - from.0).hypot(y - from.1) > DRAG * self.zoom()
        {
            let [px, py, ..] = self.rects()[pill];
            self.drag = Some(Drag { pill, grab: (from.0 - px as f32, from.1 - py as f32), at: (x, y), spot: self.now.place[pill], order: self.now.order });
        }
        if let Some(mut drag) = self.drag {
            drag.at = (x, y);
            let here = self.sizes.rects(self.now.place, self.now.order, self.area)[drag.pill];
            let [_, _, w, h] = here;
            let centre = (x - drag.grab.0 + w as f32 / 2.0, y - drag.grab.1 + h as f32 / 2.0);
            let away = |[sx, sy, sw, sh]: Rect| (sx as f32 + sw as f32 / 2.0 - centre.0).hypot(sy as f32 + sh as f32 / 2.0 - centre.1);
            // The nearest spot and position in it; where it is now wins a tie. All go by what is
            // chosen, not by what shows, so a still pointer keeps its answer.
            let mut best = (self.now.place[drag.pill], self.now.order, away(here));
            for spot in Place::ALL {
                let mut places = self.now.place;
                places[drag.pill] = spot;
                let others = self.beside(places, drag.pill);
                for k in 0..=others.len() {
                    let order = place::inserted(self.now.order, drag.pill, &others, k);
                    let far = away(self.sizes.rects(places, order, self.area)[drag.pill]);
                    if far < best.2 {
                        best = (spot, order, far);
                    }
                }
            }
            (drag.spot, drag.order) = (best.0, best.1);
            self.drag = Some(drag);
            self.hover = None;
        } else {
            self.hover = self.hit(x, y);
            if let (Some(Hit::Pill(pill)), None) = (self.hover, self.pressed) {
                self.selected = pill;
            }
        }
    }

    pub fn press(&mut self, x: f32, y: f32) {
        self.hover = self.hit(x, y);
        self.pressed = self.hover.map(|h| (h, (x, y)));
        if let Some(Hit::Pill(pill)) = self.hover {
            self.selected = pill;
        }
    }

    pub fn release(&mut self, x: f32, y: f32) -> Option<Outcome> {
        let pressed = self.pressed.take();
        if let Some(drag) = self.drag.take() {
            (self.now.place[drag.pill], self.now.order) = (drag.spot, drag.order);
            self.hover = self.hit(x, y);
            return None;
        }
        let hit = self.hit(x, y);
        let outcome = pressed.filter(|p| Some(p.0) == hit).and_then(|(hit, _)| self.act(hit));
        // Whatever moved is now under the pointer or not.
        self.hover = self.hit(x, y);
        outcome
    }

    fn act(&mut self, hit: Hit) -> Option<Outcome> {
        match hit {
            Hit::Move(dir) => self.move_selected(dir),
            Hit::Auto => self.toggle_auto(),
            Hit::Together => self.toggle_together(),
            Hit::Reset => self.now = Choice::read(&Config::default()),
            Hit::Cancel => return Some(Outcome::Cancel),
            Hit::Done => return Some(Outcome::Done),
            Hit::Pill(_) | Hit::Panel => {}
        }
        None
    }

    /// Put a dragged pill back; false when nothing was dragged.
    pub fn cancel_drag(&mut self) -> bool {
        self.pressed = None;
        self.drag.take().is_some()
    }

    pub fn key(&mut self, key: Key) -> Option<Outcome> {
        if self.drag.is_some() {
            if key == Key::Cancel {
                self.cancel_drag();
            }
            return None;
        }
        let top = self.now.place[self.selected].top;
        match key {
            Key::Left => self.move_selected(Dir::Left),
            Key::Right => self.move_selected(Dir::Right),
            Key::Up if !top => self.move_selected(Dir::Flip),
            Key::Down if top => self.move_selected(Dir::Flip),
            Key::Up | Key::Down => {}
            // Past a pill there is none of.
            Key::Tab => {
                let widths = self.rects().map(|r| r[2]);
                let next = (1..PILLS).map(|n| (self.selected + n) % PILLS).find(|&i| widths[i] > 0);
                self.selected = next.unwrap_or(self.selected);
            }
            Key::Auto => self.toggle_auto(),
            Key::Together => self.toggle_together(),
            Key::Done => return Some(Outcome::Done),
            Key::Cancel => return Some(Outcome::Cancel),
        }
        None
    }
}

/// Everything that moves, on its way to where the board wants it.
struct Motion {
    pills: [[f32; 2]; PILLS],
    lift: [f32; PILLS],
    toolbar: [f32; 2],
    toolbar_alpha: f32,
    spots_alpha: f32,
    /// Opacity of all but the pills.
    fade: f32,
    /// Seconds into the pulse of the drop spots.
    phase: f32,
}

/// The edges of the bar and of the system pill, whose arrow points away from it, and what the
/// bar holds.
type PictureKey = (bool, bool, [bool; PILLS]);

pub struct Open {
    layer: LayerSurface,
    effect: Option<ExtBackgroundEffectSurfaceV1>,
    pool: SlotPool,
    board: Board,
    motion: Motion,
    /// The pill whose spots show, also while they fade.
    dragged: usize,
    scale: u32,
    configured: bool,
    /// Every frame drawn waits for its callback: a fast mouse would fill the memory with buffers.
    frame_pending: bool,
    /// Something changed while waiting.
    dirty: bool,
    last_frame: Option<u32>,
    /// A frame is on screen, so the real pills can go.
    shown: bool,
    closing: bool,
    /// The real pills are back, so ours are gone.
    handed: bool,
    /// The real pills were painted again, so the pictures may be old.
    pub stale: bool,
    fonts: (Font, Font),
    /// The pills, painted for these edges and this joining.
    pictures: Option<(PictureKey, [Pixmap; PILLS])>,
    /// The frame being composed, in RGBA, the fade of its backdrop and what is over it.
    canvas: Option<(Pixmap, f32, Vec<Rect>)>,
    /// Buffers to use again, each with the same about what it holds.
    buffers: Vec<(Buffer, f32, Vec<Rect>)>,
    /// The same about the frame on screen.
    last: (f32, Vec<Rect>),
    blurred: Option<Vec<Rect>>,
}

impl Open {
    fn toward(&self) -> (f32, f32) {
        let fade = if self.handed { 0.0 } else { 1.0 };
        (fade, if self.board.drag.is_some() || self.closing { 0.0 } else { 1.0 })
    }

    /// The pills are where they were asked to be.
    fn arrived(&self) -> bool {
        self.board.rects().iter().zip(&self.motion.pills).all(|(r, p)| *p == [r[0] as f32, r[1] as f32])
    }

    fn settled(&self, animate: bool) -> bool {
        let (fade, toolbar) = self.toward();
        let [x, y, ..] = self.board.toolbar().rect;
        let m = &self.motion;
        let dragged = self.board.drag.map(|d| d.pill);
        self.arrived()
            && m.fade == fade
            && m.toolbar_alpha == toolbar
            && (toolbar == 0.0 || m.toolbar == [x as f32, y as f32])
            && m.spots_alpha == if dragged.is_some() { 1.0 } else { 0.0 }
            && (0..PILLS).all(|i| m.lift[i] == if dragged == Some(i) { 1.0 } else { 0.0 })
            // The spots pulse for as long as something is dragged.
            && !(dragged.is_some() && animate)
            && !(self.closing && !self.handed)
    }

    fn step(&mut self, dt: f32, animate: bool) {
        let ease = |a, b| if animate { magnify::ease(a, b, dt) } else { b };
        let linear = |a: f32, b: f32| if !animate { b } else if b > a { (a + dt / FADE).min(b) } else { (a - dt / FADE).max(b) };
        let (fade, toolbar) = self.toward();
        let rects = self.board.rects();
        let [x, y, ..] = self.board.toolbar().rect;
        let dragged = self.board.drag.map(|d| d.pill);
        let m = &mut self.motion;
        for (i, rect) in rects.iter().enumerate() {
            let to = [rect[0] as f32, rect[1] as f32];
            // A dragged pill stays with the pointer.
            m.pills[i] = if dragged == Some(i) { to } else { [0, 1].map(|k| magnify::pixels(m.pills[i][k], to[k], ease)) };
            m.lift[i] = ease(m.lift[i], if dragged == Some(i) { 1.0 } else { 0.0 });
        }
        let to = [x as f32, y as f32];
        // Unseen, it does not have to travel.
        m.toolbar = if m.toolbar_alpha == 0.0 { to } else { [0, 1].map(|k| magnify::pixels(m.toolbar[k], to[k], ease)) };
        m.toolbar_alpha = linear(m.toolbar_alpha, toolbar);
        m.spots_alpha = linear(m.spots_alpha, if dragged.is_some() { 1.0 } else { 0.0 });
        m.fade = linear(m.fade, fade);
        m.phase = if dragged.is_some() && animate { (m.phase + dt) % PULSE } else { 0.0 };
    }

    /// Forget what was painted, for a new size or scale.
    fn repaint_all(&mut self) {
        (self.canvas, self.pictures) = (None, None);
        self.buffers.clear();
        self.last = (-1.0, Vec::new());
    }
}

/// The dimmed screen: one colour per row, with a glow of the theme along the top and bottom,
/// where the spots are. Premultiplied RGBA.
fn backdrop(y: f32, height: f32, accent: [f32; 3], fade: f32) -> [u8; 4] {
    let near = (1.0 - y.min(height - y) / 160.0).max(0.0).powi(2);
    let glow = 0.14 * near;
    let alpha = glow + 0.52 * (1.0 - glow);
    [accent[0] * glow, accent[1] * glow, accent[2] * glow, alpha].map(|v| (v * fade * 255.0 + 0.5) as u8)
}

/// Put the backdrop back in a part of the canvas.
fn clear(canvas: &mut Pixmap, [x, y, w, h]: Rect, accent: [f32; 3], scale: u32, fade: f32) {
    let (width, height) = (canvas.width() as i32, canvas.height() as i32);
    let (x0, x1) = (x.clamp(0, width), (x + w).clamp(0, width));
    let (y0, y1) = (y.clamp(0, height), (y + h).clamp(0, height));
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let stride = width as usize * 4;
    let rows = &mut canvas.data_mut()[y0 as usize * stride..y1 as usize * stride];
    draw::in_bands(rows, stride, ((x1 - x0) * (y1 - y0)) as usize, |first, band| {
        for (row, to) in band.chunks_exact_mut(stride).enumerate() {
            let y = (y0 as usize + first + row) as f32 / scale as f32;
            let color = backdrop(y, height as f32 / scale as f32, accent, fade);
            to[x0 as usize * 4..x1 as usize * 4].as_chunks_mut::<4>().0.fill(color);
        }
    });
}

/// Copy a part of the canvas into a `wl_shm` buffer, which has red and blue the other way round.
fn copy(from: &Pixmap, to: &mut [u8], [x, y, w, h]: Rect) {
    let (width, height) = (from.width() as i32, from.height() as i32);
    let (x0, x1) = (x.clamp(0, width), (x + w).clamp(0, width));
    let (y0, y1) = (y.clamp(0, height), (y + h).clamp(0, height));
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    let stride = width as usize * 4;
    let rows = &mut to[y0 as usize * stride..y1 as usize * stride];
    draw::in_bands(rows, stride, ((x1 - x0) * (y1 - y0)) as usize, |first, band| {
        for (row, out) in band.chunks_exact_mut(stride).enumerate() {
            let at = (y0 as usize + first + row) * stride;
            let part = x0 as usize * 4..x1 as usize * 4;
            out[part.clone()].copy_from_slice(&from.data()[at + part.start..at + part.end]);
            swap_red_blue(&mut out[part]);
        }
    });
}

/// An arrow head of size `arm` centred on `(x, y)`, pointing along `(dx, dy)`.
pub(crate) fn chevron(target: &mut PixmapMut, (x, y): (f32, f32), (dx, dy): (f32, f32), arm: f32, width: f32, [r, g, b, a]: [f32; 4]) {
    let mut path = PathBuilder::new();
    let at = |along: f32, across: f32| (x + dx * along * arm - dy * across * arm, y + dy * along * arm + dx * across * arm);
    let (ax, ay) = at(-0.5, -1.0);
    let (bx, by) = at(0.5, 0.0);
    let (cx, cy) = at(-0.5, 1.0);
    path.move_to(ax, ay);
    path.line_to(bx, by);
    path.line_to(cx, cy);
    if let Some(path) = path.finish() {
        let mut paint = Paint { anti_alias: true, ..Default::default() };
        paint.set_color_rgba8((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8, (a * 255.0) as u8);
        let stroke = Stroke { width, line_cap: LineCap::Round, ..Default::default() };
        target.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

/// A piece of glass for the card or the toolbar, `size` logical pixels, with its margin.
fn glass(size: (i32, i32), radius: f32, zoom: f32, look: &Look, scale: u32) -> Option<(Pixmap, i32)> {
    let m = (16.0 * zoom).round() as i32;
    let panel = Panel { size: (size.0 + m * 2, size.1 + m * 2), rect: [m as f32, m as f32, size.0 as f32, size.1 as f32], radius: radius * zoom, reach: m as f32, drop: 3.0 * zoom, zoom };
    // Denser than the pills, so the text stays readable.
    let look = Look { opacity: look.opacity.max(0.75), ..*look };
    Some((panel.paint(&look, scale)?, m))
}

const INK: [f32; 4] = [0.05, 0.06, 0.08, 1.0];

fn white(alpha: f32) -> [f32; 4] {
    [1.0, 1.0, 1.0, alpha]
}

/// Text centred on `x`, or starting there, in physical pixels.
fn words(target: &mut PixmapMut, font: &Font, text: &str, (x, middle): (f32, f32), size: f32, centred: bool, color: [f32; 4]) {
    let x = if centred { x - font.width(text, size) / 2.0 } else { x };
    font.draw(target, text, x.round(), middle, size, color);
}

/// A rectangle of logical pixels in physical ones, moved by `(-ox, -oy)`.
fn physical([x, y, w, h]: Rect, (ox, oy): (i32, i32), s: f32) -> [f32; 4] {
    [(x - ox) as f32 * s, (y - oy) as f32 * s, w as f32 * s, h as f32 * s]
}

/// Put `picture` at `(x, y)` physical pixels; returns what it covers.
fn blit(canvas: &mut Pixmap, picture: &Pixmap, (x, y): (f32, f32), alpha: f32) -> Rect {
    let (x, y) = (x.round() as i32, y.round() as i32);
    let paint = PixmapPaint { opacity: alpha, ..Default::default() };
    canvas.draw_pixmap(x, y, picture.as_ref(), &paint, Transform::identity(), None);
    [x, y, picture.width() as i32, picture.height() as i32]
}

impl Open {
    fn card_picture(&self, look: &Look, accent: [f32; 3]) -> Option<(Pixmap, i32)> {
        let card = self.board.card();
        let [x, y, w, h] = card.rect;
        let z = card.zoom;
        let (mut out, m) = glass((w, h), 16.0, z, look, self.scale)?;
        let s = self.scale as f32;
        let origin = (x - m, y - m);
        let middle = (m as f32 + w as f32 / 2.0) * s;
        let row = |v: f32| (m as f32 + v * z) * s;
        let target = &mut out.as_mut();
        let (regular, bold) = &self.fonts;
        words(target, bold, "Reorganize", (middle, row(28.0)), ui::HEAD * z * s, true, white(0.97));
        words(target, regular, HINT, (middle, row(54.0)), ui::TEXT * z * s, true, white(0.65));
        for (i, (label, hit)) in [("Reset", Hit::Reset), ("Cancel", Hit::Cancel), ("Done", Hit::Done)].into_iter().enumerate() {
            let at = physical(card.buttons[i], origin, s);
            let over = self.board.hover == Some(hit);
            let radius = 9.0 * z * s;
            if hit == Hit::Done {
                draw::fill(target, at, radius, [accent[0], accent[1], accent[2], 1.0]);
                if over {
                    draw::fill(target, at, radius, white(0.25));
                }
            } else {
                draw::fill(target, at, radius, white(if over { 0.18 } else { 0.08 }));
            }
            let ink = if hit == Hit::Done { INK } else { white(0.92) };
            words(target, bold, label, (at[0] + at[2] / 2.0, at[1] + at[3] / 2.0), ui::TEXT * z * s, true, ink);
        }
        Some((out, m))
    }

    fn toolbar_picture(&self, look: &Look, accent: [f32; 3]) -> Option<(Pixmap, i32)> {
        let tool = self.board.toolbar();
        let [x, y, w, h] = tool.rect;
        let z = self.board.zoom();
        let (mut out, m) = glass((w, h), 12.0, z, look, self.scale)?;
        let s = self.scale as f32;
        let origin = (x - m, y - m);
        let target = &mut out.as_mut();
        let (regular, bold) = &self.fonts;
        let middle = (m as f32 + h as f32 / 2.0) * s;
        words(target, bold, NAMES[self.board.selected], ((m as f32 + 10.0 * z) * s, middle), ui::TEXT * z * s, false, white(0.97));
        let top = self.board.places()[self.board.selected].top;
        for (i, dir) in ARROWS.into_iter().enumerate() {
            let at = physical(tool.arrows[i], origin, s);
            let free = self.board.moved(self.board.selected, dir).is_some();
            if free && self.board.hover == Some(Hit::Move(dir)) {
                draw::fill(target, at, 7.0 * z * s, white(0.16));
            }
            let way = match dir {
                Dir::Left => (-1.0, 0.0),
                Dir::Right => (1.0, 0.0),
                Dir::Flip => (0.0, if top { 1.0 } else { -1.0 }),
            };
            chevron(target, (at[0] + at[2] / 2.0, at[1] + at[3] / 2.0), way, 5.0 * z * s, 1.8 * z * s, white(if free { 0.92 } else { 0.22 }));
        }
        let selected = self.board.selected;
        let switches = [("Auto-hide", tool.auto, Hit::Auto, self.board.auto_of(selected)), ("Together", tool.together, Hit::Together, self.board.together_of(selected))];
        for (label, rect, hit, on) in switches {
            let at = physical(rect, origin, s);
            if self.board.hover == Some(hit) {
                let grow = 4.0 * z * s;
                draw::fill(target, [at[0] - grow, at[1], at[2] + grow * 2.0, at[3]], 7.0 * z * s, white(0.1));
            }
            words(target, regular, label, (at[0], middle), ui::TEXT * z * s, false, white(0.85));
            let (sw, sh) = (34.0 * z * s, 18.0 * z * s);
            let (left, up) = (at[0] + at[2] - sw, middle - sh / 2.0);
            draw::fill(target, [left, up, sw, sh], sh / 2.0, if on { [accent[0], accent[1], accent[2], 1.0] } else { white(0.18) });
            let knob = sh - 6.0 * z * s;
            let kx = if on { left + sw - knob - 3.0 * z * s } else { left + 3.0 * z * s };
            draw::fill(target, [kx, up + 3.0 * z * s, knob, knob], knob / 2.0, if on { INK } else { white(0.85) });
        }
        Some((out, m))
    }

    /// Paint everything over the backdrop; returns the parts touched.
    fn compose(&self, canvas: &mut Pixmap, look: &Look, accent: [f32; 3]) -> Option<Vec<Rect>> {
        let s = self.scale as f32;
        let m = &self.motion;
        let geo = self.board.sizes.geo(self.board.places());
        let z = geo.zoom;
        let mut touched = Vec::new();
        if m.fade > 0.0 {
            let (card, margin) = self.card_picture(look, accent)?;
            let [x, y, ..] = self.board.card().rect;
            touched.push(blit(canvas, &card, ((x - margin) as f32 * s, (y - margin) as f32 * s), m.fade));
        }
        let alpha = m.spots_alpha * m.fade;
        if alpha > 0.0 {
            let pulse = 0.5 - 0.5 * (m.phase / PULSE * std::f32::consts::TAU).cos();
            let spot = self.board.drag.map(|d| d.spot);
            let others: Vec<Rect> = (0..PILLS)
                .filter(|&i| i != self.dragged)
                .map(|i| {
                    let [x, y] = m.pills[i].map(|v| v.round() as i32);
                    let [_, _, w, h] = self.board.rects()[i];
                    [x, y, w, h]
                })
                .filter(|r| r[2] > 0)
                .collect();
            for (place, rect) in self.board.spots(self.dragged) {
                let near = spot == Some(place);
                // The others only make room once this is the spot, so until then it is cut.
                let rect = others.iter().fold(rect, |rect, &other| free_of(rect, other, geo.space()));
                if rect[2] < rect[3] {
                    continue;
                }
                let at = physical(rect, (0, 0), s);
                let radius = self.board.radius(rect[3]) as f32 * s;
                let tint = |a: f32| if near { [accent[0], accent[1], accent[2], a * alpha] } else { white(a * alpha) };
                let target = &mut canvas.as_mut();
                draw::fill(target, at, radius, tint(if near { 0.26 } else { 0.06 }));
                draw::ring(target, at, radius, if near { 2.0 * s } else { s }, tint(if near { 1.0 } else { 0.38 }));
                // Pointing at the edge it sticks to, and nodding towards it.
                let way = if place.top { -1.0 } else { 1.0 };
                let middle = (at[0] + at[2] / 2.0, at[1] + at[3] / 2.0 + way * (pulse * 4.0 - 2.0) * z * s);
                chevron(target, middle, (0.0, way), 7.0 * z * s, 2.4 * z * s, tint(0.55 + 0.4 * pulse));
                touched.push(at.map(|v| v as i32));
            }
        }
        if !self.handed
            && let Some((_, pictures)) = &self.pictures
        {
            let (reach, above) = (geo.reach as f32, (geo.reach - geo.drop) as f32);
            let rects = self.board.landing();
            // The dragged one goes over the others.
            let mut order: [usize; PILLS] = std::array::from_fn(|i| i);
            order.sort_by(|&a, &b| m.lift[a].total_cmp(&m.lift[b]));
            for i in order {
                let [x, y] = m.pills[i];
                let [_, _, w, h] = rects[i];
                if w == 0 {
                    continue;
                }
                let capsule = [x * s, y * s, w as f32 * s, h as f32 * s];
                let radius = self.board.radius(h) as f32 * s;
                if m.lift[i] > 0.0 {
                    for spread in [18.0, 12.0, 6.0] {
                        let grow = spread * z * s;
                        let shadow = [capsule[0] - grow / 2.0, capsule[1] + 6.0 * z * s, capsule[2] + grow, capsule[3] + grow / 2.0];
                        draw::fill(&mut canvas.as_mut(), shadow, radius + grow / 2.0, [0.0, 0.0, 0.0, 0.1 * m.lift[i]]);
                        touched.push([shadow[0] as i32 - 1, shadow[1] as i32 - 1, shadow[2] as i32 + 3, shadow[3] as i32 + 3]);
                    }
                }
                touched.push(blit(canvas, &pictures[i], ((x - reach) * s, (y - above) * s), 1.0));
                if i == self.board.selected && m.fade > 0.0 {
                    let out = 3.0 * z * s;
                    let ring = [capsule[0] - out, capsule[1] - out, capsule[2] + out * 2.0, capsule[3] + out * 2.0];
                    draw::ring(&mut canvas.as_mut(), ring, radius + out, 2.0 * z * s, [accent[0], accent[1], accent[2], m.fade]);
                    touched.push([ring[0] as i32 - 1, ring[1] as i32 - 1, ring[2] as i32 + 3, ring[3] as i32 + 3]);
                }
            }
        }
        let alpha = m.toolbar_alpha * m.fade;
        if alpha > 0.0 {
            let (tool, margin) = self.toolbar_picture(look, accent)?;
            let [x, y] = m.toolbar;
            touched.push(blit(canvas, &tool, ((x - margin as f32) * s, (y - margin as f32) * s), alpha));
        }
        Some(touched)
    }

    /// Where the compositor blurs behind: the glass shapes, as rows.
    fn blur_rows(&self) -> Vec<Rect> {
        let geo = self.board.sizes.geo(self.board.places());
        let rects = self.board.landing();
        let mut rows = Vec::new();
        if self.handed {
            return rows;
        }
        for (i, rect) in rects.iter().enumerate() {
            let [x, y] = self.motion.pills[i].map(|v| v.round() as i32);
            rows.extend(draw::rounded_rows([x, y, rect[2], rect[3]], self.board.radius(rect[3])));
        }
        if self.motion.fade == 1.0 {
            let card = self.board.card();
            rows.extend(draw::rounded_rows(card.rect, (16.0 * card.zoom).round() as i32));
        }
        if self.motion.toolbar_alpha == 1.0 {
            let [x, y] = self.motion.toolbar.map(|v| v.round() as i32);
            let [_, _, w, h] = self.board.toolbar().rect;
            rows.extend(draw::rounded_rows([x, y, w, h], (12.0 * geo.zoom).round() as i32));
        }
        rows
    }
}

impl Pill {
    pub(crate) fn organize_owns(&self, surface: &wl_surface::WlSurface) -> bool {
        self.organize.as_ref().is_some_and(|o| o.layer.wl_surface() == surface)
    }

    /// The overlay shows the pills, so their own surfaces stay empty.
    pub(crate) fn organize_hides(&self) -> bool {
        self.organize.as_ref().is_some_and(|o| o.shown && !o.handed)
    }

    pub(crate) fn organize_stale(&mut self) {
        if let Some(open) = &mut self.organize {
            open.stale = true;
        }
    }

    pub(crate) fn organize_open(&mut self) {
        if self.organize.is_some() {
            return;
        }
        let Some(fonts) = self.clock.fonts() else { return eprintln!("smooth-linux: cannot reorganize without a font") };
        self.link.tell(screens::PANEL);
        // Nothing may hang from the pills or be half done under the overlay.
        if self.panel.drop_open() {
            self.clock.changed = true;
        }
        self.menu = None;
        self.preview_dismiss();
        self.gesture.end();
        (self.at, self.pressed, self.hold, self.held, self.clock_pressed) = (None, None, None, false, false);
        (self.start_pressed, self.system_pill.pressed, self.system_pill.hover) = (false, None, None);

        let surface = self.compositor.create_surface(&self.qh);
        let effect = self.effects.get_background_effect(&surface, &self.qh).ok();
        let layer = self.layer_shell.create_layer_surface(&self.qh, surface, Layer::Overlay, Some(crate::NAMESPACE), Some(&self.output));
        // Zero exclusive zone: its area is the one the pills are placed in.
        layer.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
        layer.set_exclusive_zone(0);
        layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        layer.set_size(0, 0);
        layer.commit();
        let area = self.screen().and_then(|i| i.logical_size).unwrap_or((1920, 1080));
        let pool = match SlotPool::new((area.0 * area.1 * 4) as usize, &self.shm) {
            Ok(pool) => pool,
            Err(e) => return eprintln!("smooth-linux: cannot reorganize: {e}"),
        };
        // There to be placed, whatever it shows now.
        self.island.placing = self.config.on(crate::config::Key::Island);
        let name = NAMES.map(|n| fonts.1.width(n, ui::TEXT)).into_iter().fold(0.0, f32::max);
        let label = ["Auto-hide", "Together"].map(|l| fonts.0.width(l, ui::TEXT)).into_iter().fold(0.0, f32::max);
        let board = Board::new(self.sizes(), area, Choice::read(&self.config), (name.ceil(), label.ceil()));
        let motion = Motion { pills: [[0.0; 2]; PILLS], lift: [0.0; PILLS], toolbar: [0.0; 2], toolbar_alpha: 0.0, spots_alpha: 0.0, fade: 0.0, phase: 0.0 };
        self.organize = Some(Box::new(Open {
            layer,
            effect,
            pool,
            board,
            motion,
            dragged: CLOCK,
            scale: self.scale,
            configured: false,
            frame_pending: false,
            dirty: false,
            last_frame: None,
            shown: false,
            closing: false,
            handed: false,
            stale: false,
            fonts,
            pictures: None,
            canvas: None,
            buffers: Vec::new(),
            last: (-1.0, Vec::new()),
            blurred: None,
        }));
        self.refit();
        self.redraw();
        self.tick();
    }

    pub(crate) fn organize_configured(&mut self, size: (i32, i32)) {
        let bar_slid = self.slide * self.geo.travel() as f32;
        let slid: [f32; PILLS] = std::array::from_fn(|i| {
            self.sides[i].as_ref().map_or(bar_slid, |s| s.slide * self.side_geo(i).travel() as f32)
        });
        let Some(open) = &mut self.organize else { return };
        if size.0 > 0 && size.1 > 0 && (size != open.board.area || !open.configured) {
            open.board.area = size;
            open.repaint_all();
        }
        if !std::mem::replace(&mut open.configured, true) {
            // Exactly where the real ones are, slid away or not.
            let rects = open.board.rects();
            for (i, offset) in slid.into_iter().enumerate() {
                open.motion.pills[i] = [rects[i][0] as f32, rects[i][1] as f32 + offset.round()];
            }
        }
        self.organize_draw();
    }

    pub(crate) fn organize_scaled(&mut self, surface: &wl_surface::WlSurface, scale: u32) {
        if self.organize_owns(surface)
            && let Some(open) = &mut self.organize
        {
            open.scale = scale;
            open.repaint_all();
            self.organize_draw();
        }
    }

    /// Drop it as if cancelled, and bring the real pills back.
    pub(crate) fn organize_abort(&mut self) {
        if let Some(mut open) = self.organize.take() {
            if let Some(effect) = open.effect.take() {
                effect.destroy();
            }
            self.redraw();
        }
    }

    pub(crate) fn organize_refresh(&mut self) {
        if self.organize.as_ref().is_some_and(|o| o.stale) {
            self.organize_draw();
        }
    }

    pub(crate) fn organize_frame(&mut self, time: u32) {
        let animate = self.theme.animate;
        let Some(open) = &mut self.organize else { return };
        open.frame_pending = false;
        if !std::mem::take(&mut open.dirty) && open.settled(animate) && !open.closing {
            // Nothing left to move: ask for no more frames.
            open.last_frame = None;
            return;
        }
        let dt = open.last_frame.map_or(FIRST_STEP, |last| (time.wrapping_sub(last) as f32 / 1000.0).min(0.034));
        open.last_frame = Some(time);
        open.step(dt, animate);
        if open.handed && open.motion.fade == 0.0 {
            self.organize_abort();
            return self.tick();
        }
        self.organize_draw();
    }

    fn organize_close(&mut self, outcome: Outcome) {
        let Some(open) = &mut self.organize else { return };
        open.closing = true;
        open.board.cancel_drag();
        open.board.hover = None;
        // Clicks and keys go to what is underneath from now on.
        open.layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        if let Ok(nothing) = Region::new(&self.compositor) {
            open.layer.wl_surface().set_input_region(Some(nothing.wl_region()));
        }
        if outcome == Outcome::Done {
            let choice = open.board.now;
            // Read again: only the placement is ours to write.
            let (mut config, clean) = config::load(&self.config_path);
            choice.write(&mut config);
            if let Err(e) = config::save(&self.config_path, &config, clean) {
                eprintln!("smooth-linux: cannot save {}: {e}", self.config_path.display());
            }
            self.config = config;
            self.refit();
            self.tick();
            self.redraw();
        } else {
            open.board.now = Choice::read(&self.config);
        }
        self.organize_draw();
    }

    /// Whether the real surfaces can be drawn at their places.
    fn real_ready(&self) -> bool {
        let sides = crate::pills::sidepill::SIDES.into_iter().all(|i| {
            let none = self.in_bar(i) || self.side_at(i, self.geo).is_none();
            none || self.sides[i].as_ref().is_some_and(|s| s.configured)
        });
        self.configured && sides
    }

    /// The pills as they really look, in RGBA.
    fn pictures(&self, geo: Geometry, (top, system_top, joined): PictureKey, scale: u32, look: &Look, (regular, bold): &(Font, Font)) -> Option<[Pixmap; PILLS]> {
        // A pill there is none of gets a picture that is never shown.
        let empty = || Pixmap::new(1, 1);
        let face = if geo.clock_width() > 0 {
            clock::face(look, &clock::capsule(&geo.side(!joined[CLOCK]), geo.clock_width()), scale, &self.clock.lines, regular, bold, self.clock.marks, self.theme.accent)?
        } else {
            empty()?
        };
        let system = if geo.tail_width() > 0 {
            self.system_pill.picture(look, &Geometry { top: system_top, ..geo }.side(!joined[SYSTEM]), scale, self.theme.accent, 0.0, None)?
        } else {
            empty()?
        };
        let dots = if geo.desk_width() > 0 {
            self.dots.picture(look, &geo.side(!joined[DESKTOPS]), scale, self.theme.accent)?
        } else {
            empty()?
        };
        let geo_of = geo;
        let geo = Geometry { top, align: Align::Center, room: 0, extra: 0, sides: [0; PILLS], ..geo };
        let mut bar = draw::glass(look, geo, scale)?;
        // The sprites are in the buffer's byte order.
        swap_red_blue(bar.data_mut());
        let entries = self.apps.iter().map(|a| (a.sprite.as_ref(), &a.item));
        draw::items(&mut bar.as_mut(), geo, entries, self.theme.accent, scale, true, 0, self.pins);
        draw::start(&mut bar.as_mut(), geo, &draw::Item::REST, self.theme.accent, scale, true, 0);
        swap_red_blue(bar.data_mut());
        let [usage, temperatures] = METERS.map(|pill| {
            if geo_of.pill_width(pill) > 0 {
                self.meters.picture(pill, look, &geo_of.side(!joined[pill]), scale, self.theme.accent)
            } else {
                empty()
            }
        });
        let island = if geo_of.pill_width(ISLAND) > 0 {
            self.island.picture(look, &geo_of.side(!joined[ISLAND]), scale, self.theme.accent)
        } else {
            empty()
        };
        Some([dots, face, bar, system, usage?, temperatures?, island?])
    }

    pub(crate) fn organize_draw(&mut self) {
        if let Err(e) = self.try_organize_draw() {
            eprintln!("smooth-linux: cannot draw the overlay: {e}");
            self.organize_abort();
        }
    }

    fn try_organize_draw(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let ready = self.real_ready();
        let Some(open) = self.organize.as_mut().filter(|o| o.configured) else { return Ok(()) };
        if open.frame_pending {
            open.dirty = true;
            return Ok(());
        }
        // Hand back once ours have arrived and the real ones can be drawn under them.
        if open.closing && !open.handed && open.arrived() && ready {
            open.handed = true;
            self.redraw();
        }
        let blur = self.blurs();
        let look = self.look(blur);
        let accent = self.theme.accent;
        // Out of `self`, which the pictures are painted from.
        let Some(mut open) = self.organize.take() else { return Ok(()) };
        if std::mem::take(&mut open.stale) {
            open.board.sizes = self.sizes();
            open.pictures = None;
        }
        let places = open.board.places();
        let key = (places[BAR].top, places[SYSTEM].top, open.board.sizes.joined(places));
        if open.pictures.as_ref().is_none_or(|(k, _)| *k != key) {
            let geo = open.board.sizes.geo(places);
            open.pictures = self.pictures(geo, key, open.scale, &look, &open.fonts).map(|p| (key, p));
        }
        if let Some(drag) = open.board.drag {
            open.dragged = drag.pill;
        }
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let scale = open.scale as i32;
            let (w, h) = (open.board.area.0 * scale, open.board.area.1 * scale);
            let fade = open.motion.fade;
            let all = [0, 0, w, h];
            let (mut canvas, was, drawn) = match open.canvas.take() {
                Some(canvas) => canvas,
                None => (Pixmap::new(w as u32, h as u32).ok_or("empty screen")?, -1.0, Vec::new()),
            };
            for &rect in if was == fade { &drawn[..] } else { std::slice::from_ref(&all) } {
                clear(&mut canvas, rect, accent, open.scale, fade);
            }
            let touched = open.compose(&mut canvas, &look, accent).ok_or("cannot paint")?;

            let free = (0..open.buffers.len()).find(|&i| open.buffers[i].0.canvas(&mut open.pool).is_some());
            let i = match free {
                Some(i) => i,
                None => {
                    let (buffer, _) = open.pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888)?;
                    open.buffers.push((buffer, -1.0, Vec::new()));
                    open.buffers.len() - 1
                }
            };
            let (buffer, held, used) = &mut open.buffers[i];
            let out = buffer.canvas(&mut open.pool).ok_or("the buffer is busy")?;
            if *held == fade {
                for &rect in used.iter().chain(&touched) {
                    copy(&canvas, out, rect);
                }
            } else {
                copy(&canvas, out, all);
            }
            (*held, *used) = (fade, touched.clone());

            let surface = open.layer.wl_surface();
            let rows = if blur { open.blur_rows() } else { Vec::new() };
            if let Some(effect) = &open.effect
                && open.blurred.as_ref() != Some(&rows)
            {
                let region = Region::new(&self.compositor)?;
                for &[x, y, w, h] in &rows {
                    region.add(x, y, w, h);
                }
                effect.set_blur_region((!rows.is_empty()).then(|| region.wl_region()));
                open.blurred = Some(rows);
            }
            surface.set_buffer_scale(scale);
            if open.last.0 == fade {
                for &[x, y, w, h] in open.last.1.iter().chain(&touched) {
                    surface.damage_buffer(x, y, w, h);
                }
            } else {
                surface.damage_buffer(0, 0, w, h);
            }
            open.last = (fade, touched.clone());
            open.canvas = Some((canvas, fade, touched));
            surface.frame(&self.qh, FrameCallbackData(surface.clone()));
            open.frame_pending = true;
            open.buffers[i].0.attach_to(surface)?;
            open.layer.commit();
            Ok(())
        })();
        let first = result.is_ok() && !std::mem::replace(&mut open.shown, true);
        self.organize = Some(open);
        if first {
            // Our pills are on screen: the real ones make way.
            self.redraw();
        }
        result
    }

    pub(crate) fn organize_pointer(&mut self, conn: &Connection, event: &PointerEvent) {
        let Some(open) = self.organize.as_mut().filter(|o| !o.closing) else { return };
        let (x, y) = (event.position.0 as f32, event.position.1 as f32);
        let mut outcome = None;
        let was = (open.board.hover, open.board.selected);
        match event.kind {
            PointerEventKind::Motion { .. } => open.board.motion(x, y),
            PointerEventKind::Press { button: BTN_LEFT, .. } => open.board.press(x, y),
            PointerEventKind::Press { button: BTN_RIGHT, .. } => {
                open.board.cancel_drag();
            }
            PointerEventKind::Release { button: BTN_LEFT, .. } => outcome = open.board.release(x, y),
            PointerEventKind::Leave { .. } => open.board.hover = None,
            PointerEventKind::Enter { .. } => self.cursor = None,
            _ => {}
        }
        let idle = matches!(event.kind, PointerEventKind::Motion { .. }) && open.board.drag.is_none() && was == (open.board.hover, open.board.selected);
        let icon = if open.board.drag.is_some() {
            CursorIcon::Grabbing
        } else {
            match open.board.hover {
                Some(Hit::Pill(_)) => CursorIcon::Grab,
                Some(Hit::Move(dir)) if open.board.moved(open.board.selected, dir).is_none() => CursorIcon::Default,
                Some(Hit::Panel) | None => CursorIcon::Default,
                Some(_) => CursorIcon::Pointer,
            }
        };
        if !matches!(event.kind, PointerEventKind::Leave { .. }) {
            self.set_cursor(conn, icon);
        }
        match outcome {
            Some(outcome) => self.organize_close(outcome),
            None if idle => {}
            None => self.organize_draw(),
        }
    }

    pub(crate) fn organize_key(&mut self, event: &KeyEvent) {
        let key = match event.keysym {
            Keysym::Left => Key::Left,
            Keysym::Right => Key::Right,
            Keysym::Up => Key::Up,
            Keysym::Down => Key::Down,
            Keysym::Tab | Keysym::ISO_Left_Tab => Key::Tab,
            Keysym::h | Keysym::H => Key::Auto,
            Keysym::t | Keysym::T => Key::Together,
            Keysym::Return | Keysym::KP_Enter => Key::Done,
            Keysym::Escape => Key::Cancel,
            _ => return,
        };
        let Some(open) = self.organize.as_mut().filter(|o| !o.closing) else { return };
        match open.board.key(key) {
            Some(outcome) => self.organize_close(outcome),
            None => self.organize_draw(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn board(area: (i32, i32), zoom: f32) -> Board {
        let geo = Geometry::new(zoom, 10, &Config::default()).started().leading(180.0).tailing(160.0);
        let sizes = Sizes { fit: Rc::new(move |_| geo), screen: area.0 };
        Board::new(sizes, area, Choice::read(&Config::default()), (50.0, 58.0))
    }

    fn centre([x, y, w, h]: Rect) -> (f32, f32) {
        (x as f32 + w as f32 / 2.0, y as f32 + h as f32 / 2.0)
    }

    fn at(top: bool, align: Align) -> Place {
        Place { top, align }
    }

    fn click(board: &mut Board, rect: Rect) -> Option<Outcome> {
        let (x, y) = centre(rect);
        board.motion(x, y);
        board.press(x, y);
        board.release(x, y)
    }

    #[test]
    fn arrows_move_a_pill_and_stop_at_the_sides() {
        let mut b = board((1920, 1200), 1.0);
        assert_eq!(b.sizes.joined(b.now.place), [false, true, false, false, false, false, false]);
        let r = b.toolbar().arrows[0];
        click(&mut b, r);
        let (dots, system, top) = (at(false, Align::Left), at(false, Align::Right), at(true, Align::Left));
        assert_eq!(b.now.place, [dots, at(false, Align::Left), at(false, Align::Center), system, top, top, at(true, Align::Right)]);
        assert_eq!(b.moved(CLOCK, Dir::Left), None);
        let r = b.toolbar().arrows[1];
        click(&mut b, r);
        assert_eq!(b.now.place[CLOCK], at(true, Align::Left));
        assert!(b.toolbar().rect[1] > b.rects()[CLOCK][1], "below a top pill");
        assert_eq!(b.key(Key::Up), None);
        assert_eq!(b.now.place[CLOCK], at(true, Align::Left), "already up");
        b.key(Key::Down);
        b.key(Key::Right);
        assert_eq!(b.now.place[CLOCK], at(false, Align::Center));
        b.key(Key::Tab);
        b.key(Key::Up);
        assert_eq!((b.selected, b.now.place[BAR]), (BAR, at(true, Align::Center)));
        b.key(Key::Tab);
        b.key(Key::Left);
        assert_eq!((b.selected, b.now.place[SYSTEM]), (SYSTEM, at(false, Align::Center)));
        b.key(Key::Tab);
        assert_eq!(b.selected, CLOCK, "round again, past the desktops pill there is none of");
    }

    /// Clock, system and island side by side at the top left, none of them in the bar.
    fn three_top_left() -> Board {
        let mut b = board((1920, 1200), 1.0);
        let geo = b.sizes.of([false; PILLS]).with(ISLAND, 120.0);
        b.sizes.fit = Rc::new(move |_| geo);
        for pill in [CLOCK, SYSTEM, ISLAND] {
            b.now.place[pill] = at(true, Align::Left);
        }
        b
    }

    /// Whether these stand from left to right, 8 px apart.
    fn side_by_side(b: &Board, pills: &[usize]) {
        let rects = b.rects();
        for pair in pills.windows(2) {
            let [a, z] = [rects[pair[0]], rects[pair[1]]];
            assert_eq!((z[0], z[1]), (a[0] + a[2] + 8, a[1]), "{pills:?} {rects:?}");
        }
    }

    #[test]
    fn a_pill_is_dropped_between_two_others_and_stays_there_while_the_pointer_rests() {
        let mut b = three_top_left();
        side_by_side(&b, &[CLOCK, SYSTEM, ISLAND]);
        let [_, clock, _, _, _, _, island] = b.rects();
        let (x, y) = centre(island);
        let between = (clock[0] + clock[2] + 8) as f32 + island[2] as f32 / 2.0;
        b.press(x, y);
        for _ in 0..3 {
            b.motion(between, y);
            side_by_side(&b, &[CLOCK, ISLAND, SYSTEM]);
        }
        b.release(between, y);
        side_by_side(&b, &[CLOCK, ISLAND, SYSTEM]);
        assert_eq!(b.now.place[ISLAND], at(true, Align::Left));
        assert_eq!(b.spots(ISLAND).len(), 6);
    }

    #[test]
    fn arrows_step_inside_the_group_before_the_next_spot() {
        let mut b = three_top_left();
        b.selected = ISLAND;
        b.key(Key::Left);
        side_by_side(&b, &[CLOCK, ISLAND, SYSTEM]);
        b.key(Key::Left);
        side_by_side(&b, &[ISLAND, CLOCK, SYSTEM]);
        assert_eq!(b.moved(ISLAND, Dir::Left), None);
        b.key(Key::Right);
        b.key(Key::Right);
        side_by_side(&b, &[CLOCK, SYSTEM, ISLAND]);
        assert_eq!(b.now.place[ISLAND], at(true, Align::Left), "two pills of no width never cost a step");
        b.key(Key::Right);
        assert_eq!(b.now.place[ISLAND], at(true, Align::Center));
    }

    #[test]
    fn a_pill_enters_the_next_group_at_the_near_end() {
        let mut b = three_top_left();
        b.now.place[CLOCK] = at(true, Align::Center);
        b.selected = ISLAND;
        b.key(Key::Right);
        side_by_side(&b, &[ISLAND, CLOCK]);
        b.key(Key::Right);
        side_by_side(&b, &[CLOCK, ISLAND]);
    }

    #[test]
    fn together_marks_one_pill_or_all_the_bar_holds_and_leaves_hiding_alone() {
        let mut b = three_top_left();
        b.selected = ISLAND;
        b.key(Key::Together);
        assert_eq!(b.now.together, [false, false, false, false, false, false, true]);
        assert_eq!(b.now.auto, Choice::read(&Config::default()).auto);
        let mut b = board((1920, 1200), 1.0);
        b.key(Key::Together);
        assert_eq!(b.now.together, [false, true, true, false, false, false, false], "the clock is in the bar");
    }

    #[test]
    fn auto_hide_of_a_marked_pill_is_that_of_every_marked_pill_on_its_edge() {
        let mut b = three_top_left();
        b.now.together = [false, true, true, true, false, false, false];
        b.selected = CLOCK;
        b.key(Key::Auto);
        assert_eq!(b.now.auto, [false, true, false, true, false, false, false], "not the unmarked island, nor the bar at the bottom");
        b.selected = SYSTEM;
        b.key(Key::Auto);
        assert_eq!(b.now.auto, [false; PILLS]);
    }

    #[test]
    fn reset_clears_together_and_it_is_written_and_read_back() {
        let mut b = three_top_left();
        let r = b.toolbar().together;
        click(&mut b, r);
        assert!(b.now.together[CLOCK]);
        let mut config = Config::default();
        b.now.write(&mut config);
        assert_eq!(Choice::read(&config), b.now);
        b.act(Hit::Reset);
        assert_eq!(b.now.together, [false; PILLS]);
    }

    #[test]
    fn reset_brings_back_the_order_and_flip_keeps_it() {
        let mut b = three_top_left();
        b.selected = ISLAND;
        b.key(Key::Left);
        let order = b.now.order;
        assert_ne!(order, place::ORDER);
        b.key(Key::Down);
        assert_eq!(b.now.order, order);
        let mut config = Config::default();
        b.now.write(&mut config);
        assert_eq!(Choice::read(&config), b.now);
        b.act(Hit::Reset);
        assert_eq!(b.now.order, place::ORDER);
    }

    #[test]
    fn the_desktops_pill_is_arranged_like_the_others() {
        let mut b = board((1920, 1200), 1.0);
        let geo = b.sizes.of([false; PILLS]).dotted(100.0);
        b.sizes.fit = Rc::new(move |_| geo);
        assert_eq!(b.rects()[DESKTOPS], [8, 1160, 80, 32]);
        b.selected = SYSTEM;
        b.key(Key::Tab);
        assert_eq!(b.selected, DESKTOPS);
        b.key(Key::Auto);
        assert_eq!(b.now.auto, [true, false, false, false, false, false, false]);
        b.key(Key::Right);
        assert_eq!(b.sizes.joined(b.now.place), [true, true, false, false, false, false, false]);
        let [dots, clock, bar, ..] = b.rects();
        assert_eq!((clock[0] - dots[0] - dots[2], bar[0] - clock[0] - clock[2]), (8, 8));
        assert_eq!(b.auto_of(DESKTOPS), b.auto_of(BAR), "joined, the bar's setting rules");
        b.act(Hit::Reset);
        assert_eq!(b.now, Choice::read(&Config::default()));
    }

    #[test]
    fn three_together_sit_clock_bar_system_and_share_auto_hide() {
        let mut b = board((1920, 1200), 1.0);
        b.now.place[CLOCK..USAGE].fill(at(true, Align::Center));
        assert_eq!(b.sizes.joined(b.now.place), [false, true, false, true, false, false, false]);
        let [_, clock, bar, system, ..] = b.rects();
        assert_eq!((bar[0] - clock[0] - clock[2], system[0] - bar[0] - bar[2]), (8, 8));
        b.selected = SYSTEM;
        b.key(Key::Auto);
        assert_eq!(b.now.auto, [false, true, true, true, false, false, false]);
    }

    #[test]
    fn clock_and_system_without_the_bar_are_side_by_side_and_hide_each_on_its_own() {
        let mut b = board((1920, 1200), 1.0);
        b.now.place[CLOCK..USAGE].copy_from_slice(&[at(true, Align::Center), at(false, Align::Center), at(true, Align::Center)]);
        assert_eq!(b.sizes.joined(b.now.place), [false; PILLS]);
        let [_, clock, _, system, ..] = b.rects();
        assert_eq!((system[0], system[1]), (clock[0] + clock[2] + 8, clock[1]));
        b.selected = SYSTEM;
        b.key(Key::Auto);
        assert_eq!(b.now.auto, [false, false, false, true, false, false, false]);
    }

    #[test]
    fn a_third_pill_can_be_dragged_to_any_spot() {
        let mut b = board((1920, 1200), 1.0);
        let (x, y) = centre(b.rects()[SYSTEM]);
        b.press(x, y);
        b.motion(100.0, 40.0);
        assert_eq!(b.drag.unwrap().spot, at(true, Align::Left));
        b.release(100.0, 40.0);
        assert_eq!(b.rects()[SYSTEM], [8, 8, 128, 32]);
        assert_eq!(b.spots(SYSTEM).len(), 6);
    }

    #[test]
    fn pointing_at_a_pill_selects_it() {
        let mut b = board((1920, 1200), 1.0);
        let (x, y) = centre(b.rects()[BAR]);
        b.motion(x, y);
        assert_eq!(b.selected, BAR);
        let (x, y) = centre(b.toolbar().rect);
        b.motion(x, y);
        assert_eq!(b.selected, BAR, "its toolbar can be reached");
    }

    #[test]
    fn a_spot_is_cut_where_the_other_pill_still_is() {
        let spot = [100, 10, 200, 40];
        assert_eq!(free_of(spot, [250, 10, 300, 40], 8), [100, 10, 142, 40]);
        assert_eq!(free_of(spot, [0, 10, 150, 40], 8), [158, 10, 142, 40]);
        assert_eq!(free_of(spot, [308, 10, 300, 40], 8), spot, "side by side");
        assert_eq!(free_of(spot, [100, 900, 200, 40], 8), spot, "other edge");
        assert_eq!(free_of(spot, [0, 10, 900, 40], 8)[2], 0);
    }

    #[test]
    fn dragging_takes_the_nearest_spot_and_the_other_makes_room() {
        let mut b = board((1920, 1200), 1.0);
        let together = b.rects();
        let (x, y) = centre(together[CLOCK]);
        b.press(x, y);
        b.motion(x + 5.0, y);
        assert!(b.drag.is_none(), "a shaky click only selects");
        b.motion(100.0, 40.0);
        let drag = b.drag.unwrap();
        assert_eq!((drag.pill, drag.spot), (CLOCK, at(true, Align::Left)));
        assert_ne!(b.rects()[BAR], together[BAR], "the bar centres on its own");
        assert_eq!(b.release(100.0, 40.0), None);
        assert_eq!(b.now.place[..USAGE], [at(false, Align::Left), at(true, Align::Left), at(false, Align::Center), at(false, Align::Right)]);
        assert_eq!(b.rects()[CLOCK], [8, 8, 144, 32]);
    }

    #[test]
    fn escape_or_the_other_button_put_a_dragged_pill_back() {
        let mut b = board((1920, 1200), 1.0);
        let (x, y) = centre(b.rects()[BAR]);
        for cancel in [true, false] {
            b.press(x, y);
            b.motion(x, 30.0);
            assert_eq!(b.drag.unwrap().spot, at(true, Align::Center));
            if cancel {
                assert_eq!(b.key(Key::Cancel), None, "only the drag");
            } else {
                assert!(b.cancel_drag());
            }
            assert_eq!(b.release(x, 30.0), None);
            assert_eq!(b.now, Choice::read(&Config::default()));
        }
        assert_eq!(b.key(Key::Cancel), Some(Outcome::Cancel));
        assert_eq!(b.key(Key::Done), Some(Outcome::Done));
    }

    #[test]
    fn auto_hide_is_shared_while_joined() {
        let mut b = board((1920, 1200), 1.0);
        let r = b.toolbar().auto;
        click(&mut b, r);
        assert_eq!(b.now.auto, [false, true, true, false, false, false, false]);
        b.key(Key::Auto);
        assert_eq!(b.now.auto, [false; PILLS]);
        b.key(Key::Up);
        b.key(Key::Tab);
        b.key(Key::Auto);
        assert_eq!(b.now.auto, [false, false, true, false, false, false, false], "the clock stays, the bar hides");
        let mut config = Config::default();
        b.now.write(&mut config);
        assert_eq!(Choice::read(&config), b.now);
        assert!(config.on(Setting::ClockTop) && config.on(Setting::AutoHide) && !config.on(Setting::ClockAutoHide));
    }

    #[test]
    fn the_overlay_leaves_hiding_when_covered_alone() {
        let covered = [Setting::ClockHideCovered, Setting::HideCovered, Setting::SystemHideCovered];
        let mut config = Config::default();
        covered.iter().for_each(|&k| config.set(k, 1.0));
        let mut b = board((1920, 1200), 1.0);
        b.now = Choice::read(&config);
        b.key(Key::Auto);
        b.key(Key::Auto);
        b.key(Key::Up);
        b.now.write(&mut config);
        assert!(covered.iter().all(|&k| config.on(k)) && !config.on(Setting::AutoHide));
    }

    #[test]
    fn the_buttons_reset_cancel_and_finish() {
        let mut b = board((1920, 1200), 1.0);
        b.key(Key::Up);
        let [reset, cancel, done] = b.card().buttons;
        assert_eq!(click(&mut b, reset), None);
        assert_eq!(b.now, Choice::read(&Config::default()));
        assert_eq!(click(&mut b, cancel), Some(Outcome::Cancel));
        assert_eq!(click(&mut b, done), Some(Outcome::Done));
        let (x, y) = centre(done);
        b.press(x, y);
        assert_eq!(b.release(0.0, 0.0), None, "let go elsewhere");
    }

    #[test]
    fn the_card_and_toolbars_stay_on_screen_and_apart() {
        let apart = |a: Rect, b: Rect| a[0] + a[2] <= b[0] || b[0] + b[2] <= a[0] || a[1] + a[3] <= b[1] || b[1] + b[3] <= a[1];
        for (area, zoom) in [((800, 480), 0.9), ((1280, 720), 1.2), ((1920, 1200), 1.35), ((2560, 1440), 1.6)] {
            let mut b = board(area, zoom);
            for place in Place::ALL {
                for pill in [DESKTOPS, CLOCK, BAR, SYSTEM] {
                    b.now.place = [place; PILLS];
                    b.selected = pill;
                    let (tool, card) = (b.toolbar().rect, b.card().rect);
                    assert!(tool[0] >= 0 && tool[0] + tool[2] <= area.0, "{area:?} {tool:?}");
                    assert!(apart(card, tool), "{area:?} {place:?} {card:?} {tool:?}");
                    assert!(b.rects().iter().all(|&r| apart(card, r) && apart(tool, r)));
                }
            }
        }
    }
}

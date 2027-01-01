//! The side pills (desktops, time, system, usage, temperatures) on surfaces of their own, while
//! they are placed apart from the apps bar.
use crate::pills::meters::METERS;
use crate::pills::place::{self, Align, CLOCK, DESKTOPS, ISLAND, PILLS, Place, SYSTEM, TEMPERATURES, USAGE};
use crate::pills::systempill::Part;
use crate::{FIRST_STEP, Pill, pills::clock, paint::draw, launcher::magnify, notify::notices, panels::panel};
use crate::pills::autohide::AutoHide;
use crate::config::Key;
use smithay_client_toolkit::{
    compositor::{FrameCallbackData, Region},
    seat::pointer::{BTN_LEFT, BTN_RIGHT, CursorIcon, PointerEvent, PointerEventKind},
    shell::{
        WaylandSurface,
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerSurface},
    },
    shm::slot::SlotPool,
};
use resvg::tiny_skia::Pixmap;
use std::time::{Duration, Instant};
use wayland_client::{
    Connection,
    protocol::{wl_shm, wl_surface},
};
use wayland_protocols::ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1;

/// The pills that can have a surface of their own.
pub const SIDES: [usize; 6] = [DESKTOPS, CLOCK, SYSTEM, USAGE, TEMPERATURES, ISLAND];

/// What a side pill's surface is set up with.
#[derive(Clone, Copy, PartialEq)]
pub struct At {
    pub place: Place,
    /// Size of the surface.
    size: (i32, i32),
    /// Distance from the edge.
    gap: i32,
    /// The side it is held from and how far, when another side pill is beside it.
    margin: Option<(Align, i32)>,
}

impl At {
    /// Whether the pill is somewhere else, not only wider or narrower than `was`.
    fn moved_from(&self, was: &At) -> bool {
        (self.place, self.size.1, self.gap) != (was.place, was.size.1, was.gap)
    }
}

pub struct SidePill {
    pub layer: LayerSurface,
    effect: Option<ExtBackgroundEffectSurfaceV1>,
    pool: SlotPool,
    pub at: At,
    pub scale: u32,
    pub configured: bool,
    pub auto_hide: AutoHide,
    pub hidden: bool,
    /// How far it has slid away, 0 to 1.
    pub slide: f32,
    frame_pending: bool,
    last_frame: Option<u32>,
    /// The pointer is on it.
    pub over: bool,
    /// What the left button went down on.
    pressed: Option<Part>,
    /// The island's last picture without its wave, to draw the next step of the wave on.
    still: Vec<u8>,
}

impl SidePill {
    pub fn width(&self) -> i32 {
        self.at.size.0
    }

    fn slide_target(&self) -> f32 {
        if self.hidden { 1.0 } else { 0.0 }
    }
}

impl Drop for SidePill {
    fn drop(&mut self) {
        // Before the layer surface takes its surface with it.
        if let Some(effect) = self.effect.take() {
            effect.destroy();
        }
    }
}

/// Each pill's keys to hide always, and only while covered.
const HIDE: [(Key, Key); PILLS] = [(Key::DesktopsAutoHide, Key::DesktopsHideCovered), (Key::ClockAutoHide, Key::ClockHideCovered), (Key::AutoHide, Key::HideCovered), (Key::SystemAutoHide, Key::SystemHideCovered), (Key::UsageAutoHide, Key::UsageHideCovered), (Key::TemperaturesAutoHide, Key::TemperaturesHideCovered), (Key::IslandAutoHide, Key::IslandHideCovered)];

/// Each pill's key to hide with the other marked pills of its edge.
const TOGETHER: [Key; PILLS] = [Key::DesktopsTogether, Key::ClockTogether, Key::BarTogether, Key::SystemTogether, Key::UsageTogether, Key::TemperaturesTogether, Key::IslandTogether];

/// How far apart the pills of a group start.
pub(crate) const STEP: Duration = Duration::from_millis(70);
/// The latest the last of a long stair starts.
const STAIR: Duration = Duration::from_millis(210);
/// The least a group stays once nothing calls it: time to cross from one of its pills to the next.
const CROSS: Duration = Duration::from_millis(200);

/// A pill on a surface of its own, or the bar, as far as hiding goes.
#[derive(Clone, Copy, Default)]
struct Member {
    /// Pills with the same number stand side by side.
    group: usize,
    auto: bool,
    when_covered: bool,
    covered: bool,
    /// Something of its own keeps it.
    calls: bool,
}

/// For each pill, whether its group calls it, whether it may hide, and whether it has company.
fn together<const N: usize>(members: [Option<Member>; N]) -> [(bool, bool, bool); N] {
    members.map(|member| {
        let Some(member) = member else { return (false, false, false) };
        let group = || members.iter().flatten().filter(|m| m.group == member.group);
        let covered = group().any(|m| m.when_covered && !m.auto && m.covered);
        (group().any(|m| m.calls), member.auto || member.when_covered && covered, group().count() > 1)
    })
}

/// The group each pill hides with: those side by side, merged with every other that has a pill
/// marked on the same edge.
fn joined_up(mut groups: [usize; PILLS], marked: [bool; PILLS], top: [bool; PILLS]) -> [usize; PILLS] {
    for edge in [false, true] {
        let mut marks = (0..PILLS).filter(|&i| marked[i] && top[i] == edge);
        let Some(first) = marks.next() else { continue };
        for i in marks {
            let (to, from) = (groups[first], groups[i]);
            groups.iter_mut().filter(|g| **g == from).for_each(|g| *g = to);
        }
    }
    groups
}

/// What the edge of `group` listens for while one of it is `away`: whether the pointer has to rest
/// there first, as a window's tabs may be under it, and how many rows it takes.
fn edge<const N: usize>(members: [Option<Member>; N], away: [bool; N], group: usize) -> Option<(bool, i32)> {
    let of = || members.iter().zip(away).filter_map(|(m, away)| m.filter(|m| m.group == group).map(|m| (m, away)));
    // Rows go by the settings, so the strip does not change under the pointer.
    let rows = if of().any(|(m, _)| m.when_covered && !m.auto) { 1 } else { 2 };
    of().any(|(_, away)| away).then(|| (of().any(|(m, away)| away && !m.auto), rows))
}

/// The pointer's way to a marked group along a whole screen edge.
#[derive(Default)]
pub struct Edge {
    /// An unseen surface as wide as the screen, only while it is listening.
    strip: Option<Strip>,
    pub auto_hide: AutoHide,
    /// Where along the edge the pointer is.
    over: Option<i32>,
    /// It has called, and goes on calling until it leaves.
    called: bool,
}

impl Edge {
    /// The pointer is not on it any more.
    pub fn left(&mut self) {
        (self.over, self.called) = (None, false);
        self.auto_hide.pointer(false, false, Instant::now());
    }
}

struct Strip {
    layer: LayerSurface,
    pool: SlotPool,
    rows: i32,
}

/// How long each pill that has to move waits: the `touched` one goes first, or else the leftmost,
/// then the nearest to it, [`STEP`] apart, or closer when there are many.
fn stair<const N: usize>(moving: [bool; N], touched: Option<usize>) -> [Duration; N] {
    let mut order: Vec<usize> = (0..N).filter(|&i| moving[i]).collect();
    order.sort_by_key(|&i| i.abs_diff(touched.unwrap_or(0)));
    let apart = STEP.min(STAIR / order.len().saturating_sub(1).max(1) as u32);
    let mut waits = [Duration::ZERO; N];
    for (i, step) in order.into_iter().zip(0..) {
        waits[i] = apart * step;
    }
    waits
}

/// [`stair`] for the pills as they stand, left to right by `order`.
fn stair_by(order: [u8; PILLS], moving: [bool; PILLS], touched: Option<usize>) -> [Duration; PILLS] {
    let pills = place::in_order(order);
    let waits = stair(pills.map(|i| moving[i]), touched.map(|i| usize::from(order[i])));
    std::array::from_fn(|i| waits[usize::from(order[i])])
}

impl Pill {
    /// Whether this pill hides at all, always or when covered.
    pub(crate) fn hides(&self, pill: usize) -> bool {
        self.config.on(HIDE[pill].0) || self.config.on(HIDE[pill].1)
    }

    /// Whether this pill never stays for a window's sake alone.
    pub(crate) fn auto_hides(&self, pill: usize) -> bool {
        self.config.on(HIDE[pill].0)
    }

    /// Whether a window is under where this pill rests; for the bar, under any pill joined to it.
    fn covered(&self, pill: usize) -> bool {
        let Some(screen) = self.screen() else { return false };
        let Some((left, top)) = screen.logical_position else { return false };
        // shortcut: the pill is placed as if nothing reserved screen space, so beside a panel that
        // does, the rectangle is off by its size; learn the usable area when someone keeps one.
        let under = |i: usize| {
            let [x, y, w, h] = self.pill_rect_in(i, self.geo);
            self.windows.cover([left + x, top + y, w, h], screen.name.as_deref())
        };
        under(pill) || pill == place::BAR && SIDES.into_iter().any(|i| self.in_bar(i) && under(i))
    }

    /// Whether this side pill is drawn in the bar's surface.
    pub(crate) fn in_bar(&self, pill: usize) -> bool {
        place::held(&self.geo)[pill]
    }

    /// Width of this pill at zoom 1; 0 when there is none.
    pub(crate) fn side_width(&self, pill: usize) -> f32 {
        match pill {
            DESKTOPS => self.dots.width,
            CLOCK => self.clock.width,
            SYSTEM => self.system_pill.width,
            USAGE | TEMPERATURES => self.meters.width(pill),
            ISLAND => self.island.width(),
            _ => 0.0,
        }
    }

    /// The bar's sizes with room for every side pill, wherever they are.
    pub(crate) fn measure(&self, geo: draw::Geometry) -> draw::Geometry {
        SIDES.into_iter().fold(geo, |geo, pill| geo.with(pill, self.side_width(pill)))
    }

    /// Whether a panel growing out of the pill has taken its place.
    pub(crate) fn pill_lifted(&self, pill: usize) -> bool {
        match pill {
            CLOCK => self.panel.lifted(panel::Kind::Clock),
            SYSTEM => self.panel.lifted(panel::Kind::System),
            _ => false,
        }
    }

    /// What the side pill shows, painted for these sizes.
    pub(crate) fn pill_face(&mut self, pill: usize, geo: draw::Geometry, look: draw::Look, scale: u32) -> Option<&Pixmap> {
        let accent = self.theme.accent;
        match pill {
            DESKTOPS => self.dots.face(geo, look, scale, accent),
            CLOCK => self.clock.face(geo, look, scale, accent),
            SYSTEM => self.system_pill.face(geo, look, scale, accent),
            ISLAND => self.island.face(geo, look, scale, accent),
            _ => self.meters.face(pill, geo, look, scale, accent),
        }
    }

    fn screen_size(&self) -> (i32, i32) {
        self.screen().and_then(|i| i.logical_size).unwrap_or((1920, 1080))
    }

    /// Which pills are side by side with the sizes of `geo`, and which of them the bar holds.
    fn grouped(&self, geo: draw::Geometry) -> ([usize; PILLS], [bool; PILLS]) {
        let with_bar = place::held(&geo);
        let groups = place::groups(self.screen_size().0, Place::all(&self.config), &self.measure(geo), with_bar);
        (groups, with_bar)
    }

    /// The place that holds this pill: its own, or that of the group it is in.
    pub(crate) fn side_place(&self, pill: usize) -> Place {
        Place::all(&self.config)[self.grouped(self.geo).0[pill]]
    }

    /// Whether another pill is beside this one.
    pub(crate) fn has_neighbour(&self, pill: usize) -> bool {
        let groups = self.grouped(self.geo).0;
        (0..PILLS).any(|i| i != pill && groups[i] == groups[pill] && self.measured_width(i) > 0.0)
    }

    fn measured_width(&self, pill: usize) -> f32 {
        if pill == place::BAR { 1.0 } else { self.side_width(pill) }
    }

    /// Where a pill is on the screen, `[x, y, w, h]`.
    pub(crate) fn pill_rect(&self, pill: usize) -> [i32; 4] {
        self.pill_rect_in(pill, self.shown())
    }

    /// Where a pill is next to a bar of the sizes `geo`.
    pub(crate) fn pill_rect_in(&self, pill: usize, geo: draw::Geometry) -> [i32; 4] {
        place::layout(self.screen_size(), Place::all(&self.config), &self.measure(geo), place::held(&geo))[pill]
    }

    /// Tell the other shells where this screen's shown pills are, on all the screens together.
    pub(crate) fn report_pills(&self) {
        let Some((left, top)) = self.screen().and_then(|i| i.logical_position) else { return };
        let all = place::layout(self.screen_size(), Place::all(&self.config), &self.measure(self.geo), place::held(&self.geo));
        let shown = all.into_iter().enumerate().filter(|&(i, r)| r[2] > 0 && !self.side_hidden(i));
        self.link.show_pills(shown.map(|(_, [x, y, w, h])| [left + x, top + y, w, h]).collect());
    }

    /// Tell the popups where the clock pill of this screen rests, and whether the list is open.
    pub(crate) fn report_spot(&mut self) {
        let Some(info) = self.screen() else { return };
        let (Some(name), Some(screen)) = (info.name, info.logical_size) else { return };
        let spot = (self.clock.width > 0.0).then(|| notices::Spot {
            pill: self.pill_rect_in(place::CLOCK, self.geo),
            top: self.side_place(place::CLOCK).top,
            screen,
            zoom: self.geo.zoom,
            gap: self.geo.gap,
            listing: self.panel.showing(panel::Kind::Notices),
        });
        notices::board().place(&name, spot);
        self.spot_name = Some(name);
    }

    /// This pill's sizes, with room for every side pill and turned its way.
    pub(crate) fn side_geo(&self, pill: usize) -> draw::Geometry {
        let place = self.side_place(pill);
        draw::Geometry { top: place.top, align: place.align, ..self.measure(self.geo) }.side(!self.in_bar(pill))
    }

    /// Whether the pill is slid away, on whichever surface shows it.
    pub(crate) fn side_hidden(&self, pill: usize) -> bool {
        self.sides[pill].as_ref().map_or(self.hidden, |s| s.hidden)
    }

    /// The surface this pill needs next to a bar of the sizes `geo`, if it needs one.
    pub(crate) fn side_at(&self, pill: usize, geo: draw::Geometry) -> Option<At> {
        if place::held(&geo)[pill] || self.side_width(pill) == 0.0 {
            return None;
        }
        let places = Place::all(&self.config);
        let (groups, with_bar) = self.grouped(geo);
        let place = places[groups[pill]];
        let measure = draw::Geometry { top: place.top, align: place.align, ..self.measure(geo) };
        let screen = self.screen_size();
        let [x, _, width, _] = place::layout(screen, places, &measure, with_bar)[pill];
        let (mut w, h) = clock::capsule(&measure.side(true), width).size;
        let alone = (0..PILLS).all(|i| i == pill || groups[i] != groups[pill] || self.measured_width(i) == 0.0);
        let margin = (!alone).then(|| place::side_margin(place.align, screen.0, measure.reach, x, width));
        if alone && place.align == Align::Center {
            w = place::parity(w, screen.0);
        }
        Some(At { place, size: (w, h), gap: measure.gap, margin })
    }

    /// Make, move or drop the side pills' surfaces to match the placement.
    pub(crate) fn sides_sync(&mut self) {
        for pill in SIDES {
            self.side_sync(pill);
        }
    }

    fn side_sync(&mut self, pill: usize) {
        let Some(at) = self.side_at(pill, self.geo) else {
            self.sides[pill] = None;
            return;
        };
        let geo = draw::Geometry { top: at.place.top, align: at.place.align, ..self.measure(self.geo) };
        let pin = |layer: &LayerSurface| match at.margin {
            Some(margin) => place::pin_at(layer, at.place, &geo, margin),
            None => place::pin(layer, at.place, &geo),
        };
        let (width, height) = at.size;
        if let Some(side) = &mut self.sides[pill] {
            if side.at == at {
                return;
            }
            let resized = side.at.size != at.size;
            side.at = at;
            side.layer.set_size(width as u32, height as u32);
            pin(&side.layer);
            if resized {
                side.configured = false;
            }
            side.layer.commit();
            return;
        }
        let surface = self.compositor.create_surface(&self.qh);
        let effect = self.effects.get_background_effect(&surface, &self.qh).ok();
        let layer = self.layer_shell.create_layer_surface(&self.qh, surface, Layer::Top, Some(crate::NAMESPACE), Some(&self.output));
        layer.set_exclusive_zone(0);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.set_size(width as u32, height as u32);
        pin(&layer);
        layer.commit();
        self.sides[pill] = match SlotPool::new((width * height * 4) as usize, &self.shm) {
            Ok(pool) => Some(SidePill { layer, effect, pool, at, scale: self.scale, configured: false, auto_hide: AutoHide::default(), hidden: false, slide: 0.0, frame_pending: false, last_frame: None, over: false, pressed: None, still: Vec::new() }),
            Err(e) => {
                eprintln!("smooth-linux: cannot show a pill: {e}");
                None
            }
        };
    }

    /// Whether a side pill would be elsewhere next to a bar of the sizes `geo`, or gain or lose
    /// its surface.
    pub(crate) fn sides_move(&self, geo: draw::Geometry) -> bool {
        SIDES.into_iter().any(|i| {
            // The island comes and goes by itself, which closes nothing.
            self.sides[i].as_ref().is_some_and(|s| self.side_at(i, geo).map_or(i != ISLAND, |at| at.moved_from(&s.at)))
        })
    }

    /// Whether the last frame of this pill's own surface has not been shown yet.
    pub(crate) fn frame_waiting(&self, pill: usize) -> bool {
        self.sides[pill].as_ref().is_some_and(|s| s.frame_pending)
    }

    /// The side pill whose surface this is.
    pub(crate) fn side_of(&self, surface: &wl_surface::WlSurface) -> Option<usize> {
        SIDES.into_iter().find(|&i| self.sides[i].as_ref().is_some_and(|s| s.layer.wl_surface() == surface))
    }

    /// Decide which pills hide or show; a group does it as one, in a stair. A pill is kept while
    /// the pointer, its menu, its panel or the overlay need it: `bar` says so for the bar.
    pub(crate) fn hides_tick(&mut self, bar: bool, delay: Duration, now: Instant) {
        let (side_by_side, held) = self.grouped(self.geo);
        // In the bar's surface the bar's own mark rules.
        let marked: [bool; PILLS] = std::array::from_fn(|i| !held[i] && self.config.on(TOGETHER[i]));
        let places = Place::all(&self.config);
        let top: [bool; PILLS] = std::array::from_fn(|i| places[side_by_side[i]].top);
        let groups = joined_up(side_by_side, marked, top);
        let organize = self.organize.is_some();
        let mut members = [None; PILLS];
        let mut restored = [false; PILLS];
        for pill in 0..PILLS {
            let auto = self.auto_hides(pill);
            let calls = if pill == place::BAR {
                bar
            } else {
                let panel = match pill {
                    DESKTOPS => false,
                    CLOCK => self.panel.open(panel::Kind::Clock),
                    SYSTEM => self.panel.open(panel::Kind::System) || self.panel.open(panel::Kind::Tray),
                    _ => false,
                };
                let menu = self.menu.as_ref().is_some_and(|m| m.side == Some(pill));
                let Some(side) = &mut self.sides[pill] else { continue };
                restored[pill] = side.auto_hide.restore(now);
                side.auto_hide.pointer(side.over, !auto && side.hidden, now) || menu || panel
            };
            let when_covered = self.config.on(HIDE[pill].1);
            let covered = when_covered && !auto && self.covered(pill);
            members[pill] = Some(Member { group: groups[pill], auto, when_covered, covered, calls });
        }
        // Where the pills stand on the screen, which a group across the edge goes by.
        let geo = self.shown();
        let rects = place::layout(self.screen_size(), places, &self.measure(geo), place::held(&geo));
        // The marked group of each edge, the bottom one first.
        let edges = [false, true].map(|edge| (0..PILLS).find(|&i| marked[i] && top[i] == edge && members[i].is_some()).map(|i| groups[i]));
        let away: [bool; PILLS] = std::array::from_fn(|pill| self.hiding(pill).is_some_and(|h| *h.1));
        for (i, group) in edges.into_iter().enumerate() {
            let listens = group.and_then(|g| edge(members, away, g));
            let strip = &mut self.edges[i];
            strip.auto_hide.restore(now);
            let Some(x) = strip.over else { continue };
            if !strip.called {
                strip.called = strip.auto_hide.pointer(true, listens.is_some_and(|l| l.0), now);
            }
            if strip.called {
                // The nearest one is the touched one: the stair goes out from it.
                let far = |&pill: &usize| (rects[pill][0] - x).max(x - rects[pill][0] - rects[pill][2]);
                let near = (0..PILLS).filter(|&p| members[p].is_some_and(|m| Some(m.group) == group)).min_by_key(far);
                if let Some(member) = near.and_then(|p| members[p].as_mut()) {
                    member.calls = true;
                }
            }
        }
        let decided = together(members);
        let mut want = [false; PILLS];
        let mut moving = [false; PILLS];
        for pill in 0..PILLS {
            let (called, may, company) = decided[pill];
            // A marked pill alone is crossed to from anywhere on the edge.
            let delay = if company || marked[pill] { delay.max(CROSS) } else { delay };
            let Some((hide, away)) = self.hiding(pill) else { continue };
            want[pill] = hide.update(may, delay, called || organize, now);
            moving[pill] = want[pill] != *away;
        }
        let animate = self.theme.animate && !organize;
        for pill in 0..PILLS {
            let Some(member) = members[pill] else { continue };
            let in_group = |i: usize| members[i].filter(|m| m.group == member.group);
            let mut left_to_right: [usize; PILLS] = std::array::from_fn(|i| i);
            left_to_right.sort_by_key(|&i| (in_group(i).is_none(), rects[i][0]));
            let order = std::array::from_fn(|i| left_to_right.iter().position(|&p| p == i).unwrap_or(i) as u8);
            let touched = left_to_right.into_iter().find(|&i| in_group(i).is_some_and(|m| m.calls));
            let waits = stair_by(order, std::array::from_fn(|i| moving[i] && in_group(i).is_some()), touched);
            let wait = if animate { waits[pill] } else { Duration::ZERO };
            let Some((hide, away)) = self.hiding(pill) else { continue };
            *away = hide.turn(*away, want[pill], wait, now);
        }
        for pill in SIDES {
            if restored[pill] {
                self.side_draw(pill);
            }
        }
        for (i, group) in edges.into_iter().enumerate() {
            let away: [bool; PILLS] = std::array::from_fn(|pill| want[pill] || self.hiding(pill).is_some_and(|h| *h.1));
            let strip = &self.edges[i];
            let rows = group.filter(|_| !strip.auto_hide.strip_off()).and_then(|g| {
                // It stays under the pointer once they are out, or resting there would hide them again.
                let listens = strip.over.is_some() || edge(members, away, g).is_some();
                // As if all were away, for the rows.
                edge(members, [true; PILLS], g).filter(|_| listens).map(|e| e.1)
            });
            self.edge_sync(i, rows);
        }
    }

    /// Make or drop the surface along the top edge, or the bottom one, `rows` high.
    fn edge_sync(&mut self, i: usize, rows: Option<i32>) {
        let edge = &mut self.edges[i];
        let Some(rows) = rows else {
            // No leave comes for a surface that is gone, and a rest left counting would wake the
            // loop for ever.
            edge.strip = None;
            edge.left();
            return;
        };
        if edge.strip.is_some() {
            return;
        }
        let surface = self.compositor.create_surface(&self.qh);
        let layer = self.layer_shell.create_layer_surface(&self.qh, surface, Layer::Top, Some(crate::NAMESPACE), Some(&self.output));
        layer.set_exclusive_zone(0);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        layer.set_anchor(Anchor::LEFT | Anchor::RIGHT | if i == 1 { Anchor::TOP } else { Anchor::BOTTOM });
        layer.set_size(0, rows as u32);
        layer.commit();
        match SlotPool::new(4096, &self.shm) {
            Ok(pool) => edge.strip = Some(Strip { layer, pool, rows }),
            Err(e) => eprintln!("smooth-linux: cannot watch the screen's edge: {e}"),
        }
    }

    /// A click on an edge that listens frees all of it, the strips of its covered pills too, so
    /// the next one gets through.
    pub(crate) fn edge_press(&mut self, i: usize) {
        if self.edges[i].strip.is_none() {
            return;
        }
        let now = Instant::now();
        (self.edges[i].over, self.edges[i].called) = (None, false);
        self.edges[i].auto_hide.press(now);
        let places = Place::all(&self.config);
        let groups = self.grouped(self.geo).0;
        for pill in (0..PILLS).filter(|&p| places[groups[p]].top == (i == 1) && !self.auto_hides(p)).collect::<Vec<_>>() {
            if let Some((hide, &mut true)) = self.hiding(pill) {
                hide.press(now);
            }
        }
        self.redraw();
    }

    /// The edge whose surface this is.
    pub(crate) fn edge_of(&self, surface: &wl_surface::WlSurface) -> Option<usize> {
        self.edges.iter().position(|e| e.strip.as_ref().is_some_and(|s| s.layer.wl_surface() == surface))
    }

    /// Give the edge's surface its pixels, all clear.
    pub(crate) fn edge_configured(&mut self, i: usize, width: i32) {
        let Some(strip) = &mut self.edges[i].strip else { return };
        let (width, rows) = (width.max(1), strip.rows);
        let drawn = strip.pool.create_buffer(width, rows, width * 4, wl_shm::Format::Argb8888).map_err(Box::<dyn std::error::Error>::from).and_then(|(buffer, canvas)| {
            canvas.fill(0);
            buffer.attach_to(strip.layer.wl_surface())?;
            strip.layer.commit();
            Ok(())
        });
        if let Err(e) = drawn {
            eprintln!("smooth-linux: cannot watch the screen's edge: {e}");
            self.edges[i].strip = None;
        }
    }

    /// The compositor took the edge's surface back.
    pub(crate) fn edge_closed(&mut self, i: usize) {
        self.edge_sync(i, None);
    }

    pub(crate) fn edge_pointer(&mut self, i: usize, conn: &Connection, event: &PointerEvent) {
        let edge = &mut self.edges[i];
        match event.kind {
            PointerEventKind::Leave { .. } => {
                edge.left();
                self.cursor = None;
            }
            // Before the pills are called, a click on the edge is for what is there.
            PointerEventKind::Press { .. } if !edge.called => self.edge_press(i),
            PointerEventKind::Press { .. } => {}
            _ => {
                edge.over = Some(event.position.0 as i32);
                if matches!(event.kind, PointerEventKind::Enter { .. }) {
                    self.cursor = None;
                }
                self.set_cursor(conn, CursorIcon::Default);
            }
        }
    }

    /// The hiding of the surface that is this pill's own, and whether it is away.
    fn hiding(&mut self, pill: usize) -> Option<(&mut AutoHide, &mut bool)> {
        if pill == place::BAR {
            return Some((&mut self.auto_hide, &mut self.hidden));
        }
        self.sides[pill].as_mut().map(|side| (&mut side.auto_hide, &mut side.hidden))
    }

    /// Start moving what has to, unless a frame is already on its way.
    pub(crate) fn sides_animate(&mut self) {
        for pill in SIDES {
            let turning = self.side_turning(pill);
            if self.sides[pill].as_ref().is_some_and(|s| !s.frame_pending && (s.slide != s.slide_target() || turning)) {
                self.side_step(pill, FIRST_STEP);
                self.side_draw(pill);
            }
        }
    }

    /// Whether something the pill shows is still moving.
    fn side_turning(&self, pill: usize) -> bool {
        match pill {
            DESKTOPS => !self.dots.settled(),
            SYSTEM => self.system_pill.turn != self.turn_target(),
            ISLAND => self.island.animating(),
            _ => false,
        }
    }

    fn side_step(&mut self, pill: usize, dt: f32) {
        let animate = self.theme.animate;
        if pill == SYSTEM {
            self.system_turn(dt);
        }
        if pill == DESKTOPS {
            self.dots.step(dt, animate);
        }
        if let Some(side) = &mut self.sides[pill] {
            let to = side.slide_target();
            side.slide = if animate { magnify::ease(side.slide, to, dt) } else { to };
        }
    }

    fn side_moving(&self, pill: usize) -> bool {
        let turning = self.side_turning(pill);
        self.sides[pill].as_ref().is_some_and(|s| s.slide != s.slide_target() || turning)
    }

    pub(crate) fn side_frame(&mut self, pill: usize, time: u32) {
        let moving = self.side_moving(pill);
        let Some(side) = &mut self.sides[pill] else { return };
        side.frame_pending = false;
        if !moving {
            side.last_frame = None;
            return;
        }
        let dt = side.last_frame.map_or(FIRST_STEP, |last| (time.wrapping_sub(last) as f32 / 1000.0).min(0.034));
        side.last_frame = Some(time);
        self.side_step(pill, dt);
        self.side_draw(pill);
    }

    /// A step of the wave on the island's own surface: the pixels as they were, with new bars, and
    /// only those damaged. False when the pill has to be painted whole.
    pub(crate) fn side_wave(&mut self) -> bool {
        let geo = self.side_geo(ISLAND);
        let rect = [geo.reach, geo.origin().1, place::widths(&geo)[ISLAND], geo.height];
        let accent = self.theme.accent;
        let Some(side) = self.sides[ISLAND].as_mut().filter(|s| s.configured && s.slide == 0.0) else { return false };
        let (w, h) = (side.at.size.0 * side.scale as i32, side.at.size.1 * side.scale as i32);
        if side.still.len() != (w * h * 4) as usize {
            return false;
        }
        let Ok((buffer, canvas)) = side.pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888) else { return false };
        let canvas = &mut canvas[..side.still.len()];
        canvas.copy_from_slice(&side.still);
        let Some([x, y, wide, tall]) = self.island.paint_wave(canvas, (w, h), rect, (geo.align, geo.zoom), side.scale, 0, accent) else { return false };
        let surface = side.layer.wl_surface();
        if buffer.attach_to(surface).is_err() {
            return false;
        }
        surface.damage_buffer(x, y, wide, tall);
        surface.frame(&self.qh, FrameCallbackData(surface.clone()));
        side.frame_pending = true;
        side.layer.commit();
        true
    }

    pub(crate) fn sides_draw(&mut self) {
        for pill in SIDES {
            self.side_draw(pill);
        }
    }

    pub(crate) fn side_draw(&mut self, pill: usize) {
        if let Err(e) = self.try_side_draw(pill) {
            eprintln!("smooth-linux: cannot draw a pill: {e}");
            self.sides[pill] = None;
        }
    }

    fn try_side_draw(&mut self, pill: usize) -> Result<(), Box<dyn std::error::Error>> {
        let waiting = self.organize_hides();
        let lifted = self.pill_lifted(pill);
        let blur = self.blurs() && !waiting;
        let look = self.look(blur);
        let geo = self.side_geo(pill);
        let (auto, hides) = (self.auto_hides(pill), self.hides(pill));
        let moving = self.side_moving(pill);
        self.organize_stale();
        let Some((scale, gone)) = self.sides[pill].as_ref().filter(|s| s.configured).map(|s| (s.scale, waiting || lifted || s.slide >= 1.0)) else { return Ok(()) };
        let face = if gone { None } else { self.pill_face(pill, geo, look, scale).cloned() };
        let Some(side) = self.sides[pill].as_mut() else { return Ok(()) };
        let scale = scale as i32;
        let (w, h) = (side.at.size.0 * scale, side.at.size.1 * scale);
        let offset = (side.slide * (geo.travel() * scale) as f32).round() as i32;
        let gone = side.slide >= 1.0;
        let (buffer, canvas) = side.pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888)?;
        let canvas = &mut canvas[..(w * h * 4) as usize];
        canvas.fill(0);
        if let Some(face) = face {
            let rows = geo.rows(offset, scale, h);
            let (stride, wide) = ((w * 4) as usize, face.width() as usize * 4);
            for y in rows.start.max(offset)..rows.end.min(h + offset) {
                let from = &face.data()[(y - offset) as usize * wide..][..wide];
                canvas[y as usize * stride..][..wide].copy_from_slice(from);
            }
        }
        side.still.clear();
        if pill == ISLAND && !gone && !waiting && !lifted && self.island.has_wave() {
            side.still.extend_from_slice(canvas);
            let rect = [geo.reach, geo.origin().1, place::widths(&geo)[pill], geo.height];
            self.island.paint_wave(canvas, (w, h), rect, (geo.align, geo.zoom), side.scale, offset, self.theme.accent);
        }

        let rect = [geo.reach, geo.origin().1, place::widths(&geo)[pill], geo.height];
        let [x, y, cw, ch] = if pill == ISLAND { self.island.span(rect, geo.align) } else { rect };
        let surface = side.layer.wl_surface();
        let shape = if lifted { Vec::new() } else { draw::rounded_rows([x, y, cw, ch], geo.radius) };
        let input = Region::new(&self.compositor)?;
        if hides && side.hidden {
            // Covered, one row: the window's tabs are right there.
            let (top, height) = geo.strip(if auto { 2 } else { 1 });
            if !side.auto_hide.strip_off() {
                input.add(x, top, cw, height);
            }
        } else {
            for &[x, y, w, h] in &shape {
                input.add(x, y, w, h);
            }
            if hides {
                // Up to the edge, or resting the pointer there would hide it again.
                let (top, height) = geo.strip(geo.gap.max(geo.radius));
                input.add(x, top, cw, height);
            }
        }
        surface.set_input_region(Some(input.wl_region()));
        if let Some(effect) = &side.effect {
            let area = Region::new(&self.compositor)?;
            let down = offset / scale;
            for &[x, y, w, h] in &shape {
                let (top, bottom) = if offset == 0 { (y, y + h) } else { geo.clip(y + down, y + h + down) };
                if bottom > top && !gone {
                    area.add(x, top, w, bottom - top);
                }
            }
            effect.set_blur_region(blur.then(|| area.wl_region()));
        }
        surface.set_buffer_scale(scale);
        surface.damage_buffer(0, 0, w, h);
        // The wave waits for each frame to be shown, so that it stops while nothing is.
        if (moving || pill == ISLAND && self.island.waving) && !side.frame_pending {
            surface.frame(&self.qh, FrameCallbackData(surface.clone()));
            side.frame_pending = true;
        }
        buffer.attach_to(surface)?;
        side.layer.commit();
        Ok(())
    }

    pub(crate) fn side_pointer(&mut self, pill: usize, conn: &Connection, event: &PointerEvent) {
        let geo = self.side_geo(pill);
        let (x, y) = event.position;
        let width = place::widths(&geo)[pill];
        let [left, _, width, _] = self.pill_shape(pill, [geo.reach, geo.origin().1, width, geo.height], geo.align);
        let pointed = (x - f64::from(left)) as f32;
        let wide = width;
        let (left, width, top, height) = (f64::from(left), f64::from(width), f64::from(geo.origin().1), f64::from(geo.height));
        let on = (left..left + width).contains(&x) && (top..top + height).contains(&y);
        let part = on.then(|| if pill == SYSTEM { self.system_pill.part(x - left, geo.zoom) } else { Part::Rest });
        let dot = on.then(|| self.dots.at((x - left) as f32, geo.zoom)).flatten().filter(|_| pill == DESKTOPS);
        let auto = self.auto_hides(pill);
        let Some(side) = &mut self.sides[pill] else { return };
        // Hidden under a window, a click on the edge is for the window.
        if side.hidden && !auto {
            if matches!(event.kind, PointerEventKind::Press { .. }) {
                side.auto_hide.press(Instant::now());
                side.over = false;
                let top = side.at.place.top;
                self.edge_press(usize::from(top));
                return self.side_draw(pill);
            }
            if side.auto_hide.strip_off() && !matches!(event.kind, PointerEventKind::Leave { .. }) {
                side.over = false;
                return;
            }
        }
        side.over = !matches!(event.kind, PointerEventKind::Leave { .. });
        if pill == ISLAND {
            let here = on && !matches!(event.kind, PointerEventKind::Leave { .. });
            self.island_point(here.then_some(pointed), wide, geo.zoom);
        }
        let Some(side) = &mut self.sides[pill] else { return };
        match event.kind {
            PointerEventKind::Leave { .. } => {
                (side.pressed, self.cursor) = (None, None);
                if pill == ISLAND {
                    self.island.pressed = None;
                }
                if pill == DESKTOPS {
                    self.dots.leave();
                }
                if pill == SYSTEM {
                    self.system_hover(None);
                }
                return;
            }
            PointerEventKind::Enter { .. } => self.cursor = None,
            PointerEventKind::Press { button, serial, .. } => {
                side.pressed = part.filter(|_| button == BTN_LEFT);
                if pill == DESKTOPS {
                    self.dots.pressed = dot.filter(|_| button == BTN_LEFT && self.menu.is_none());
                }
                self.preview_dismiss();
                if pill == ISLAND {
                    self.island_press(button == BTN_LEFT && self.menu.is_none());
                }
                if self.menu.is_some() {
                    self.close_menu();
                } else if button == BTN_RIGHT {
                    self.open_menu(x, serial, None, Some(pill));
                }
            }
            PointerEventKind::Release { button: BTN_LEFT, serial, .. } => {
                if let Some(pressed) = side.pressed.take().filter(|&p| part == Some(p)) {
                    if pill == DESKTOPS {
                        self.desktops_click(dot);
                    } else if pill == CLOCK {
                        self.toggle_panel();
                    } else if pill == ISLAND {
                        self.island_release();
                    } else if METERS.contains(&pill) {
                        self.open_settings(serial, Some("hardware"));
                    } else {
                        self.system_click(pressed);
                    }
                }
            }
            PointerEventKind::Axis { vertical, .. } if pill == SYSTEM && on => self.system_wheel(vertical),
            PointerEventKind::Axis { horizontal, vertical, .. } if pill == DESKTOPS && on => self.desktops_wheel(horizontal, vertical),
            _ => {}
        }
        if pill == SYSTEM {
            self.system_hover(part);
        }
        self.set_cursor(conn, if on { CursorIcon::Pointer } else { CursorIcon::Default });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::pills::place::BAR;

    #[test]
    fn a_stair_starts_at_the_touched_pill_or_the_left_one() {
        let ms = |n: [u64; 4]| n.map(Duration::from_millis);
        assert_eq!(stair([true; 4], None), ms([0, 70, 140, 210]));
        assert_eq!(stair([true; 4], Some(3)), ms([210, 140, 70, 0]));
        assert_eq!(stair([true; 4], Some(1)), ms([70, 0, 140, 210]));
        assert_eq!(stair([true, false, true, false], None), ms([0, 0, 70, 0]), "only the ones that move");
        assert_eq!(stair([true, false, true, false], Some(1)), ms([0, 0, 70, 0]), "touched one stays put");
    }

    #[test]
    fn a_stair_goes_by_where_the_pills_stand() {
        // The island second from the left.
        let order = [0, 2, 3, 4, 5, 6, 1];
        let ms = |n: [u64; PILLS]| n.map(Duration::from_millis);
        assert_eq!(stair_by(order, [true; PILLS], None), ms([0, 70, 105, 140, 175, 210, 35]));
        assert_eq!(stair_by(order, [true; PILLS], Some(ISLAND)), ms([35, 70, 105, 140, 175, 210, 0]));
    }

    #[test]
    fn a_long_stair_closes_up_so_the_last_starts_in_time() {
        assert_eq!(stair([true; 7], Some(3)).into_iter().max(), Some(Duration::from_millis(210)));
        assert_eq!(stair([true; 2], None), [Duration::ZERO, STEP]);
    }

    #[test]
    fn marked_pills_of_an_edge_hide_as_one_wherever_they_stand_on_it() {
        let apart = std::array::from_fn(|i| i);
        let top = [true, true, false, true, false, true, false];
        let marked = [true, true, true, true, false, false, false];
        assert_eq!(joined_up(apart, marked, top), [0, 0, 2, 0, 4, 5, 6], "not the bar below, nor the unmarked");
        assert_eq!(joined_up(apart, [false; PILLS], top), apart, "no marks, today's groups");
        assert!(!SIDES.into_iter().any(|i| Config::default().on(TOGETHER[i])) && !Config::default().on(TOGETHER[BAR]));
    }

    #[test]
    fn a_marked_pill_brings_the_neighbour_beside_it() {
        // The unmarked clock beside the marked system, the marked island apart.
        let groups = [0, 1, 2, 1, 4, 5, 6];
        let marked = [false, false, false, true, false, false, true];
        assert_eq!(joined_up(groups, marked, [true; PILLS]), [0, 1, 2, 1, 4, 5, 1]);
    }

    #[test]
    fn the_edge_listens_only_while_a_member_is_away_and_rests_for_a_covered_one() {
        let auto = Member { auto: true, ..Member::default() };
        let covered = Member { when_covered: true, ..Member::default() };
        let other = Member { group: 1, ..auto };
        let members = [Some(auto), Some(covered), Some(other), None];
        assert_eq!(edge(members, [false, false, true, true], 0), None, "all shown");
        assert_eq!(edge(members, [true, false, false, false], 0), Some((false, 1)), "one row, for the tabs");
        assert_eq!(edge(members, [true, true, false, false], 0), Some((true, 1)));
        assert_eq!(edge(members, [false, false, true, false], 1), Some((false, 2)));
    }

    #[test]
    fn a_group_is_called_and_covered_as_one_and_each_keeps_its_mode() {
        let always = Member::default();
        let auto = Member { auto: true, ..always };
        let covered = Member { when_covered: true, ..always };
        let under = Member { covered: true, ..covered };
        let of = |group, m: Member| Some(Member { group, ..m });
        // (called, may hide, has company)
        let got = together([of(0, under), of(1, covered), of(0, covered), None]);
        assert_eq!(got[..3], [(false, true, true), (false, false, false), (false, true, true)]);
        let got = together([of(0, auto), of(0, Member { calls: true, ..always }), of(0, covered), None]);
        assert_eq!(got[..3], [(true, true, true), (true, false, true), (true, false, true)]);
        assert_eq!(together([of(0, auto), None, None, None])[0], (false, true, false));
    }

    #[test]
    fn a_change_of_width_alone_is_no_move() {
        let place = Place { top: false, align: Align::Right };
        let was = At { place, size: (196, 90), gap: 8, margin: None };
        assert!(!At { size: (150, 90), margin: Some((Align::Right, 4)), ..was }.moved_from(&was));
        assert!(At { place: Place { top: true, ..place }, ..was }.moved_from(&was));
        assert!(At { size: (196, 100), ..was }.moved_from(&was), "another zoom");
        assert!(At { gap: 12, ..was }.moved_from(&was));
    }
}

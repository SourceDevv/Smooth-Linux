//! The popups of the notifications: cards that drop out of the clock pill of the active screen.
//! One surface holds them all, on a thread and a connection to the compositor of its own. What to
//! show, for how long and where is decided apart from Wayland, at the top.
use crate::notify::card::{self, Part};
use crate::config::Config;
use crate::paint::draw::{self, Geometry, Look, Panel};
use crate::paint::ease::Eases;
use crate::panels::edit::Field;
use crate::notify::notices::{self, Command, Leave, Notice, Spot, board};
use crate::panels::panel::MENU_ZOOM;
use crate::pills::sidepill::STEP;
use crate::paint::text::Font;
use crate::paint::ui::{self, Brush, El};
use crate::{pills::clock, notify::osd, sys, paint::theme};
use dbus::channel::Channel;
use resvg::tiny_skia::{BlendMode, FilterQuality, Pixmap, PixmapPaint, Transform};
use smithay_client_toolkit::{
    activation::{ActivationHandler, ActivationState, RequestData},
    background_effect::{BackgroundEffectHandler, BackgroundEffectState},
    compositor::{CompositorHandler, CompositorState, FrameCallbackData, Region},
    delegate_registry,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers, RepeatInfo},
        pointer::{BTN_LEFT, BTN_MIDDLE, CursorIcon, PointerEvent, PointerEventKind, PointerHandler, ThemeSpec, ThemedPointer},
    },
    shell::{
        WaylandSurface,
        wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface, LayerSurfaceConfigure},
    },
    shm::{Shm, ShmHandler, slot::SlotPool},
};
use std::collections::HashSet;
use std::error::Error;
use std::sync::Arc;
use std::time::{Duration, Instant};
use wayland_client::{
    Connection, QueueHandle,
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
};
use wayland_protocols::ext::background_effect::v1::client::{
    ext_background_effect_manager_v1::Capability as Effect,
    ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1,
};

/// The time of a popup whose app left it to us.
const DEFAULT: Duration = Duration::from_secs(5);
/// The least it stays once the pointer has left it.
const LINGER: Duration = Duration::from_secs(1);
const MOST: usize = 3;

struct Member {
    id: u32,
    serial: u64,
    /// The order they came in.
    seq: u64,
    urgent: bool,
    leave: Leave,
}

/// One notification, or a stack of one app's.
struct Card {
    key: u64,
    group: String,
    job: bool,
    /// Out of an opened stack: not stacked again.
    loose: bool,
    /// Oldest first; never empty.
    members: Vec<Member>,
    shown: bool,
    /// Its entrance is over, so its time counts.
    appeared: bool,
    /// The pointer stopped its time.
    held: bool,
    /// What is left while its time does not run; none for one that stays.
    left: Option<Duration>,
    until: Option<Instant>,
}

impl Card {
    fn head(&self) -> &Member {
        &self.members[self.members.len() - 1]
    }

    fn urgent(&self) -> bool {
        self.members.iter().any(|m| m.urgent)
    }

    fn restart(&mut self) {
        self.left = match self.head().leave {
            _ if self.urgent() => None,
            Leave::Default => Some(DEFAULT),
            Leave::After(time) => Some(time),
            Leave::Never => None,
        };
        (self.until, self.held) = (None, false);
    }

    fn stop(&mut self, now: Instant) {
        if let Some(until) = self.until.take() {
            self.left = Some(until.saturating_duration_since(now));
        }
    }
}

/// Which popups there are, which of them show and how long they have left.
#[derive(Default)]
struct Model {
    cards: Vec<Card>,
    /// Expired, or shown by the list: not to show again until they change.
    handled: HashSet<(u32, u64)>,
    count: u64,
}

impl Model {
    fn next_number(&mut self) -> u64 {
        self.count += 1;
        self.count
    }

    /// Follow the board's list, newest first. `keep` is a card nothing may push out.
    fn sync(&mut self, list: &[Arc<Notice>], listing: bool, keep: Option<u64>, now: Instant) {
        let wanted: Vec<&Arc<Notice>> = list.iter().rev().filter(|n| n.popup).collect();
        self.handled.retain(|h| wanted.iter().any(|n| n.id == h.0));
        if listing {
            self.handled.extend(wanted.iter().map(|n| (n.id, n.serial)));
            self.cards.clear();
            return;
        }
        for card in &mut self.cards {
            let mut changed = false;
            card.members.retain_mut(|m| {
                let Some(n) = wanted.iter().find(|n| n.id == m.id) else {
                    changed = true;
                    return false;
                };
                if m.serial != n.serial {
                    (m.serial, m.urgent, m.leave, changed) = (n.serial, n.urgent, n.leave, true);
                }
                true
            });
            if changed && !card.members.is_empty() {
                card.restart();
            }
        }
        self.cards.retain(|c| !c.members.is_empty());
        for n in wanted {
            if self.handled.contains(&(n.id, n.serial)) || self.cards.iter().any(|c| c.members.iter().any(|m| m.id == n.id)) {
                continue;
            }
            let member = Member { id: n.id, serial: n.serial, seq: self.next_number(), urgent: n.urgent, leave: n.leave };
            let job = n.progress.is_some();
            let opened = self.cards.iter().any(|c| c.loose && c.group == n.group);
            let stack = self.cards.iter().position(|c| !job && !opened && !c.job && c.group == n.group);
            let at = match stack {
                Some(at) => {
                    self.cards[at].members.push(member);
                    at
                }
                None => {
                    let key = self.next_number();
                    self.cards.push(Card { key, group: n.group.clone(), job, loose: opened, members: vec![member], shown: false, appeared: false, held: false, left: None, until: None });
                    self.cards.len() - 1
                }
            };
            self.cards[at].restart();
        }
        self.fill(keep, now);
    }

    /// Give the free places away, the oldest first; an urgent one takes a place if it has to.
    fn fill(&mut self, keep: Option<u64>, now: Instant) {
        let mut waiting: Vec<(bool, u64, u64)> = self.cards.iter().filter(|c| !c.shown).map(|c| (!c.urgent(), c.head().seq, c.key)).collect();
        waiting.sort_unstable();
        for (calm, _, key) in waiting {
            if self.cards.iter().filter(|c| c.shown).count() >= MOST {
                let out = self.cards.iter_mut().filter(|c| c.shown && !c.urgent() && Some(c.key) != keep).min_by_key(|c| c.head().seq);
                let Some(out) = out.filter(|_| !calm) else { break };
                out.stop(now);
                (out.shown, out.appeared, out.held) = (false, false, false);
            }
            if let Some(card) = self.cards.iter_mut().find(|c| c.key == key) {
                card.shown = true;
            }
        }
    }

    /// The cards on screen, newest first.
    fn visible(&self) -> Vec<&Card> {
        let mut out: Vec<&Card> = self.cards.iter().filter(|c| c.shown).collect();
        out.sort_by_key(|c| std::cmp::Reverse(c.head().seq));
        out
    }

    fn card(&self, key: u64) -> Option<&Card> {
        self.cards.iter().find(|c| c.key == key)
    }

    fn appeared(&mut self, key: u64) {
        if let Some(card) = self.cards.iter_mut().find(|c| c.key == key && c.shown) {
            card.appeared = true;
        }
    }

    /// Take a stack apart into its cards; the newest ones show first.
    fn open(&mut self, key: u64) {
        let Some(at) = self.cards.iter().position(|c| c.key == key && c.members.len() > 1) else { return };
        let stack = self.cards.remove(at);
        let free = MOST - self.cards.iter().filter(|c| c.shown).count().min(MOST);
        for (i, member) in stack.members.into_iter().rev().enumerate() {
            let key = self.next_number();
            let mut card = Card { key, group: stack.group.clone(), job: false, loose: true, members: vec![member], shown: i < free, appeared: false, held: false, left: None, until: None };
            card.restart();
            self.cards.push(card);
        }
    }

    /// Start, stop and end the times, and say whose are over.
    fn run(&mut self, now: Instant, paused: bool) -> Vec<u32> {
        for card in self.cards.iter_mut().filter(|c| c.shown && c.appeared) {
            if paused {
                card.stop(now);
                card.held = true;
            } else if let Some(left) = card.left.filter(|_| card.until.is_none()) {
                card.until = Some(now + if card.held { left.max(LINGER) } else { left });
                card.held = false;
            }
        }
        let mut over = Vec::new();
        self.cards.retain(|c| {
            let done = c.until.is_some_and(|until| until <= now);
            if done {
                over.extend(c.members.iter().map(|m| (m.id, m.serial)));
            }
            !done
        });
        self.handled.extend(over.iter().copied());
        if !over.is_empty() {
            self.fill(None, now);
        }
        over.into_iter().map(|o| o.0).collect()
    }

    fn deadline(&self) -> Option<Instant> {
        self.cards.iter().filter_map(|c| c.until).min()
    }
}

/// Where the stack goes: its left edge, whether it hangs from the top, and how far from that edge
/// of the screen its first card starts.
fn column(spot: Option<&Spot>, screen: (i32, i32), width: i32, gap: i32) -> (i32, bool, i32) {
    let across = |middle: i32| (middle - width / 2).min(screen.0 - gap - width).max(gap);
    match spot {
        None => (across(screen.0 / 2), true, gap),
        Some(spot) => {
            let [x, y, w, h] = spot.pill;
            let edge = if spot.top { y + h + gap } else { screen.1 - y + gap };
            (across(x + w / 2), spot.top, edge)
        }
    }
}

/// The top of each card, newest first, in a surface `height` high on the screen edge the stack
/// hangs from.
fn tops(heights: &[f32], top: bool, edge: f32, height: f32, between: f32) -> Vec<f32> {
    let total = heights.iter().sum::<f32>() + between * heights.len().saturating_sub(1) as f32;
    let mut y = if top { edge } else { (height - edge - total).max(0.0) };
    heights.iter().map(|h| {
        let at = y;
        y += h + between;
        at.round()
    }).collect()
}

// The sizes of the design, at zoom 1.
const BETWEEN: f32 = 13.0;
/// How far in from the sides and how far below the card each glass of a stack peeks out.
const PEEKS: [(f32, f32); 2] = [(14.0, 17.0), (29.0, 27.0)];
const CLOSE: f32 = 26.0;
/// Room for three of the tallest cards.
const COLUMN: f32 = 1000.0;

const ENTER: Duration = Duration::from_millis(220);
const MOVE: Duration = Duration::from_millis(180);
const GONE: Duration = Duration::from_millis(140);
/// How long to wait for an activation token.
const TOKEN: Duration = Duration::from_millis(300);

/// A card as painted, on screen or on its way out.
struct Sprite {
    key: u64,
    /// The notice it shows, the newest of a stack.
    id: u32,
    at: i64,
    /// All that its picture was painted from.
    stamp: String,
    elements: Vec<El<Part>>,
    /// The card without what peeks out below it, in logical pixels.
    size: (f32, f32),
    peeks: usize,
    /// Glass and content with the shadow's room around them, in the byte order of the buffer.
    pixels: Option<Pixmap>,
    /// The top it goes to, in the surface.
    top: f32,
    /// Where it is now, `[x, y, w, h]` in the surface.
    rect: [f32; 4],
    /// When it starts to come in; set as the surface is first drawn with it.
    enters: Option<Instant>,
    leaving: bool,
    /// How far in it is, 0 to 1, as last drawn.
    alpha: f32,
}

impl Sprite {
    fn height(&self) -> f32 {
        self.size.1 + self.peeks.checked_sub(1).map_or(0.0, |i| (PEEKS[i].1 * self.size.0 / card::WIDTH).round())
    }

    /// The close button sticks out of the card.
    fn close(&self) -> [f32; 4] {
        let side = CLOSE * self.size.0 / card::WIDTH;
        [self.rect[0] + self.rect[2] - side / 2.0, self.rect[1] - side / 2.0, side, side]
    }

    fn part(&self, x: f32, y: f32) -> Option<Part> {
        let within = |[rx, ry, w, h]: [f32; 4]| (rx..rx + w).contains(&x) && (ry..ry + h).contains(&y);
        if within(self.close()) {
            return Some(Part::Close);
        }
        let hit = ui::hit(&self.elements, x - self.rect[0], y - self.rect[1]).map(|h| h.0);
        hit.or_else(|| within(self.rect).then_some(Part::Card))
    }
}

/// The surface while there are cards, and the look read for it.
struct Stage {
    layer: LayerSurface,
    effect: Option<ExtBackgroundEffectSurfaceV1>,
    output: wl_output::WlOutput,
    name: String,
    config: Config,
    theme: theme::Theme,
    fonts: (Font, Font),
    screen: (i32, i32),
    /// Of the spot, or worked out without one; the cards' is smaller on a narrow screen.
    zoom: f32,
    geo: Geometry,
    scale: u32,
    /// As `column` says.
    place: (i32, bool, i32),
    /// What was asked for and what there is: less beside other panels.
    asked: (i32, i32),
    size: (i32, i32),
    configured: bool,
    frame_pending: bool,
    overlay: bool,
    typing: bool,
}

struct Replying {
    key: u64,
    id: u32,
    field: Field,
}

/// What waits for an activation token.
enum Want {
    Open(u32),
    Press(u32, String),
}

struct Popups {
    qh: QueueHandle<Popups>,
    registry: RegistryState,
    seats: SeatState,
    outputs: OutputState,
    compositor: CompositorState,
    layer_shell: LayerShell,
    shm: Shm,
    effects: BackgroundEffectState,
    activation: Option<ActivationState>,
    conn: Connection,
    pool: SlotPool,
    /// To ask KWin which screen is the active one.
    bus: Option<Channel>,
    model: Model,
    stage: Option<Stage>,
    /// Newest first, the ones leaving among them.
    sprites: Vec<Sprite>,
    eases: Eases<(u64, u8)>,
    pointer: Option<ThemedPointer>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    seat: Option<wl_seat::WlSeat>,
    /// Where the pointer is on the surface.
    at: Option<(f32, f32)>,
    hover: Option<(u64, Part)>,
    pressed: Option<(u64, Part)>,
    cursor: Option<CursorIcon>,
    replying: Option<Replying>,
    modifiers: Modifiers,
    repeat: Option<(Duration, Duration)>,
    held: Option<(KeyEvent, Instant)>,
    wanted: Vec<(u64, Want, Instant)>,
    asked: u64,
}

impl Popups {
    fn send(want: Want, token: Option<String>) {
        board().send(match want {
            Want::Open(id) => Command::Open(id, token),
            Want::Press(id, key) => Command::Press(id, key, token),
        });
    }

    /// Ask for a token first, so the app may raise its window.
    fn with_token(&mut self, want: Want, serial: u32) {
        let (Some(activation), Some(seat), Some(stage)) = (&self.activation, &self.seat, &self.stage) else { return Popups::send(want, None) };
        self.asked += 1;
        let data = RequestData { app_id: None, seat_and_serial: Some((seat.clone(), serial)), surface: Some(stage.layer.wl_surface().clone()), udata: self.asked };
        activation.request_token(&self.qh, data);
        self.wanted.push((self.asked, want, Instant::now() + TOKEN));
    }

    /// Look at the board again and show what it says.
    fn update(&mut self) {
        let now = Instant::now();
        let (list, listing, spots) = board().look(|s| (s.list.clone(), s.spots.values().any(|s| s.listing), s.spots.clone()));
        self.model.sync(&list, listing, self.replying.as_ref().map(|r| r.key), now);
        if self.replying.as_ref().is_some_and(|r| !self.model.card(r.key).is_some_and(|c| c.shown && c.members.iter().any(|m| m.id == r.id))) {
            self.replying = None;
        }
        if self.stage.is_none() {
            self.sprites.clear();
            if self.model.visible().is_empty() {
                return;
            }
            self.appear(&spots);
        }
        self.arrange(&list, &spots);
        // Cards that moved or changed may have something else under the pointer.
        if self.point() {
            self.arrange(&list, &spots);
        }
        self.draw();
    }

    /// Make the surface on the active screen.
    fn appear(&mut self, spots: &std::collections::HashMap<String, Spot>) {
        let active = self.bus.as_ref().and_then(osd::active_screen);
        let Some(output) = osd::output_named(&self.outputs, active) else { return };
        let Some(osd::Style { config, theme, regular, bold }) = osd::Style::load() else {
            eprintln!("smooth-linux: no font for the notifications");
            return;
        };
        let info = self.outputs.info(&output);
        let screen = info.as_ref().and_then(|i| i.logical_size).unwrap_or((1920, 1080));
        let name = info.as_ref().and_then(|i| i.name.clone()).unwrap_or_default();
        let zoom = spots.get(&name).map_or_else(|| draw::zoom(screen, 0, 0, [0.0; crate::pills::place::PILLS], &config), |s| s.zoom);
        let surface = self.compositor.create_surface(&self.qh);
        let effect = self.effects.get_background_effect(&surface, &self.qh).ok();
        let layer = self.layer_shell.create_layer_surface(&self.qh, surface, Layer::Top, Some(crate::NAMESPACE), Some(&output));
        layer.set_exclusive_zone(0);
        layer.set_keyboard_interactivity(KeyboardInteractivity::None);
        let scale = info.map_or(1, |i| i.scale_factor.max(1) as u32);
        let geo = Geometry::new(zoom, 0, &config);
        self.eases = Eases::new();
        self.eases.animate = theme.animate;
        // No buffer yet: `arrange` gives it its size, and it is drawn once configured.
        self.stage = Some(Stage { layer, effect, output, name, config, theme, fonts: (regular, bold), screen, zoom, geo, scale, place: (0, true, -1), asked: (0, 0), size: (0, 0), configured: false, frame_pending: false, overlay: false, typing: false });
    }

    /// Give each card its picture and its place, and the surface what they need.
    fn arrange(&mut self, list: &[Arc<Notice>], spots: &std::collections::HashMap<String, Spot>) {
        let Some(stage) = &mut self.stage else { return };
        let spot = spots.get(&stage.name);
        if let Some(spot) = spot.filter(|s| s.zoom != stage.zoom) {
            (stage.zoom, stage.geo) = (spot.zoom, Geometry::new(spot.zoom, 0, &stage.config));
            self.sprites.iter_mut().for_each(|s| s.stamp.clear());
        }
        let gap = spot.map_or(stage.geo.gap, |s| s.gap);
        let zoom = (stage.zoom * MENU_ZOOM).min((stage.screen.0 - gap * 2) as f32 / card::WIDTH);
        let width = (card::WIDTH * zoom).round();
        let unix = clock::unix();
        let blur = self.effects.capabilities().is_some_and(|c| c.contains(Effect::Blur)) && stage.effect.is_some();
        let look = stage.theme.look(&stage.config, blur);

        let visible = self.model.visible();
        for sprite in &mut self.sprites {
            sprite.leaving |= !visible.iter().any(|c| c.key == sprite.key);
        }
        for card in &visible {
            let Some(notice) = list.iter().find(|n| n.id == card.head().id) else { continue };
            let at = self.sprites.iter().position(|s| s.key == card.key).unwrap_or_else(|| {
                self.sprites.push(Sprite { key: card.key, id: 0, at: 0, stamp: String::new(), elements: Vec::new(), size: (0.0, 0.0), peeks: 0, pixels: None, top: 0.0, rect: [0.0; 4], enters: None, leaving: false, alpha: 0.0 });
                self.sprites.len() - 1
            });
            let sprite = &mut self.sprites[at];
            let reply = self.replying.as_ref().filter(|r| r.key == card.key).map(|r| &r.field);
            let hover = self.hover.filter(|h| h.0 == card.key).map(|h| h.1);
            let more = card.members.len() - 1;
            let stamp = format!("{} {:?} {more} {hover:?} {reply:?} {} {} {} {blur}", notice.serial, notice.progress, card::ago(notice.at, unix), stage.scale, width);
            // A leaving one that comes back keeps its picture until this.
            (sprite.leaving, sprite.id, sprite.at) = (false, notice.id, notice.at);
            if sprite.stamp != stamp {
                let shown = card::Shown { width, zoom, now: unix, more, reply, hovered: hover.is_some(), fonts: &stage.fonts, accent: stage.theme.accent };
                let (elements, height) = card::lay_out(notice, &shown);
                (sprite.elements, sprite.size, sprite.peeks, sprite.stamp) = (elements, (width, height.round()), more.min(PEEKS.len()), stamp);
                sprite.pixels = picture(sprite, &stage.geo, zoom, &look, stage, hover, reply.is_some());
            }
        }
        // Newest first; the leaving ones stay where they are.
        let order: Vec<u64> = visible.iter().map(|c| c.key).collect();
        self.sprites.sort_by_key(|s| order.iter().position(|&k| k == s.key).unwrap_or(usize::MAX));

        let reach = stage.geo.reach;
        let place = column(spot, stage.screen, width as i32, gap);
        let size = (width as i32 + reach * 2, stage.screen.1.min(place.2 + (COLUMN * zoom).round() as i32));
        if (place, size) != (stage.place, stage.asked) {
            let (left, top, _) = place;
            stage.layer.set_anchor(Anchor::LEFT | if top { Anchor::TOP } else { Anchor::BOTTOM });
            stage.layer.set_margin(0, 0, 0, left - reach);
            stage.layer.set_size(size.0 as u32, size.1 as u32);
            // Once configured it may be drawn at its new size at once.
            (stage.place, stage.asked, stage.size) = (place, size, size);
            stage.layer.commit();
        }
        self.restack();

        let Some(stage) = &mut self.stage else { return };
        let overlay = visible_urgent(&self.model);
        let typing = self.replying.is_some();
        if (overlay, typing) != (stage.overlay, stage.typing) {
            (stage.overlay, stage.typing) = (overlay, typing);
            stage.layer.set_layer(if overlay { Layer::Overlay } else { Layer::Top });
            stage.layer.set_keyboard_interactivity(if typing { KeyboardInteractivity::Exclusive } else { KeyboardInteractivity::None });
            stage.layer.commit();
        }
    }

    /// Where each card goes, from the height the surface has.
    fn restack(&mut self) {
        let Some(stage) = &self.stage else { return };
        let heights: Vec<f32> = self.sprites.iter().filter(|s| !s.leaving).map(Sprite::height).collect();
        let zoom = self.sprites.first().map_or(1.0, |s| s.size.0 / card::WIDTH);
        let (_, top, edge) = stage.place;
        let at = tops(&heights, top, edge as f32, stage.size.1 as f32, (BETWEEN * zoom).round());
        for (sprite, y) in self.sprites.iter_mut().filter(|s| !s.leaving).zip(at) {
            sprite.top = y;
        }
    }

    fn draw(&mut self) {
        if let Err(e) = self.try_draw() {
            eprintln!("smooth-linux: cannot draw the notifications: {e}");
            self.stage = None;
            self.sprites.clear();
        }
    }

    fn try_draw(&mut self) -> Result<(), Box<dyn Error>> {
        let blur = self.effects.capabilities().is_some_and(|c| c.contains(Effect::Blur));
        let Some(stage) = self.stage.as_mut().filter(|s| s.configured) else { return Ok(()) };
        let now = Instant::now();
        self.eases.tick(now);
        let scale = stage.scale as f32;
        let (width, height) = stage.size;
        let reach = stage.geo.reach as f32;
        let (_, top, _) = stage.place;
        // One after another, the nearest to the pill first.
        let step = if stage.theme.animate { STEP } else { Duration::ZERO };
        let mut last = self.sprites.iter().filter_map(|s| s.enters).max();
        let count = self.sprites.len();
        for i in 0..count {
            let sprite = &mut self.sprites[if top { i } else { count - 1 - i }];
            if sprite.enters.is_none() {
                last = Some(last.map_or(now, |l| now.max(l + step)));
                sprite.enters = last;
            }
        }
        let mut waiting = false;
        for sprite in &mut self.sprites {
            let due = sprite.enters.is_some_and(|at| now >= at);
            waiting |= !due && !sprite.leaving;
            let shown = if due && !sprite.leaving { 1.0 } else { 0.0 };
            let alpha = self.eases.from((sprite.key, 0), 0.0, shown, if sprite.leaving { GONE } else { ENTER });
            let y = self.eases.toward((sprite.key, 1), sprite.top, MOVE);
            let (w, h) = (sprite.size.0, sprite.height());
            // Out of the pill: from its side, growing.
            let away = if sprite.leaving { 0.0 } else { (1.0 - alpha) * (sprite.size.1 * 0.5 + stage.geo.gap as f32) };
            let size = 0.85 + 0.15 * alpha;
            let y = y + if top { -away } else { away };
            sprite.alpha = alpha;
            sprite.rect = [reach + w * (1.0 - size) / 2.0, if top { y } else { y + h * (1.0 - size) }, w * size, sprite.size.1 * size];
            if alpha >= 1.0 && !sprite.leaving {
                self.model.appeared(sprite.key);
            }
        }
        self.sprites.retain(|s| !s.leaving || s.alpha > 0.0);
        if self.sprites.is_empty() {
            self.stage = None;
            (self.at, self.hover, self.pressed, self.cursor) = (None, None, None, None);
            return Ok(());
        }
        let sprites = &self.sprites;
        self.eases.keep(|k| sprites.iter().any(|s| s.key == k.0));

        let mut canvas = Pixmap::new(width as u32 * stage.scale, height as u32 * stage.scale).ok_or("empty surface")?;
        let area = Region::new(&self.compositor)?;
        let touch = Region::new(&self.compositor)?;
        let radius = |s: &Sprite| card::RADIUS * s.size.0 / card::WIDTH;
        // The newest over the others' shadows.
        for sprite in self.sprites.iter().rev() {
            let Some(pixels) = &sprite.pixels else { continue };
            let alpha = sprite.alpha;
            if alpha <= 0.0 {
                continue;
            }
            let [x, y, w, h] = sprite.rect;
            let size = w / sprite.size.0;
            let paint = PixmapPaint { opacity: alpha, quality: FilterQuality::Bilinear, ..Default::default() };
            let (mut left, mut upper) = ((x - reach * size) * scale, (y - reach * size) * scale);
            if size == 1.0 {
                (left, upper) = (left.round(), upper.round());
            }
            canvas.draw_pixmap(0, 0, pixels.as_ref(), &paint, Transform::from_row(size, 0.0, 0.0, size, left, upper), None);

            let whole = [x, y, w, sprite.height() * size];
            let rect = whole.map(|v| v.round() as i32);
            if alpha > 0.5 {
                for [x, y, w, h] in draw::rounded_rows(rect, (radius(sprite) * size).round() as i32) {
                    area.add(x, y, w, h);
                }
            }
            if !sprite.leaving {
                touch.add(rect[0], rect[1], rect[2], h.max(whole[3]).round() as i32);
                let [x, y, w, h] = sprite.close().map(|v| v.round() as i32);
                touch.add(x, y, w, h);
            }
        }

        let (w, h) = (canvas.width() as i32, canvas.height() as i32);
        let (buffer, bytes) = self.pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888)?;
        bytes[..canvas.data().len()].copy_from_slice(canvas.data());
        let surface = stage.layer.wl_surface();
        if let Some(effect) = &stage.effect {
            effect.set_blur_region(blur.then(|| area.wl_region()));
        }
        surface.set_input_region(Some(touch.wl_region()));
        surface.set_buffer_scale(stage.scale as i32);
        surface.damage_buffer(0, 0, w, h);
        if (waiting || self.eases.moving()) && !stage.frame_pending {
            surface.frame(&self.qh, FrameCallbackData(surface.clone()));
            stage.frame_pending = true;
        }
        buffer.attach_to(surface)?;
        stage.layer.commit();
        Ok(())
    }

    /// What is under the pointer; says whether that changed, and shows the cursor for it.
    fn point(&mut self) -> bool {
        let under = self.at.and_then(|(x, y)| self.sprites.iter().filter(|s| !s.leaving).find_map(|s| Some((s.key, s.part(x, y)?))));
        let cursor = under.map_or(CursorIcon::Default, |(key, part)| match part {
            Part::Field => CursorIcon::Text,
            Part::Card if !self.acts(key) => CursorIcon::Default,
            _ => CursorIcon::Pointer,
        });
        if self.at.is_some() && self.cursor != Some(cursor) && self.pointer.as_ref().is_some_and(|p| p.set_cursor(&self.conn, cursor).is_ok()) {
            self.cursor = Some(cursor);
        }
        std::mem::replace(&mut self.hover, under) != under
    }

    /// Whether a click on the card itself does something.
    fn acts(&self, key: u64) -> bool {
        let Some(card) = self.model.card(key) else { return false };
        card.members.len() > 1 || board().look(|s| s.find(card.head().id).is_some_and(|n| n.opens))
    }

    fn close(&mut self, key: u64) {
        for member in self.model.card(key).iter().flat_map(|c| &c.members) {
            board().send(Command::Close(member.id));
        }
    }

    fn click(&mut self, key: u64, part: Part, serial: u32) {
        let Some(card) = self.model.card(key) else { return };
        let (id, stacked) = (card.head().id, card.members.len() > 1);
        let Some(notice) = board().look(|s| s.find(id).cloned()) else { return };
        match part {
            Part::Close => self.close(key),
            Part::Card if stacked => self.model.open(key),
            Part::Card if notice.opens => self.with_token(Want::Open(id), serial),
            Part::Button(i) => {
                if let Some(button) = notice.buttons.get(i) {
                    self.with_token(Want::Press(id, button.0.clone()), serial);
                }
            }
            Part::Reply => self.replying = Some(Replying { key, id, field: Field::default() }),
            Part::Send => self.reply(),
            Part::Pause => {
                if let Some(progress) = &notice.progress {
                    board().send(Command::Pause(id, !progress.paused));
                }
            }
            Part::Cancel => board().send(Command::Cancel(id)),
            Part::Card | Part::Field => {}
        }
    }

    fn reply(&mut self) {
        if let Some(reply) = self.replying.take_if(|r| !r.field.text.trim().is_empty()) {
            board().send(Command::Reply(reply.id, reply.field.text));
        }
    }

    fn typed(&mut self, event: &KeyEvent) {
        let Some(replying) = &mut self.replying else { return };
        let (field, shift, ctrl) = (&mut replying.field, self.modifiers.shift, self.modifiers.ctrl);
        match event.keysym {
            Keysym::Return | Keysym::KP_Enter => self.reply(),
            Keysym::Escape => self.replying = None,
            Keysym::BackSpace => field.backspace(),
            Keysym::Delete => field.delete(),
            Keysym::Left => field.left(shift),
            Keysym::Right => field.right(shift),
            Keysym::Home => field.home(shift),
            Keysym::End => field.end(shift),
            Keysym::a | Keysym::A if ctrl => field.select_all(),
            _ if !ctrl => field.insert(&event.utf8.clone().unwrap_or_default().replace(|c: char| c.is_control(), "")),
            _ => return,
        }
        self.update();
    }

    /// Everything that is due now, and how long to sleep.
    fn tick(&mut self) -> Option<Duration> {
        let now = Instant::now();
        let mut i = 0;
        while i < self.wanted.len() {
            if self.wanted[i].2 <= now {
                Popups::send(self.wanted.remove(i).1, None);
            } else {
                i += 1;
            }
        }
        if let Some((event, at)) = self.held.clone().filter(|_| self.replying.is_some()) && at <= now {
            self.held = self.repeat.map(|r| (event.clone(), now + r.1));
            self.typed(&event);
        }
        let unix = clock::unix();
        // How long ago says something else, or a screen went and the cards need another.
        let stale = self.sprites.iter().any(|s| !s.leaving && !s.stamp.contains(&card::ago(s.at, unix)));
        if stale || self.stage.is_none() && !self.model.visible().is_empty() && self.outputs.outputs().next().is_some() {
            self.update();
        }
        let paused = self.hover.is_some() || self.replying.is_some();
        let over = self.model.run(now, paused);
        if !over.is_empty() {
            over.into_iter().for_each(|id| board().send(Command::Expired(id)));
            self.update();
            self.model.run(now, paused);
        }
        let label = self.sprites.iter().filter(|s| !s.leaving && unix - s.at < 3600).map(|s| 60 - (unix - s.at).max(0) % 60).min();
        let held = self.held.as_ref().filter(|_| self.replying.is_some()).map(|h| h.1);
        let next = self.wanted.iter().map(|w| w.2).chain(self.model.deadline()).chain(held).min();
        let next = next.map(|at| at.saturating_duration_since(now));
        next.into_iter().chain(label.map(|s| Duration::from_secs(s as u64))).min()
    }
}

fn visible_urgent(model: &Model) -> bool {
    model.visible().iter().any(|c| c.urgent())
}

/// A card's glass, the edges of its stack and its content, in the byte order of the buffer.
fn picture(sprite: &Sprite, geo: &Geometry, zoom: f32, look: &Look, stage: &Stage, hover: Option<Part>, typing: bool) -> Option<Pixmap> {
    let (w, h) = sprite.size;
    let (m, scale) = (geo.reach as f32, stage.scale);
    let size = ((w + m * 2.0) as i32, (sprite.height() + m * 2.0).ceil() as i32);
    let radius = card::RADIUS * zoom;
    let mut out = Pixmap::new(size.0 as u32 * scale, size.1 as u32 * scale)?;
    let rects: Vec<[f32; 4]> = std::iter::once((0.0, 0.0)).chain(PEEKS.into_iter().take(sprite.peeks)).map(|(inset, down)| [m + inset * zoom, m + down * zoom, w - inset * zoom * 2.0, h]).collect();
    // The farthest first, each with what is in front of it cut away, as the glass lets it show.
    for i in (0..rects.len()).rev() {
        let mut glass = Panel { size, rect: rects[i], radius, reach: geo.reach as f32, drop: geo.drop as f32, zoom }.paint(look, scale)?;
        let mut front = Pixmap::new(glass.width(), glass.height())?;
        for rect in &rects[..i] {
            draw::fill(&mut front.as_mut(), rect.map(|v| v * scale as f32), radius * scale as f32, [1.0; 4]);
        }
        let cut = PixmapPaint { blend_mode: BlendMode::DestinationOut, ..Default::default() };
        glass.draw_pixmap(0, 0, front.as_ref(), &cut, Transform::identity(), None);
        out.draw_pixmap(0, 0, glass.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
    }
    let elements: Vec<El<Part>> = sprite.elements.iter().map(|el| moved(el, m)).collect();
    // The card itself is not lit: only what has a button's shape.
    let hover = hover.filter(|&p| p != Part::Card && p != Part::Field);
    let brush = Brush { regular: &stage.fonts.0, bold: &stage.fonts.1, accent: stage.theme.accent, zoom, scale, hover, focus: typing.then_some(Part::Field) };
    let content = ui::paint(&elements, (size.0 as f32, size.1 as f32), &brush)?;
    out.draw_pixmap(0, 0, content.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
    crate::swap_red_blue(out.data_mut());
    Some(out)
}

fn moved(el: &El<Part>, by: f32) -> El<Part> {
    let mut el = el.clone().moved(by, by);
    // A card without its own fill has nothing to light.
    el.id = el.id.filter(|&id| id != Part::Card);
    el
}

/// Run the popups on a thread of their own. Without what they need they say so and end.
pub fn start() {
    let thread = std::thread::Builder::new().name("popups".into()).spawn(|| {
        if let Err(e) = run() {
            eprintln!("smooth-linux: no notification popups: {e}");
        }
    });
    if let Err(e) = thread {
        eprintln!("smooth-linux: no notification popups: {e}");
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let wake = board().listen()?;
    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<Popups>(&conn)?;
    let qh = queue.handle();
    let shm = Shm::bind(&globals, &qh)?;
    let mut popups = Popups {
        registry: RegistryState::new(&globals),
        seats: SeatState::new(&globals, &qh),
        outputs: OutputState::new(&globals, &qh),
        compositor: CompositorState::bind(&globals, &qh)?,
        layer_shell: LayerShell::bind(&globals, &qh)?,
        effects: BackgroundEffectState::new(&globals, &qh),
        activation: ActivationState::bind(&globals, &qh).ok(),
        pool: SlotPool::new(1 << 20, &shm)?,
        shm,
        bus: osd::session().ok(),
        model: Model::default(),
        stage: None,
        sprites: Vec::new(),
        eases: Eases::new(),
        pointer: None,
        keyboard: None,
        seat: None,
        at: None,
        hover: None,
        pressed: None,
        cursor: None,
        replying: None,
        modifiers: Modifiers::default(),
        repeat: None,
        held: None,
        wanted: Vec::new(),
        asked: 0,
        conn: conn.clone(),
        qh,
    };
    // Learn the screens and what the compositor can do.
    queue.roundtrip(&mut popups)?;
    popups.update();
    loop {
        let timeout = popups.tick();
        if sys::dispatch(&mut queue, &mut popups, &[std::os::fd::AsFd::as_fd(&wake)], timeout)? {
            notices::drain(&wake);
            popups.update();
        }
    }
}

impl PointerHandler for Popups {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for event in events {
            if self.stage.as_ref().is_none_or(|s| s.layer.wl_surface() != &event.surface) {
                continue;
            }
            self.at = Some((event.position.0 as f32, event.position.1 as f32));
            match event.kind {
                PointerEventKind::Enter { .. } => self.cursor = None,
                PointerEventKind::Leave { .. } => (self.at, self.pressed) = (None, None),
                _ => {}
            }
            if self.point() {
                self.update();
            }
            match event.kind {
                PointerEventKind::Press { button: BTN_LEFT, .. } => self.pressed = self.hover,
                PointerEventKind::Release { button: BTN_LEFT, serial, .. } => {
                    if let Some((key, part)) = self.pressed.take().filter(|&p| Some(p) == self.hover) {
                        self.click(key, part, serial);
                        self.update();
                    }
                }
                PointerEventKind::Release { button: BTN_MIDDLE, .. } => {
                    if let Some((key, _)) = self.hover {
                        self.close(key);
                    }
                }
                _ => {}
            }
        }
    }
}

impl KeyboardHandler for Popups {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {
        self.held = None;
    }
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        let repeats = !matches!(event.keysym, Keysym::Return | Keysym::KP_Enter | Keysym::Escape);
        self.held = self.repeat.filter(|_| repeats).map(|(delay, _)| (event.clone(), Instant::now() + delay));
        self.typed(&event);
    }
    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        self.typed(&event);
    }
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        if self.held.as_ref().is_some_and(|h| h.0.raw_code == event.raw_code) {
            self.held = None;
        }
    }
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, modifiers: Modifiers, _: RawModifiers, _: u32) {
        self.modifiers = modifiers;
    }
    fn update_repeat_info(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, info: RepeatInfo) {
        self.repeat = match info {
            RepeatInfo::Repeat { rate, delay } => Some((Duration::from_millis(delay.into()), Duration::from_millis(u64::from(1000 / rate).max(1)))),
            RepeatInfo::Disable => None,
        };
    }
}

impl SeatHandler for Popups {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            match self.seats.get_keyboard(qh, &seat, None) {
                Ok(keyboard) => self.keyboard = Some(keyboard),
                Err(e) => eprintln!("smooth-linux: no keyboard: {e}"),
            }
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            let cursor = self.compositor.create_surface(qh);
            match self.seats.get_pointer_with_theme::<Self, ()>(qh, &seat, self.shm.wl_shm(), cursor, ThemeSpec::default()) {
                Ok(pointer) => self.pointer = Some(pointer),
                Err(e) => eprintln!("smooth-linux: no pointer: {e}"),
            }
        }
        self.seat = Some(seat);
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Keyboard
            && let Some(keyboard) = self.keyboard.take()
        {
            keyboard.release();
            self.held = None;
        }
        if capability == Capability::Pointer
            && let Some(pointer) = self.pointer.take()
        {
            pointer.pointer().release();
            // No leave event follows a pointer that is unplugged.
            (self.at, self.pressed) = (None, None);
            self.update();
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl CompositorHandler for Popups {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, factor: i32) {
        if let Some(stage) = self.stage.as_mut().filter(|s| s.layer.wl_surface() == surface) {
            stage.scale = factor.max(1) as u32;
            self.update();
        }
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: &wl_surface::WlSurface, _: u32) {
        if let Some(stage) = self.stage.as_mut().filter(|s| s.layer.wl_surface() == surface) {
            stage.frame_pending = false;
            self.draw();
            // What is under a pointer that rests may have moved.
            if self.point() {
                self.update();
            }
        }
    }
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl LayerShellHandler for Popups {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface) {
        if self.stage.as_ref().is_some_and(|s| s.layer.wl_surface() == layer.wl_surface()) {
            (self.stage, self.at, self.hover) = (None, None, None);
        }
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface, configure: LayerSurfaceConfigure, _: u32) {
        if let Some(stage) = self.stage.as_mut().filter(|s| s.layer.wl_surface() == layer.wl_surface()) {
            stage.configured = true;
            // Less than asked for beside other panels.
            if configure.new_size.1 > 0 && configure.new_size.1 as i32 != stage.size.1 {
                stage.size.1 = configure.new_size.1 as i32;
                self.restack();
            }
            self.draw();
        }
    }
}

impl ActivationHandler for Popups {
    type RequestUdata = u64;

    fn new_token(&mut self, token: String, data: &RequestData<u64>) {
        if let Some(at) = self.wanted.iter().position(|w| w.0 == data.udata) {
            Popups::send(self.wanted.remove(at).1, Some(token));
        }
    }
}

impl OutputHandler for Popups {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, output: wl_output::WlOutput) {
        let size = self.outputs.info(&output).and_then(|i| i.logical_size);
        if let Some((stage, size)) = self.stage.as_mut().filter(|s| s.output == output).zip(size)
            && stage.screen != size
        {
            stage.screen = size;
            self.update();
        }
    }
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, output: wl_output::WlOutput) {
        if self.stage.as_ref().is_some_and(|s| s.output == output) {
            (self.stage, self.at, self.hover) = (None, None, None);
        }
    }
}

impl BackgroundEffectHandler for Popups {
    fn background_effect_state(&mut self) -> &mut BackgroundEffectState {
        &mut self.effects
    }
    fn update_capabilities(&mut self) {
        self.update();
    }
}

impl ShmHandler for Popups {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Popups {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}

delegate_registry!(Popups);
smithay_client_toolkit::delegate_dispatch2!(Popups);

#[cfg(test)]
mod tests {
    use super::*;

    fn notice(id: u32, group: &str) -> Arc<Notice> {
        Arc::new(Notice {
            id,
            serial: 1,
            group: group.into(),
            app: group.into(),
            title: String::new(),
            body: Vec::new(),
            icon: None,
            picture: None,
            urgent: false,
            buttons: Vec::new(),
            opens: false,
            reply: None,
            progress: None,
            at: 0,
            leave: Leave::Default,
            transient: false,
            popup: true,
            missed: false,
        })
    }

    fn with(n: Arc<Notice>, change: impl FnOnce(&mut Notice)) -> Arc<Notice> {
        let mut n = Arc::unwrap_or_clone(n);
        change(&mut n);
        Arc::new(n)
    }

    /// As the board keeps them, newest first.
    fn board_of(oldest_first: &[Arc<Notice>]) -> Vec<Arc<Notice>> {
        oldest_first.iter().rev().cloned().collect()
    }

    fn apart(ids: std::ops::RangeInclusive<u32>) -> Vec<Arc<Notice>> {
        ids.map(|i| notice(i, &i.to_string())).collect()
    }

    fn ids(model: &Model) -> Vec<u32> {
        model.visible().iter().map(|c| c.head().id).collect()
    }

    fn appear_all(model: &mut Model) {
        let keys: Vec<u64> = model.visible().iter().map(|c| c.key).collect();
        keys.into_iter().for_each(|k| model.appeared(k));
    }

    #[test]
    fn three_show_and_the_others_wait_their_turn() {
        let (mut model, t) = (Model::default(), Instant::now());
        let list = board_of(&apart(1..=5));
        model.sync(&list, false, None, t);
        assert_eq!(ids(&model), [3, 2, 1], "newest on top");
        appear_all(&mut model);
        assert_eq!(model.run(t, false), []);
        assert_eq!(model.run(t + Duration::from_secs(5), false), [1, 2, 3]);
        assert_eq!(ids(&model), [5, 4]);
        // The board still asks for them until the server has heard.
        model.sync(&list, false, None, t);
        assert_eq!(ids(&model), [5, 4]);
    }

    #[test]
    fn an_urgent_one_takes_the_oldest_place_and_stays() {
        let (mut model, t) = (Model::default(), Instant::now());
        let mut all = apart(1..=3);
        model.sync(&board_of(&all), false, None, t);
        appear_all(&mut model);
        model.run(t, false);
        all.push(with(notice(4, "4"), |n| n.urgent = true));
        model.sync(&board_of(&all), false, None, t + Duration::from_secs(3));
        assert_eq!(ids(&model), [4, 3, 2]);
        appear_all(&mut model);
        model.run(t + Duration::from_secs(3), false);
        // The one that went back comes with the time it had left.
        assert_eq!(model.run(t + Duration::from_secs(5), false), [2, 3]);
        assert_eq!(ids(&model), [4, 1]);
        appear_all(&mut model);
        model.run(t + Duration::from_secs(5), false);
        assert_eq!(model.run(t + Duration::from_secs(7), false), [1]);
        assert_eq!(model.deadline(), None, "urgent");
    }

    #[test]
    fn a_stack_opens_and_expires_as_one_and_jobs_stay_apart() {
        let (mut model, t) = (Model::default(), Instant::now());
        let job = |id| with(notice(id, "a"), |n| n.progress = Some(crate::notify::notices::Progress { percent: None, paused: false, can_pause: false, can_cancel: false }));
        let mut all = vec![notice(1, "a"), notice(2, "a"), job(3), notice(4, "a")];
        model.sync(&board_of(&all), false, None, t);
        assert_eq!(ids(&model), [4, 3]);
        let stack = model.visible()[0].key;
        assert_eq!(model.card(stack).map(|c| c.members.len()), Some(3));
        appear_all(&mut model);
        model.run(t, false);
        assert_eq!(model.run(t + DEFAULT, false), [1, 2, 4, 3]);

        let mut model = Model::default();
        all = (1..=5).map(|i| notice(i, "a")).collect();
        model.sync(&board_of(&all), false, None, t);
        model.open(model.visible()[0].key);
        assert_eq!(ids(&model), [5, 4, 3]);
        all.push(notice(6, "a"));
        model.sync(&board_of(&all), false, None, t);
        assert_eq!(ids(&model), [5, 4, 3], "no longer stacked");
        assert!(model.cards.iter().all(|c| c.members.len() == 1));
    }

    #[test]
    fn the_pointer_stops_every_time_and_leaves_a_second_at_least() {
        let (mut model, t) = (Model::default(), Instant::now());
        let at = |ms| t + Duration::from_millis(ms);
        model.sync(&board_of(&apart(1..=1)), false, None, t);
        assert_eq!((model.run(t, false), model.deadline()), (vec![], None), "not before it has appeared");
        appear_all(&mut model);
        model.run(t, false);
        model.run(at(4500), true);
        assert_eq!((model.run(at(60_000), true), model.deadline()), (vec![], None));
        model.run(at(60_000), false);
        assert_eq!(model.deadline(), Some(at(61_000)));
        assert_eq!(model.run(at(61_000), false), [1]);
    }

    #[test]
    fn another_serial_starts_the_time_again_and_a_gone_one_leaves() {
        let (mut model, t) = (Model::default(), Instant::now());
        let at = |s| t + Duration::from_secs(s);
        let first = with(notice(1, "a"), |n| n.leave = Leave::After(Duration::from_secs(10)));
        model.sync(std::slice::from_ref(&first), false, None, t);
        appear_all(&mut model);
        model.run(t, false);
        let key = model.visible()[0].key;
        model.sync(std::slice::from_ref(&first), false, None, at(8));
        assert_eq!(model.deadline(), Some(at(10)), "the same serial only repaints");
        model.sync(&[with(first.clone(), |n| n.serial = 2)], false, None, at(8));
        model.run(at(8), false);
        assert_eq!((model.visible()[0].key, model.deadline()), (key, Some(at(18))));
        model.sync(&[with(first, |n| n.popup = false)], false, None, at(9));
        assert_eq!(ids(&model), []);
    }

    #[test]
    fn what_the_list_shows_is_dropped_without_a_word() {
        let (mut model, t) = (Model::default(), Instant::now());
        let all = vec![notice(1, "a"), with(notice(2, "b"), |n| n.urgent = true)];
        model.sync(&board_of(&all), true, None, t);
        assert_eq!(ids(&model), []);
        model.sync(&board_of(&all), false, None, t);
        assert_eq!((ids(&model), model.run(t + DEFAULT, false)), (vec![], vec![]));
    }

    #[test]
    fn the_stack_hangs_from_the_pill_on_either_edge() {
        let spot = |pill, top| Spot { pill, top, screen: (1600, 1000), zoom: 1.0, gap: 8, listing: false };
        assert_eq!(column(Some(&spot([700, 10, 200, 40], true)), (1600, 1000), 400, 8), (600, true, 58));
        assert_eq!(column(Some(&spot([1500, 950, 90, 40], false)), (1600, 1000), 400, 8), (1192, false, 58));
        assert_eq!(column(Some(&spot([0, 10, 90, 40], true)), (1600, 1000), 400, 8).0, 8);
        assert_eq!(column(None, (1600, 1000), 400, 8), (600, true, 8));
        assert_eq!(tops(&[100.0, 50.0], true, 58.0, 900.0, 13.0), [58.0, 171.0]);
        assert_eq!(tops(&[100.0, 50.0], false, 58.0, 900.0, 13.0), [679.0, 792.0], "the newest on top here too");
        assert_eq!(tops(&[1000.0], false, 58.0, 900.0, 13.0), [0.0]);
    }
}

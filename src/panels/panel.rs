//! The panels: one of each kind at most, each a glass shape on a surface of its own. It springs
//! out of a pill, which it starts as pixel for pixel, or out of a button, into the panel and back.
//! The spring is ported from Smooth (crates/motion/src/lib.rs, by fursonek, GPL-3.0).
use crate::pills::clock;
use crate::paint::draw::{self, Panel as Glass};
use crate::panels::finder;
use crate::pills::place::{self, Place};
use crate::screens;
use crate::panels::home::{self, Effect, Guard, Home, Key, World};
use crate::pills::island;
use crate::services::media::{self, Command as MediaCommand, Media};
use crate::notify::noticelist;
use crate::notify::notices;
use crate::store::{self, Store};
use crate::paint::text::Font;
use crate::panels::start::{self, StartPanel};
use crate::services::system;
use crate::pills::timer::Timer;
use crate::{Pill, panels::flyout, panels::quick, swap_red_blue};
use resvg::tiny_skia::{Pixmap, PixmapMut};
use rustix::time::{ClockId, Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, Timespec, clock_gettime, timerfd_create, timerfd_settime};
use smithay_client_toolkit::{
    activation::RequestData,
    compositor::{FrameCallbackData, Region},
    data_device_manager::{
        DataDeviceManagerState, WritePipe,
        data_device::{DataDevice, DataDeviceHandler},
        data_offer::{DataOfferHandler, DragOffer, receive_to_fd},
        data_source::{CopyPasteSource, DataSourceHandler},
    },
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers, RepeatInfo},
        pointer::{BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, CursorIcon, PointerEvent, PointerEventKind},
    },
    shell::{
        WaylandSurface,
        wlr_layer::{KeyboardInteractivity, Layer, LayerSurface},
    },
    shm::slot::{Buffer, SlotPool},
};
use std::cell::RefCell;
use std::io::{Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::process::Command;
use std::rc::Rc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use wayland_client::{
    Connection, QueueHandle,
    protocol::{wl_data_device, wl_data_device_manager::DndAction, wl_data_source, wl_keyboard, wl_shm, wl_surface},
};
use wayland_protocols::ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1;

/// The zoom of Start, the quick settings, the tray flyout and the notification cards for each
/// unit of the pill's.
pub(crate) const MENU_ZOOM: f32 = 0.72;
/// The time panel's zoom beside the pill's.
pub(crate) const HOME_ZOOM: f32 = 0.85;

const TEXT: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];

/// Size, rect, radius, opacity and blur of a panel's glass.
type GlassKey = ((i32, i32), [u32; 5], draw::Look);

/// A mass-1 spring: natural frequency in rad/s and damping ratio. Smooth's panel and retreat.
const OPEN: (f32, f32) = (15.0, 0.78);
const CLOSE: (f32, f32) = (19.0, 1.0);

/// Position and velocity `t` seconds after starting at `x0` with velocity `v0`.
pub(crate) fn sample((w, z): (f32, f32), x0: f32, v0: f32, target: f32, t: f32) -> (f32, f32) {
    let d = x0 - target;
    if (z - 1.0).abs() < 1e-3 {
        let c = v0 + w * d;
        let e = (-w * t).exp();
        return (target + (d + c * t) * e, (c - w * (d + c * t)) * e);
    }
    let wd = w * (1.0 - z * z).sqrt();
    let e = (-z * w * t).exp();
    let b = (v0 + z * w * d) / wd;
    let (s, c) = (wd * t).sin_cos();
    let x = e * (d * c + b * s);
    (target + x, -z * w * x + e * wd * (b * c - d * s))
}

/// How open the panel is, 0 to 1, with a little overshoot on the way up.
#[derive(Clone, Copy)]
struct Morph {
    from: f32,
    velocity: f32,
    target: f32,
    start: Instant,
    instant: bool,
}

impl Morph {
    fn at(&self, now: Instant) -> (f32, f32) {
        let t = now.saturating_duration_since(self.start).as_secs_f32();
        let spring = if self.target > 0.0 { OPEN } else { CLOSE };
        let decay = spring.0 * spring.1;
        if self.instant || t * decay > 7.5 {
            return (self.target, 0.0);
        }
        sample(spring, self.from, self.velocity, self.target, t)
    }

    fn settled(&self, now: Instant) -> bool {
        self.at(now) == (self.target, 0.0)
    }

    /// Head the other way, from where it is and at the speed it has.
    fn go(&mut self, now: Instant, target: f32, animate: bool) {
        let (from, velocity) = self.at(now);
        *self = Morph { from, velocity, target, start: now, instant: !animate };
    }
}

pub(crate) fn milliseconds() -> u64 {
    let t = clock_gettime(ClockId::Boottime);
    t.tv_sec as u64 * 1000 + t.tv_nsec as u64 / 1_000_000
}

/// The size of the open panel, on its way to what its content asks for.
#[derive(Clone, Copy)]
struct Size {
    from: [f32; 2],
    to: [f32; 2],
    /// None once it is there at once.
    start: Option<Instant>,
}

impl Size {
    fn at(&self, now: Instant) -> [f32; 2] {
        let Some(start) = self.start else { return self.to };
        let t = now.saturating_duration_since(start).as_secs_f32();
        if t * CLOSE.0 > 7.5 {
            return self.to;
        }
        // The closing spring, which never goes past: the surface is only as large as the largest.
        let (k, _) = sample(CLOSE, 0.0, 0.0, 1.0, t);
        std::array::from_fn(|i| self.from[i] + (self.to[i] - self.from[i]) * k)
    }

    fn settled(&self, now: Instant) -> bool {
        self.at(now) == self.to
    }

    /// Head for another size from the one it has.
    fn aim(&mut self, now: Instant, to: [f32; 2], animate: bool) {
        if to != self.to {
            *self = Size { from: self.at(now), to, start: animate.then_some(now) };
        }
    }
}

/// Which panel.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Clock,
    Start,
    System,
    Tray,
    /// The notifications, beside the time panel; it opens and closes with it.
    Notices,
}

pub(crate) const KINDS: [Kind; 5] = [Kind::Clock, Kind::Start, Kind::System, Kind::Tray, Kind::Notices];

impl Kind {
    /// The time panel and its list, which are one as far as "one panel at a time" goes.
    fn paired(self) -> bool {
        matches!(self, Kind::Clock | Kind::Notices)
    }

    fn keyboard(self) -> KeyboardInteractivity {
        match self {
            Kind::Clock | Kind::Start | Kind::System | Kind::Tray | Kind::Notices => KeyboardInteractivity::OnDemand,
        }
    }
}

/// Where a panel grows from. Rectangles are `[x, y, w, h]` on the screen, as `place::layout` gives.
pub enum From {
    /// The pill itself becomes the panel. `face` is what the closed pill shows over its glass, in
    /// RGBA at the surface's scale; without it, the time and date, if the content has a clock.
    Lift { pill: [i32; 4], face: Option<Pixmap> },
    /// The panel springs out of `button` and rests a gap beyond the pill. It lines up with
    /// `beside` across the screen as a lifted panel does with its pill, and `beside` has the pill's
    /// top and height.
    Rise { button: [i32; 4], beside: [i32; 4] },
    /// The panel grows out of `bud`, beside the pill, to where a lifted one would be, at the
    /// left that `panel_show_at` is given.
    Aside { bud: [i32; 4], pill: [i32; 4] },
}

/// What the content of a panel is built and painted with.
pub struct Env<'a> {
    pub fonts: &'a (Font, Font),
    pub accent: [f32; 3],
    pub scale: u32,
    /// The time as the pill shows it.
    pub time: &'a str,
    pub timer: Option<Timer>,
}

/// What the pointer did, on the content.
#[derive(Clone, Copy, PartialEq)]
pub enum Pointer {
    /// Also while the button is held, inside the panel or not.
    Move,
    /// `blocked` when something just moved under a still pointer.
    Press { blocked: bool },
    Release,
    /// The right or middle button came up.
    Button(u32),
    Leave,
}

/// What the content makes of the pointer.
pub struct Reply {
    /// Something was clicked, with what that asks for.
    pub(crate) click: Option<Option<Effect>>,
    /// It looks different now.
    pub(crate) dirty: bool,
    pub(crate) cursor: CursorIcon,
}

/// The control under a point, to notice that the layout moved it.
#[derive(Clone, Copy, PartialEq)]
pub enum Under {
    Home(home::Id),
    Quick(quick::Id),
    Tray(flyout::Id),
    Start(start::Id),
    Notices(noticelist::Id),
}

/// The time panel's content and what it keeps between events.
pub struct HomePanel {
    home: Home,
    media: Option<Media>,
    art_url: String,
    zoom: f32,
    pressed: Option<home::Id>,
    /// What was built last, to notice the time passing.
    stamp: (u32, String, i64),
}

/// What a panel holds. Its ids, hover and pressed state stay inside it.
#[allow(clippy::large_enum_variant)] // One lives in each panel, which is boxed.
pub enum Content {
    Home(HomePanel),
    Quick(Box<quick::Panel>),
    Tray(Box<flyout::Flyout>),
    Start(StartPanel),
    Notices(Box<noticelist::List>),
}

impl Content {
    /// Its zoom, which rounds the panel's corners.
    fn zoom(&self) -> f32 {
        match self {
            Content::Home(c) => c.zoom,
            Content::Quick(c) => c.zoom(),
            Content::Tray(c) => c.zoom(),
            Content::Start(c) => c.start.zoom(),
            Content::Notices(c) => c.zoom(),
        }
    }

    /// The radius of the panel's corners at zoom 1: a tray menu is a dropdown.
    fn corner(&self) -> f32 {
        match self {
            Content::Tray(c) if c.menu_up() => flyout::CORNER,
            _ => 22.0,
        }
    }

    fn width(&self) -> f32 {
        match self {
            Content::Home(c) => c.home.width(),
            Content::Quick(c) => c.width(),
            Content::Tray(c) => c.width(),
            Content::Start(c) => c.start.width(),
            Content::Notices(c) => c.width(),
        }
    }

    /// The widest it gets while open; the surface is made for it.
    fn max_width(&self) -> f32 {
        match self {
            Content::Home(c) => c.home.width(),
            Content::Quick(c) => c.width(),
            Content::Tray(c) => flyout::WIDEST * c.zoom(),
            Content::Start(c) => c.start.max_width(),
            Content::Notices(c) => c.width(),
        }
    }

    /// Its whole height; what does not fit on the screen scrolls.
    fn height(&self) -> f32 {
        match self {
            Content::Home(c) => c.home.height,
            Content::Quick(c) => c.height(),
            Content::Tray(c) => c.height(),
            Content::Start(c) => c.start.height(),
            Content::Notices(c) => c.height,
        }
    }

    /// Whether the panel moves to a new size, or takes it at once.
    fn eases(&self) -> bool {
        match self {
            // The list is as tall as the time panel at once, as that one is.
            Content::Home(_) | Content::Notices(_) => false,
            Content::Quick(_) | Content::Tray(_) => true,
            Content::Start(_) => true,
        }
    }

    /// Lay it out for the state as it is.
    fn build(&mut self, env: &Env) {
        match self {
            Content::Home(c) => {
                let url = c.media.as_ref().and_then(|m| m.player.as_ref()).map_or("", |p| &p.art_url);
                if url != c.art_url {
                    c.art_url = url.to_string();
                    c.home.art = media::art(url, (84.0 * c.zoom * env.scale as f32).round() as u32).map(std::sync::Arc::new);
                }
                let clock_width = env.fonts.1.width(env.time, c.home.clock_spot().2);
                let player = c.media.as_ref().and_then(|m| m.player.as_ref());
                c.home.build(&World { now: clock::local(clock::unix()), player, timer: env.timer.as_ref(), ticks: milliseconds(), accent: env.accent, clock_width });
            }
            Content::Quick(c) => c.build(env),
            Content::Tray(c) => c.build(env.accent),
            Content::Start(c) => c.build(),
            Content::Notices(c) => c.build(env.fonts, env.accent, clock::unix()),
        }
    }

    /// Paint what was built last, in RGBA, as wide and tall as it says.
    fn paint(&mut self, env: &Env) -> Option<Pixmap> {
        match self {
            Content::Home(c) => c.home.paint(&env.fonts.0, &env.fonts.1, env.accent, env.scale),
            Content::Quick(c) => c.paint(env),
            Content::Tray(c) => c.paint(env),
            Content::Start(c) => c.start.paint(&env.fonts.0, &env.fonts.1, env.accent, env.scale),
            Content::Notices(c) => c.paint(env),
        }
    }

    /// Tell what eases in it the time, and whether to move at all.
    fn clock(&mut self, now: Instant, animate: bool) {
        match self {
            Content::Home(_) => {}
            Content::Quick(c) => (c.quick.stage.eases.animate = animate, c.quick.stage.eases.tick(now)).1,
            Content::Tray(c) => (c.stage.eases.animate = animate, c.stage.eases.tick(now)).1,
            Content::Start(c) => (c.start.stage.eases.animate = animate, c.start.stage.eases.tick(now)).1,
            Content::Notices(c) => (c.stage.eases.animate = animate, c.stage.eases.tick(now)).1,
        }
    }

    /// Whether the next frame looks different by itself.
    fn moving(&self) -> bool {
        match self {
            Content::Home(_) => false,
            Content::Quick(c) => c.quick.stage.moving(),
            Content::Tray(c) => c.stage.moving(),
            Content::Start(c) => c.start.stage.moving(),
            Content::Notices(c) => c.stage.moving(),
        }
    }

    fn under(&self, x: f32, y: f32) -> Option<(Under, [f32; 4])> {
        match self {
            Content::Home(c) => c.home.hit(x, y).map(|(id, rect)| (Under::Home(id), rect)),
            Content::Quick(c) => c.quick.layout.hit(x, y).map(|(id, rect)| (Under::Quick(id), rect)),
            Content::Tray(c) => c.layout.hit(x, y).map(|(id, rect)| (Under::Tray(id), rect)),
            // Only results and late files move under the pointer by themselves; a click after
            // scrolling counts.
            Content::Start(c) => c.start.hit(x, y).filter(|_| c.start.searching() || c.arrived).map(|(id, rect)| (Under::Start(id), rect)),
            Content::Notices(c) => c.layout.hit(x, y).map(|(id, rect)| (Under::Notices(id), rect)),
        }
    }

    /// The pointer at a point of the content; `inside` while that is on the open panel.
    fn pointer(&mut self, event: Pointer, (x, y): (f32, f32), inside: bool, env: &Env) -> Reply {
        match self {
            Content::Home(c) => {
                let hit = c.home.hit(x, y).filter(|_| inside && event != Pointer::Leave);
                let mut click = None;
                match event {
                    Pointer::Press { blocked } => c.pressed = hit.map(|h| h.0).filter(|_| !blocked),
                    Pointer::Release => {
                        if let Some((id, rect)) = hit.filter(|h| c.pressed == Some(h.0)) {
                            click = Some(c.home.click(id, x, rect, Some(&env.fonts.0)));
                        }
                        c.pressed = None;
                    }
                    _ => {}
                }
                let hover = hit.map(|h| h.0);
                let dirty = c.home.hover != hover;
                c.home.hover = hover;
                let cursor = match hover {
                    Some(home::Id::Duration | home::Id::TodoField | home::Id::EventField) => CursorIcon::Text,
                    Some(_) => CursorIcon::Pointer,
                    None => CursorIcon::Default,
                };
                Reply { click, dirty, cursor }
            }
            Content::Quick(c) => c.quick.pointer(event, (x, y), inside, Some(&env.fonts.0)),
            Content::Tray(c) => c.pointer(event, (x, y), inside),
            Content::Notices(c) => c.pointer(event, (x, y), inside, &env.fonts.0),
            Content::Start(c) => {
                c.arrived = false;
                let hit = c.start.hit(x, y).filter(|_| inside && event != Pointer::Leave);
                let mut click = None;
                let mut dirty = false;
                match event {
                    Pointer::Press { blocked } => {
                        c.start.pressed = hit.map(|h| h.0).filter(|_| !blocked);
                        dirty = c.start.pressed.is_some();
                        if inside && c.start.dismiss(c.start.pressed) {
                            (c.start.pressed, dirty) = (None, true);
                        } else if let Some((start::Id::Field, rect)) = hit {
                            c.start.place_caret(x, rect, &env.fonts.0);
                            dirty = true;
                        }
                    }
                    Pointer::Release => {
                        if let Some((id, _)) = hit.filter(|h| c.start.pressed == Some(h.0)) {
                            click = Some(c.start.click(id));
                        }
                        dirty = c.start.pressed.take().is_some();
                    }
                    Pointer::Button(BTN_RIGHT) if inside => {
                        c.start.menu_at(hit.map(|h| h.0), (x, y));
                        dirty = true;
                    }
                    _ => {}
                }
                let hover = hit.map(|h| h.0);
                dirty |= c.start.hover != hover;
                c.start.hover = hover;
                let cursor = match hover {
                    Some(start::Id::Field) => CursorIcon::Text,
                    Some(_) => CursorIcon::Pointer,
                    None => CursorIcon::Default,
                };
                Reply { click, dirty, cursor }
            }
        }
    }

    /// Wheel travel over a part that scrolls by itself: whether it moved, or `None` elsewhere.
    fn wheel(&mut self, x: f32, y: f32, travel: f32) -> Option<bool> {
        match self {
            Content::Home(c) => c.home.wheel(x, y, travel),
            Content::Quick(c) => c.quick.wheel(x, y, travel),
            Content::Tray(c) => c.wheel(x, y, travel),
            Content::Start(c) => {
                c.arrived = false;
                Some(c.start.wheel(travel))
            }
            Content::Notices(c) => Some(c.wheel(travel)),
        }
    }

    fn key(&mut self, key: Key, shift: bool) -> Option<Effect> {
        match self {
            Content::Home(c) => c.home.key(key, shift),
            Content::Quick(c) => c.quick.key(key, shift),
            Content::Tray(c) => c.key(key, shift),
            Content::Start(c) => c.start.key(key, shift),
            Content::Notices(c) => c.key(key, shift),
        }
    }

    fn paste(&mut self, text: &str) {
        match self {
            Content::Home(c) => c.home.paste(text),
            Content::Quick(c) => c.quick.paste(text),
            Content::Tray(_) => {}
            Content::Start(c) => c.start.paste(text),
            Content::Notices(c) => c.paste(text),
        }
    }

    /// Where the focused element is, to scroll it into view.
    fn focused(&self) -> Option<[f32; 4]> {
        match self {
            Content::Home(c) => c.home.focused(),
            // Their lists scroll themselves.
            Content::Quick(_) | Content::Tray(_) | Content::Start(_) | Content::Notices(_) => None,
        }
    }

    /// The panel turned round, to open or to close.
    fn turned(&mut self, open: bool) {
        match self {
            Content::Home(_) | Content::Start(_) => {}
            Content::Quick(c) => c.turned(open),
            Content::Tray(c) => c.turned(open),
            Content::Notices(c) => c.turned(open),
        }
    }

    /// Where the pill's time slides to: its right edge, its middle and its size.
    fn clock_spot(&self) -> Option<(f32, f32, f32)> {
        match self {
            Content::Home(c) => Some(c.home.clock_spot()),
            Content::Quick(_) | Content::Tray(_) => None,
            Content::Start(_) | Content::Notices(_) => None,
        }
    }

    /// When it changes by itself.
    fn deadline(&self) -> Option<Instant> {
        match self {
            Content::Home(c) => {
                let playing = c.media.as_ref().and_then(|m| m.player.as_ref()).filter(|p| p.playing && p.length > 0);
                let progress = playing.map(|p| Instant::now() + Duration::from_micros(1_000_000 - (p.position() % 1_000_000) as u64));
                [progress, c.home.expiry()].into_iter().flatten().min()
            }
            Content::Quick(_) => None,
            Content::Tray(c) => c.deadline(),
            Content::Start(_) => None,
            Content::Notices(c) => c.next,
        }
    }

    /// Whether something ran out.
    fn expire(&mut self, now: Instant) -> bool {
        match self {
            Content::Home(c) => c.home.expire(now),
            Content::Quick(_) => false,
            Content::Tray(c) => c.expire(now),
            Content::Start(_) => false,
            Content::Notices(c) => c.next.take_if(|at| *at <= now).is_some(),
        }
    }

    /// Whether what it shows of the time has changed since it was last asked.
    fn tick(&mut self, timer: Option<Timer>) -> bool {
        match self {
            Content::Home(c) => {
                let player = c.media.as_ref().and_then(|m| m.player.as_ref());
                let stamp = (clock::local(clock::unix()).minutes, timer.map_or(String::new(), |t| t.shown(milliseconds())), player.map_or(0, |p| p.position() / 1_000_000));
                let changed = stamp != c.stamp;
                c.stamp = stamp;
                changed
            }
            Content::Quick(_) | Content::Tray(_) => false,
            Content::Start(_) => false,
            Content::Notices(c) => c.tick(),
        }
    }

    /// The descriptors it wants watched.
    fn fds(&self) -> [Option<BorrowedFd<'_>>; 2] {
        match self {
            Content::Home(c) => [c.media.as_ref().map(Media::fd), None],
            Content::Quick(_) | Content::Tray(_) | Content::Notices(_) => [None, None],
            Content::Start(c) => c.fds(),
        }
    }

    /// Read what arrived on it; whether anything changed.
    fn dispatch(&mut self) -> bool {
        match self {
            Content::Home(c) => {
                let changed = c.media.as_mut().is_some_and(Media::dispatch);
                c.media.take_if(|m| !m.connected());
                changed
            }
            Content::Quick(_) | Content::Tray(_) | Content::Notices(_) => false,
            Content::Start(c) => c.dispatch(),
        }
    }

    fn send(&mut self, command: MediaCommand) {
        match self {
            Content::Home(c) => {
                if let Some(media) = &mut c.media {
                    media.send(command);
                }
            }
            Content::Quick(_) | Content::Tray(_) => {}
            Content::Start(_) | Content::Notices(_) => {}
        }
    }
}

/// The tallest a panel may be: most of the screen, and for a risen one what is left beyond its pill.
pub(crate) fn max_height(screen: i32, rise: bool, pill: i32, gap: i32) -> i32 {
    let most = (screen as f32 * 0.8).floor() as i32;
    if rise { most.min(screen - pill - gap * 3) } else { most }
}

/// What the list grows from: a dot beside the pill on the side the list goes, so that it never
/// lies over the time panel coming out of the pill.
fn bud(align: place::Align, [x, y, width, height]: [i32; 4]) -> [i32; 4] {
    let x = if align == place::Align::Left { x + width } else { x - height };
    [x, y, height, height]
}

/// The surface down the screen: its height, the closed pill's top in it, and the panel's edge
/// nearest the pill. `above` and `below` are the room for the shadow around the pill.
fn column(top: bool, rise: bool, (above, below, gap): (i32, i32, i32), pill: i32, max: i32) -> (i32, i32, i32) {
    // A risen panel rests beyond the pill; a lifted one takes its place.
    let beyond = if rise { pill + gap } else { 0 };
    let height = above + beyond + max + below;
    let y = if top { above } else { height - below - pill };
    let edge = match (top, rise) {
        (true, false) => y,
        (true, true) => y + pill + gap,
        (false, false) => y + pill,
        (false, true) => y - gap,
    };
    (height, y, edge)
}

/// The corner radius of the shape at `rect`. A pill is wider than it is tall, but a button may be
/// narrower than the pill's rounding, and the glass cannot be painted with more than half a side.
fn corner(radius: f32, [_, _, width, height]: [f32; 4], rise: bool) -> f32 {
    // A hair under half, so rounding cannot push it over.
    if rise { radius.min(width.min(height) / 2.0 - 0.01) } else { radius.min(height / 2.0) }
}

/// Where the open panel goes in its surface, whatever its size.
#[derive(Clone, Copy)]
struct Hang {
    align: place::Align,
    joined: bool,
    screen: i32,
    gap: i32,
    reach: i32,
    /// Left and width, on the screen, of what it lines up with.
    pill: (i32, i32),
    /// The panel's left, when it does not go by the pill.
    left: Option<i32>,
    /// The surface's left on the screen.
    at: i32,
    /// The panel's edge nearest the pill, which stays where it is.
    edge: f32,
    top: bool,
}

impl Hang {
    fn span(&self, width: f32) -> (i32, i32, i32) {
        let width = width.round() as i32;
        let Some(left) = self.left else { return place::span(self.align, self.joined, self.screen, self.gap, self.reach, self.pill, width) };
        let (x, w) = place::around(self.align, self.screen, self.gap, self.reach, self.pill, left, width);
        (x, w, left)
    }

    fn rect(&self, [width, height]: [f32; 2]) -> [f32; 4] {
        let left = self.span(width).2 - self.at;
        [left as f32, if self.top { self.edge } else { self.edge - height }, width, height]
    }
}

struct Open {
    layer: LayerSurface,
    effect: Option<ExtBackgroundEffectSurfaceV1>,
    pool: SlotPool,
    /// Size of the surface.
    size: (i32, i32),
    /// The closed pill (or the button) and the panel, inside the surface.
    closed: [f32; 4],
    open: [f32; 4],
    hang: Hang,
    /// The surface's top on the screen.
    surface_top: i32,
    resize: Size,
    max_height: f32,
    /// Risen from a button rather than lifted from a pill.
    rise: bool,
    /// The closed pill's face, its red and blue as `wl_shm` wants them.
    face: Option<Pixmap>,
    scale: u32,
    morph: Morph,
    content: Content,
    fonts: (Font, Font),
    /// Buffers to draw in again, each with the part it has something in.
    buffers: Vec<(Buffer, [i32; 4])>,
    /// The part of the surface with something on it, in pixels.
    drawn: [i32; 4],
    /// The shape the input and blur regions were last made for.
    region: Option<([i32; 4], i32, bool, bool)>,
    /// The content as painted, its red and blue as `wl_shm` wants them.
    pixels: Option<Pixmap>,
    /// The content's next frame is different by itself.
    animating: bool,
    /// The glass of the panel at rest, and what it was painted for.
    glass: Option<(GlassKey, Vec<u8>)>,
    /// What the last frame's glass was, when it was at rest.
    rested: Option<GlassKey>,
    /// The content was built again since it was painted.
    stale: bool,
    /// A draw was asked for while a frame was pending.
    dirty: bool,
    /// The last frame drawn was on the way somewhere.
    moving: bool,
    /// It has begun to grow; from then on every draw waits for its frame.
    started: bool,
    scroll: f32,
    /// The pointer on the surface, and the guard for what moves under it.
    pointer: Option<(f32, f32)>,
    guard: Guard,
    configured: bool,
    frame_pending: bool,
    /// The bar has given its pill to this surface.
    lifted: bool,
}

impl Drop for Open {
    fn drop(&mut self) {
        // Before the layer surface takes its surface with it.
        if let Some(effect) = self.effect.take() {
            effect.destroy();
        }
    }
}

pub struct State {
    pub timer: Option<Timer>,
    /// Goes off when the shown seconds change or the timer ends.
    alarm: OwnedFd,
    alarm_at: Option<u64>,
    /// By `Kind`.
    open: [Option<Box<Open>>; 5],
    /// The panel with the keyboard.
    focus: Option<Kind>,
    /// The time panel or its list lost the keyboard; unless the other has it by the end of this
    /// round, both close.
    unfocused: bool,
    /// Start's icons, kept for its next opening.
    pub(crate) icons: Rc<RefCell<start::Icons>>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    manager: Option<DataDeviceManagerState>,
    device: Option<DataDevice>,
    /// What we offer on the clipboard.
    copied: Option<(CopyPasteSource, String)>,
    pub(crate) modifiers: Modifiers,
    /// Delay and interval of key repeat; none while the compositor repeats by itself.
    repeat: Option<(Duration, Duration)>,
    /// The key being held and when it types again.
    held: Option<(KeyEvent, Instant)>,
    serial: u32,
}

impl State {
    pub fn new(manager: Option<DataDeviceManagerState>) -> std::io::Result<State> {
        let alarm = timerfd_create(TimerfdClockId::Boottime, TimerfdFlags::NONBLOCK | TimerfdFlags::CLOEXEC)?;
        Ok(State {
            timer: None,
            alarm,
            alarm_at: None,
            open: Default::default(),
            focus: None,
            unfocused: false,
            icons: Default::default(),
            keyboard: None,
            manager,
            device: None,
            copied: None,
            modifiers: Modifiers::default(),
            repeat: Some((Duration::from_millis(600), Duration::from_millis(40))),
            held: None,
            serial: 0,
        })
    }

    /// Whether this panel is on screen, on its way out included.
    pub fn open(&self, kind: Kind) -> bool {
        self.open[kind as usize].is_some()
    }

    pub fn content(&mut self, kind: Kind) -> Option<&mut Content> {
        self.open[kind as usize].as_mut().map(|o| &mut o.content)
    }

    /// Whether it is open or opening.
    pub fn showing(&self, kind: Kind) -> bool {
        self.open[kind as usize].as_ref().is_some_and(|o| o.morph.target > 0.0)
    }

    /// Where the content's top left is on the screen.
    pub fn origin(&self, kind: Kind) -> Option<(f32, f32)> {
        let open = self.open[kind as usize].as_ref()?;
        Some((open.hang.at as f32 + open.open[0], open.surface_top as f32 + open.open[1] - open.scroll))
    }

    /// Of the last press or key, for what needs one.
    pub fn serial(&self) -> u32 {
        self.serial
    }

    /// The bar leaves out the pill this panel was lifted from while its surface shows it.
    pub fn lifted(&self, kind: Kind) -> bool {
        self.open[kind as usize].as_ref().is_some_and(|o| o.lifted)
    }

    pub fn owns(&self, surface: &wl_surface::WlSurface) -> bool {
        self.kind_of(surface).is_some()
    }

    fn kind_of(&self, surface: &wl_surface::WlSurface) -> Option<Kind> {
        KINDS.into_iter().find(|&k| self.open[k as usize].as_ref().is_some_and(|o| o.layer.wl_surface() == surface))
    }

    /// The panel that is open or opening, which the keyboard types into.
    fn active(&self) -> Option<Kind> {
        self.focus.into_iter().chain(KINDS).find(|&k| self.showing(k))
    }

    /// Take the panels away at once, with no animation; false when there was none.
    pub fn drop_open(&mut self) -> bool {
        self.held = None;
        let mut any = false;
        for open in &mut self.open {
            any |= open.take().is_some();
        }
        any
    }

    /// Descriptors the loop has to watch.
    pub fn fds(&self) -> impl Iterator<Item = BorrowedFd<'_>> {
        std::iter::once(self.alarm.as_fd()).chain(self.open.iter().flatten().flat_map(|o| o.content.fds()).flatten())
    }

    pub fn deadline(&self) -> Option<Instant> {
        let content = self.open.iter().flatten().filter_map(|o| o.content.deadline()).min();
        let held = self.held.as_ref().filter(|_| self.open.iter().any(Option::is_some)).map(|h| h.1);
        [content, held].into_iter().flatten().min()
    }

    /// Wake at `at` milliseconds since boot, or not at all.
    fn set_alarm(&mut self, at: Option<u64>) {
        if at == self.alarm_at {
            return;
        }
        self.alarm_at = at;
        let zero = Timespec { tv_sec: 0, tv_nsec: 0 };
        // A time of zero would disarm it.
        let at = at.map_or(zero, |ms| Timespec { tv_sec: (ms / 1000) as i64, tv_nsec: ((ms % 1000) * 1_000_000).max(1) as i64 });
        if let Err(e) = timerfd_settime(&self.alarm, TimerfdTimerFlags::ABSTIME, &Itimerspec { it_interval: zero, it_value: at }) {
            eprintln!("smooth-linux: the timer will not wake: {e}");
        }
    }
}

/// The full name from the password file, or the login.
pub(crate) fn user_name() -> String {
    // Once for all screens: `getpwuid` shares its storage between threads.
    static NAME: OnceLock<String> = OnceLock::new();
    NAME.get_or_init(read_user_name).clone()
}

fn read_user_name() -> String {
    // SAFETY: the entry is read right away, and only `user_name` asks, one thread at a time.
    unsafe {
        let entry = libc::getpwuid(libc::getuid());
        let Some(entry) = entry.as_ref() else { return std::env::var("USER").unwrap_or_default() };
        let text = |p: *const libc::c_char| if p.is_null() { String::new() } else { std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned() };
        let full = text(entry.pw_gecos).split(',').next().unwrap_or_default().trim().to_string();
        if full.is_empty() { text(entry.pw_name) } else { full }
    }
}

/// The weekday weeks start on in the user's locale, 0 is Monday.
fn first_weekday() -> usize {
    let out = Command::new("locale").args(["first_weekday", "week-1stday"]).output().ok();
    let text = out.and_then(|o| String::from_utf8(o.stdout).ok()).unwrap_or_default();
    let mut lines = text.lines().map(|l| l.trim().parse::<u32>().unwrap_or(0));
    let (first, reference) = (lines.next().unwrap_or(0), lines.next().unwrap_or(0));
    if !(1..=7).contains(&first) {
        return 0;
    }
    let date = crate::date::Date::new((reference / 10_000) as i32, (reference / 100 % 100).clamp(1, 12) as u8, (reference % 100).max(1) as u8);
    (date.weekday() + first as usize - 1) % 7
}

/// The part of a rectangle `[x, y, w, h]` inside a buffer.
fn clip_to([x, y, w, h]: [i32; 4], (width, height): (i32, i32)) -> [i32; 4] {
    let (left, top) = (x.clamp(0, width), y.clamp(0, height));
    [left, top, (x + w).clamp(left, width) - left, (y + h).clamp(top, height) - top]
}

/// The smallest rectangle outside which two pictures are alike; `None` when their sizes differ.
fn difference(a: &Pixmap, b: &Pixmap) -> Option<[i32; 4]> {
    if (a.width(), a.height()) != (b.width(), b.height()) {
        return None;
    }
    let wide = a.width() as usize * 4;
    let [mut left, mut top, mut right, mut bottom] = [wide, a.height() as usize, 0, 0];
    for (y, (a, b)) in a.data().chunks_exact(wide).zip(b.data().chunks_exact(wide)).enumerate() {
        if a != b {
            let differs = |i: &usize| a[*i] != b[*i];
            left = left.min((0..wide).find(differs).unwrap_or(0));
            right = right.max((0..wide).rfind(differs).unwrap_or(0) + 1);
            (top, bottom) = (top.min(y), y + 1);
        }
    }
    if bottom == 0 {
        return Some([0; 4]);
    }
    let (left, right) = (left / 4, right.div_ceil(4));
    Some([left as i32, top as i32, (right - left) as i32, (bottom - top) as i32])
}

/// The smallest rectangle holding both.
fn union(a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
    if a[2] == 0 || a[3] == 0 {
        return b;
    }
    let (x, y) = (a[0].min(b[0]), a[1].min(b[1]));
    [x, y, (a[0] + a[2]).max(b[0] + b[2]) - x, (a[1] + a[3]).max(b[1] + b[3]) - y]
}

/// Empty what `old` covers and `new`, which is about to be painted over, does not.
fn clear_outside(canvas: &mut [u8], width: i32, [x, y, w, h]: [i32; 4], new: [i32; 4]) {
    for row in y..y + h {
        let covered = (new[1]..new[1] + new[3]).contains(&row);
        let (from, to) = if covered { (new[0].clamp(x, x + w), (new[0] + new[2]).clamp(x, x + w)) } else { (x + w, x + w) };
        for (a, b) in [(x, from), (to, x + w)] {
            canvas[((row * width + a) * 4) as usize..((row * width + b) * 4) as usize].fill(0);
        }
    }
}

/// Source over destination, both premultiplied, for the part of `src` inside `clip`.
fn blend(dst: &mut [u8], (width, height): (i32, i32), src: &Pixmap, (x, y): (i32, i32), [cx, cy, cw, ch]: [i32; 4], alpha: f32) {
    let alpha = (alpha.clamp(0.0, 1.0) * 256.0) as u16;
    let (sw, sh) = (src.width() as i32, src.height() as i32);
    let (left, right) = (x.max(cx).max(0), (x + sw).min(cx + cw).min(width));
    if alpha == 0 || right <= left {
        return;
    }
    let (top, bottom) = (y.max(cy).max(0), (y + sh).min(cy + ch).min(height));
    if bottom <= top {
        return;
    }
    let (stride, wide, src) = ((width * 4) as usize, ((right - left) * 4) as usize, src.data());
    // On this thread alone: starting others costs more than it saves at these sizes.
    for (row, to) in (top..).zip(dst[top as usize * stride..bottom as usize * stride].chunks_exact_mut(stride)) {
        let from = &src[(((row - y) * sw + left - x) * 4) as usize..][..wide];
        let to = &mut to[(left * 4) as usize..][..wide];
        // Most of a picture is empty: sixteen such pixels are passed over at once.
        let runs = to.chunks_mut(64).zip(from.chunks(64)).filter(|(_, from)| from != &&[0; 64][..from.len()]);
        for (to, from) in runs.flat_map(|(to, from)| to.as_chunks_mut::<4>().0.iter_mut().zip(from.as_chunks::<4>().0)) {
            // Sixteen bits and no branch or division, so that it is done many at a time.
            let keep = 255 - ((u16::from(from[3]) * alpha) >> 8);
            for (t, &f) in to.iter_mut().zip(from) {
                let under = u16::from(*t) * keep + 128;
                *t = (((u16::from(f) * alpha) >> 8) + ((under + (under >> 8)) >> 8)).min(255) as u8;
            }
        }
    }
}

/// Make a part of the canvas, premultiplied, this much as opaque.
fn fade(canvas: &mut [u8], width: i32, [x, y, w, h]: [i32; 4], alpha: f32) {
    let alpha = (alpha.clamp(0.0, 1.0) * 256.0) as u32;
    for row in y..y + h {
        for v in &mut canvas[((row * width + x) * 4) as usize..((row * width + x + w) * 4) as usize] {
            *v = ((u32::from(*v) * alpha) >> 8) as u8;
        }
    }
}

fn lerp(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

impl Pill {
    /// Open the time panel, or send it back.
    pub(crate) fn toggle_panel(&mut self) {
        if !self.panel_flip(Kind::Clock)
            && let Err(e) = self.clock_panel()
        {
            eprintln!("smooth-linux: cannot open the panel: {e}");
        }
    }

    /// Turn a panel that is on screen round; false when it is not, and has to be shown.
    pub(crate) fn panel_flip(&mut self, kind: Kind) -> bool {
        // The time panel leads; its list follows.
        let kind = if kind == Kind::Notices && self.panel.open(Kind::Clock) { Kind::Clock } else { kind };
        let animate = self.theme.animate;
        let Some(open) = &mut self.panel.open[kind as usize] else { return false };
        let target = if open.morph.target > 0.0 { 0.0 } else { 1.0 };
        // Another screen may have saved since this one, on its way out, read the file.
        let reread = match &mut open.content {
            Content::Home(c) if target > 0.0 => store::path().map(|path| c.home.refresh(Store::load(&path))).is_some(),
            _ => false,
        };
        open.morph.go(Instant::now(), target, animate);
        open.content.turned(target > 0.0);
        self.panel.held = None;
        if target > 0.0 {
            self.link.tell(screens::PANEL);
            self.panel_close_others(kind);
        } else if !open.configured {
            // Nothing of it has shown yet.
            self.panel.open[kind as usize] = None;
            if kind == Kind::Clock {
                self.list_turn(false);
            }
            return true;
        }
        if kind == Kind::Clock {
            self.list_turn(target > 0.0);
        }
        if reread {
            self.panel_refresh(kind);
        } else {
            self.quick_run(kind);
            self.panel_draw(kind);
        }
        true
    }

    /// Turn the list the way the time panel was just turned, showing it if it is not there.
    fn list_turn(&mut self, open: bool) {
        let animate = self.theme.animate;
        let Some(list) = &mut self.panel.open[Kind::Notices as usize] else {
            if open {
                self.list_reopen();
            }
            return;
        };
        list.morph.go(Instant::now(), if open { 1.0 } else { 0.0 }, animate);
        list.content.turned(open);
        if !open && !list.configured {
            self.panel.open[Kind::Notices as usize] = None;
            return;
        }
        if open {
            notices::board().send(notices::Command::Seen);
            self.panel_refresh(Kind::Notices);
        }
        self.panel_draw(Kind::Notices);
    }

    pub(crate) fn panel_close(&mut self, kind: Kind) {
        if self.panel.open[kind as usize].as_ref().is_some_and(|o| o.morph.target > 0.0) {
            self.panel_flip(kind);
        }
    }

    fn panel_close_others(&mut self, kind: Kind) {
        for other in KINDS.into_iter().filter(|&k| k != kind && !(k.paired() && kind.paired())) {
            self.panel_close(other);
        }
    }

    /// What the shells of the other screens said, and the shortcuts: one panel at a time among
    /// them all, and one countdown.
    pub(crate) fn screens_heard(&mut self) {
        let (panel, timer, keys) = self.link.heard();
        if panel {
            KINDS.into_iter().for_each(|k| self.panel_close(k));
        }
        if timer {
            self.panel.timer = self.link.timer();
            self.panel_tick();
            self.panel_refresh(Kind::Clock);
        }
        keys.into_iter().for_each(|k| self.shortcut(k));
    }

    /// The time panel, lifted from the time pill.
    fn clock_panel(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let geo = self.shown();
        let screen = self.screen().and_then(|i| i.logical_size).unwrap_or((1920, 1080));
        let zoom = (geo.zoom * HOME_ZOOM).min((screen.0 - geo.gap * 2) as f32 / crate::panels::home::WIDTH);
        let now = clock::local(clock::unix());
        let path = store::path().ok_or("HOME is not set")?;
        let home = Home::new(Store::load(&path), now.date, user_name(), first_weekday(), zoom);
        if home.store.locked {
            eprintln!("smooth-linux: cannot read {}; nothing will be saved", path.display());
        }
        let media = Media::connect().map_err(|e| eprintln!("smooth-linux: no media controls: {e}")).ok();
        let mut content = Content::Home(HomePanel { home, media, art_url: String::new(), zoom, pressed: None, stamp: (now.minutes, String::new(), 0) });

        // Where the closed pill is across the screen.
        let joined = self.has_neighbour(place::CLOCK);
        let place = self.side_place(place::CLOCK);
        let pill = self.pill_rect(place::CLOCK);
        // The list first, so it lies under and the time panel gets the keyboard; it is as tall
        // as that one, which has to be laid out to know.
        let fonts = self.clock.fonts().ok_or("no font")?;
        content.build(&Env { fonts: &fonts, accent: self.theme.accent, scale: self.scale, time: &self.clock.lines[0], timer: self.panel.timer });
        let left = self.list_show(content.width(), content.height(), zoom);
        self.panel_show_at(Kind::Clock, content, From::Lift { pill, face: None }, place, joined, left)
    }

    /// Show the list beside a time panel of this size, if it is wanted and there is room; where
    /// the time panel then goes, when that is not its own place.
    fn list_show(&mut self, width: f32, height: f32, zoom: f32) -> Option<i32> {
        if !crate::setup::keeps_notifications(&self.config) {
            return None;
        }
        let geo = self.shown();
        let screen = self.screen().and_then(|i| i.logical_size).unwrap_or((1920, 1080));
        let joined = self.has_neighbour(place::CLOCK);
        let place = self.side_place(place::CLOCK);
        let pill = self.pill_rect(place::CLOCK);
        let (ideal, least) = noticelist::widths(width);
        let sizes = (width.round() as i32, ideal.round() as i32);
        let (time_left, left, wide) = place::pair(place.align, joined, screen.0, geo.gap, (pill[0], pill[2]), sizes, least.round() as i32)?;
        let mut list = noticelist::List::new(wide as f32, zoom);
        list.height = height.min(max_height(screen.1, false, pill[3], geo.gap) as f32).floor();
        notices::board().look(|state| list.update(state));
        let from = From::Aside { bud: bud(place.align, pill), pill };
        if let Err(e) = self.panel_show_at(Kind::Notices, Content::Notices(Box::new(list)), from, place, false, Some(left)) {
            eprintln!("smooth-linux: cannot show the notifications: {e}");
            return None;
        }
        notices::board().send(notices::Command::Seen);
        Some(time_left)
    }

    /// The list again, for a time panel turned back that has lost it.
    fn list_reopen(&mut self) {
        let Some(open) = &self.panel.open[Kind::Clock as usize] else { return };
        let (width, height, zoom) = (open.content.width(), open.content.height(), open.content.zoom());
        self.list_show(width, height, zoom);
    }

    /// Take the board as it is: the count and moon of the time pill, and the open list.
    pub(crate) fn notices_changed(&mut self) {
        let on = crate::setup::keeps_notifications(&self.config);
        let (marks, missed) = notices::board().look(|s| {
            let missed = s.missed();
            (if on { clock::Marks { missed, quiet: s.quiet || s.hushed } } else { Default::default() }, missed)
        });
        if self.clock.mark(marks) {
            self.refit();
            self.clock_resized();
            self.tick();
            self.redraw();
        }
        let showing = self.panel.showing(Kind::Notices);
        let Some(open) = &mut self.panel.open[Kind::Notices as usize] else { return };
        if !on {
            self.panel.open[Kind::Notices as usize] = None;
        } else if let Content::Notices(list) = &mut open.content
            && notices::board().look(|state| list.update(state))
        {
            // Only on a change, or one that is slow to take it would be asked over and over.
            if showing && missed > 0 {
                notices::board().send(notices::Command::Seen);
            }
            self.panel_refresh(Kind::Notices);
        }
    }

    /// What is out of the time pill, which changed width, goes back to it as it is now.
    fn clock_resized(&mut self) {
        let pill = self.pill_rect_in(place::CLOCK, self.geo);
        let [x, _, width, _] = pill;
        self.panel_return_to(Kind::Clock, (x, width), None);
        let [x, _, width, _] = bud(self.side_place(place::CLOCK).align, pill);
        self.panel_return_to(Kind::Notices, (x, width), None);
    }

    /// Do what the list asked for.
    fn notices_run(&mut self, kind: Kind) {
        let Some(Content::Notices(list)) = self.panel.content(kind) else { return };
        for ask in std::mem::take(&mut list.asks) {
            let (id, key) = match ask {
                noticelist::Ask::Send(command) => {
                    notices::board().send(command);
                    continue;
                }
                noticelist::Ask::Open(id) => (id, None),
                noticelist::Ask::Press(id, key) => (id, Some(key)),
            };
            match (&self.activation, &self.seat) {
                (Some(activation), Some(seat)) if self.panel.serial != 0 => activation.request_token(
                    &self.qh,
                    RequestData { app_id: None, seat_and_serial: Some((seat.clone(), self.panel.serial)), surface: Some(self.layer.wl_surface().clone()), udata: Mutex::new(Some(crate::Pending::Notice { id, key })) },
                ),
                _ => notices::board().send(crate::notice_command(id, key, None)),
            }
        }
    }

    /// Show a panel that is not on screen, sending the others back. `place` and `joined` are those
    /// of the pill it grows from.
    pub(crate) fn panel_show(&mut self, kind: Kind, content: Content, from: From, place: Place, joined: bool) -> Result<(), Box<dyn std::error::Error>> {
        self.panel_show_at(kind, content, from, place, joined, None)
    }

    /// As `panel_show`, with the panel's left on the screen when it does not go by the pill.
    fn panel_show_at(&mut self, kind: Kind, mut content: Content, from: From, place: Place, joined: bool, left: Option<i32>) -> Result<(), Box<dyn std::error::Error>> {
        self.preview_dismiss();
        self.link.tell(screens::PANEL);
        self.panel_close_others(kind);
        let geo = self.shown();
        let screen = self.screen().and_then(|i| i.logical_size).unwrap_or((1920, 1080));
        let fonts = self.clock.fonts().ok_or("no font")?;
        // `rise` rests beyond the pill; what does not come out of the pill itself `fades` in.
        let (rise, fades, pill, button, mut face) = match from {
            From::Lift { pill, face } => (false, false, pill, pill, face),
            From::Rise { button, beside } => (true, true, beside, button, None),
            From::Aside { bud, pill } => (false, true, pill, bud, None),
        };
        if let Some(face) = &mut face {
            swap_red_blue(face.data_mut());
        }
        let [cx, cy, cw, ch] = pill;
        let max_height = max_height(screen.1, rise, ch, geo.gap);
        let (surface_height, y, edge) = column(place.top, rise, (geo.reach - geo.drop, geo.below(), geo.gap), ch, max_height);
        let mut hang = Hang { align: place.align, joined: joined && !rise, screen: screen.0, gap: geo.gap, reach: geo.reach, pill: (cx, cw), left, at: 0, edge: edge as f32, top: place.top };
        // A list grows from beside the pill, which its surface has to hold rather than the pill.
        if matches!(kind, Kind::Notices) {
            hang.pill = (button[0], button[2]);
        }
        let (at, surface_width, _) = hang.span(content.max_width());
        hang.at = at;
        let [bx, by, bw, bh] = button;
        let closed = [(bx - at) as f32, (y + by - cy) as f32, bw as f32, bh as f32];

        let env = Env { fonts: &fonts, accent: self.theme.accent, scale: self.scale, time: &self.clock.lines[0], timer: self.panel.timer };
        content.clock(Instant::now(), self.theme.animate);
        content.build(&env);
        let mut pixels = content.paint(&env);
        if let Some(pixels) = &mut pixels {
            swap_red_blue(pixels.data_mut());
        }
        let size = [content.width(), content.height().min(max_height as f32).floor()];

        let surface = self.compositor.create_surface(&self.qh);
        let effect = self.effects.get_background_effect(&surface, &self.qh).ok();
        let layer = self.layer_shell.create_layer_surface(&self.qh, surface, Layer::Top, Some(crate::NAMESPACE), Some(&self.output));
        layer.set_exclusive_zone(0);
        layer.set_keyboard_interactivity(kind.keyboard());
        layer.set_size(surface_width as u32, surface_height as u32);
        place::pin(&layer, place, &geo);
        layer.commit();
        let pool = SlotPool::new((surface_width * surface_height * 4) as usize * (self.scale * self.scale) as usize, &self.shm)?;
        self.panel.open[kind as usize] = Some(Box::new(Open {
            layer,
            effect,
            pool,
            size: (surface_width, surface_height),
            closed,
            open: hang.rect(size),
            hang,
            surface_top: cy - y,
            resize: Size { from: size, to: size, start: None },
            max_height: max_height as f32,
            rise: fades,
            face,
            scale: self.scale,
            morph: Morph { from: 0.0, velocity: 0.0, target: 1.0, start: Instant::now(), instant: true },
            content,
            fonts,
            buffers: Vec::new(),
            drawn: [0; 4],
            region: None,
            pixels,
            animating: false,
            glass: None,
            rested: None,
            stale: false,
            dirty: false,
            moving: false,
            started: false,
            scroll: 0.0,
            pointer: None,
            guard: Guard::default(),
            configured: false,
            frame_pending: false,
            lifted: false,
        }));
        Ok(())
    }

    pub(crate) fn panel_configured(&mut self, surface: &wl_surface::WlSurface) {
        let animate = self.theme.animate;
        let Some(kind) = self.panel.kind_of(surface) else { return };
        let Some(open) = &mut self.panel.open[kind as usize] else { return };
        if std::mem::replace(&mut open.configured, true) {
            return self.panel_draw(kind);
        }
        open.morph = Morph { from: 0.0, velocity: 0.0, target: 0.0, start: Instant::now(), instant: true };
        if open.rise {
            open.started = true;
            open.morph.go(Instant::now(), 1.0, animate);
            return self.panel_draw(kind);
        }
        // First the pill as it looks closed, then the bar gives its own up, then it grows.
        self.panel_draw(kind);
        if let Some(open) = &mut self.panel.open[kind as usize] {
            open.lifted = true;
            open.started = true;
            open.morph.go(Instant::now(), 1.0, animate);
        }
        self.clock.changed = true;
        self.redraw();
        self.panel_draw(kind);
    }

    pub(crate) fn panel_frame(&mut self, surface: &wl_surface::WlSurface) {
        let Some(kind) = self.panel.kind_of(surface) else { return };
        let Some(open) = &mut self.panel.open[kind as usize] else { return };
        open.frame_pending = false;
        if std::mem::take(&mut open.dirty) || open.moving {
            self.panel_draw(kind);
        }
    }

    /// What the panel of `kind` came out of is now `width` wide at `x` on the screen and looks like
    /// `face`: it goes back to that. The open panel stays where it is.
    pub(crate) fn panel_return_to(&mut self, kind: Kind, (x, width): (i32, i32), face: Option<Pixmap>) {
        let Some(open) = &mut self.panel.open[kind as usize] else { return };
        (open.closed[0], open.closed[2]) = ((x - open.hang.at) as f32, width as f32);
        if let Some(mut face) = face {
            swap_red_blue(face.data_mut());
            open.face = Some(face);
        }
        self.panel_draw(kind);
    }

    /// Put the shape as it is now on screen, or note that the next frame has to.
    fn panel_draw(&mut self, kind: Kind) {
        let blur = self.blurs();
        let look = self.look(blur);
        let geo = self.shown();
        // The closed pill it was lifted from is smaller than the bar.
        let closed = match kind {
            Kind::Clock | Kind::Notices => self.side_geo(place::CLOCK),
            Kind::System => self.side_geo(place::SYSTEM),
            _ => geo,
        };
        let accent = self.theme.accent;
        let timer = self.panel.timer;
        let lines = self.clock.lines.clone();
        let marks = self.clock.marks;
        let animate = self.theme.animate;
        let now = Instant::now();
        let Some(open) = &mut self.panel.open[kind as usize] else { return };
        if !open.configured {
            return;
        }
        if open.frame_pending {
            open.dirty = true;
            return;
        }
        let (p, _) = open.morph.at(now);
        open.reshape(now);
        let settled = open.morph.settled(now) && open.resize.settled(now);
        if settled && open.morph.target == 0.0 && open.started {
            // Back to the closed pill: the bar takes it over, then this surface goes.
            if std::mem::take(&mut open.lifted) {
                self.clock.changed = true;
                self.redraw();
            }
            self.panel.open[kind as usize] = None;
            if self.panel.active().is_none() {
                self.panel.held = None;
            }
            self.tick();
            return;
        }
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            open.content.clock(now, animate);
            // The part of the content that differs from the last frame's, in its pixels.
            let mut changed = None;
            let env = Env { fonts: &open.fonts, accent, scale: open.scale, time: &lines[0], timer };
            if open.animating {
                open.content.build(&env);
                open.stale = true;
            }
            if std::mem::take(&mut open.stale) {
                let mut pixels = open.content.paint(&env);
                if let Some(pixels) = &mut pixels {
                    swap_red_blue(pixels.data_mut());
                }
                changed = open.pixels.as_ref().zip(pixels.as_ref()).and_then(|(old, new)| difference(old, new));
                open.pixels = pixels;
            }
            open.animating = open.content.moving();
            let s = open.scale as f32;
            let scale = open.scale as i32;
            let (w, h) = (open.size.0 * scale, open.size.1 * scale);
            let (w_surface, h_surface) = (w, h);
            let rect = lerp(open.closed, open.open, p);
            let t = p.clamp(0.0, 1.0);
            let radius = corner(closed.radius as f32 + (open.content.corner() * open.content.zoom() - closed.radius as f32) * t, rect, open.rise);
            // A risen panel fades in as it leaves the button, and out as it returns.
            let alpha = if open.rise { (p * 4.0).clamp(0.0, 1.0) } else { 1.0 };
            // The blur cannot fade, so it waits for the glass to be there.
            let blur = blur && alpha >= 0.5;
            // The glass, on a part just large enough for it and its shadow.
            let (reach, above) = (geo.reach as f32, (geo.reach - geo.drop) as f32);
            let at = [(rect[0] - reach).floor(), (rect[1] - above).floor()];
            let inner = [rect[0] - at[0], rect[1] - at[1], rect[2], rect[3]];
            let size = ((inner[0] + inner[2] + reach).ceil() as i32 + 1, (inner[1] + inner[3] + geo.below() as f32).ceil() as i32 + 1);
            // More opaque as a panel, so text reads over anything.
            let look = draw::Look { opacity: look.opacity + (look.opacity.max(0.8) - look.opacity) * t, ..look };
            let origin = (at[0] as i32 * scale, at[1] as i32 * scale);
            let bounds = clip_to([origin.0, origin.1, size.0 * scale, size.1 * scale], (w, h));

            let free = (0..open.buffers.len()).find(|&i| open.buffers[i].0.canvas(&mut open.pool).is_some());
            let i = match free {
                Some(i) => i,
                None => {
                    let (buffer, _) = open.pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888)?;
                    // What a new buffer holds is unknown.
                    open.buffers.push((buffer, [0, 0, w, h]));
                    open.buffers.len() - 1
                }
            };
            let (buffer, used) = &mut open.buffers[i];
            let canvas = buffer.canvas(&mut open.pool).ok_or("the buffer is busy")?;
            let canvas = &mut canvas[..(w * h * 4) as usize];
            clear_outside(canvas, w, *used, bounds);
            *used = bounds;
            let glass = Glass { size, rect: inner, radius, reach, drop: geo.drop as f32, zoom: closed.zoom + (geo.zoom - closed.zoom) * t };
            let key = settled.then(|| {
                let [a, b, c, d] = inner.map(f32::to_bits);
                (size, [a, b, c, d, radius.to_bits()], look)
            });
            // At rest it is the same from frame to frame: painted once and copied.
            match key {
                Some(key) => {
                    let piece = (size.0 * scale, size.1 * scale);
                    if open.glass.as_ref().is_none_or(|g| g.0 != key) {
                        let mut kept = vec![0; (piece.0 * piece.1 * 4) as usize];
                        glass.paint_into(&look, open.scale, &mut kept, piece, (0, 0), true);
                        open.glass = Some((key, kept));
                    }
                    let [bx, by, bw, bh] = bounds;
                    let kept = &open.glass.as_ref().ok_or("no glass")?.1;
                    for y in by..by + bh {
                        let from = (((y - origin.1) * piece.0 + bx - origin.0) * 4) as usize;
                        let to = ((y * w + bx) * 4) as usize;
                        canvas[to..to + bw as usize * 4].copy_from_slice(&kept[from..from + bw as usize * 4]);
                    }
                }
                // While the size moves it is painted a few rows at a time, too few to be worth
                // the threads `paint_into` would start, which cost more time than they save.
                None => {
                    let rows = (90_000 / bounds[2].max(1)).max(1);
                    for top in (bounds[1]..bounds[1] + bounds[3]).step_by(rows as usize) {
                        let deep = rows.min(bounds[1] + bounds[3] - top);
                        let band = &mut canvas[(top * w * 4) as usize..((top + deep) * w * 4) as usize];
                        glass.paint_into(&look, open.scale, band, (w, deep), (origin.0, origin.1 - top), true);
                    }
                }
            }

            // What the closed pill showed goes early on the way; the time slides to the header
            // and the date fades out.
            let mut under_clock = 0;
            let [px, py, pw, ph] = open.closed;
            let gone = 1.0 - (p * 4.0).clamp(0.0, 1.0);
            if let Some(face) = &open.face {
                blend(canvas, (w, h), face, ((px * s).round() as i32, (py * s).round() as i32), bounds, gone);
            } else if let Some((right, middle, large)) = open.content.clock_spot().filter(|_| !open.rise) {
                let (regular, bold) = &open.fonts;
                // The count and the moon go with the glass of the pill; the text stays in the rest.
                if gone > 0.0 && marks != Default::default() && let Some(mut drawn) = Pixmap::new((pw * s).ceil() as u32, (ph * s).ceil() as u32) {
                    marks.paint(&mut drawn, [0.0, 0.0, pw, ph], closed.zoom, open.scale, accent, bold, 1.0);
                    swap_red_blue(drawn.data_mut());
                    blend(canvas, (w, h), &drawn, ((px * s).round() as i32, (py * s).round() as i32), bounds, gone);
                }
                let mut target = PixmapMut::from_bytes(canvas, w as u32, h as u32).ok_or("bad buffer")?;
                let [time, date] = &lines;
                let [first, second] = clock::middles(py, ph, closed.zoom);
                let [px, _, pw, _] = marks.room(open.closed, closed.zoom);
                if gone > 0.0 {
                    let size = clock::DATE * closed.zoom * s;
                    let left = (px + pw / 2.0) * s - regular.width(date, size) / 2.0;
                    regular.draw(&mut target, date, left.round(), second * s, size, [1.0, 1.0, 1.0, 0.62 * gone]);
                }
                let size = (clock::TIME * closed.zoom + (large - clock::TIME * closed.zoom) * t) * s;
                let width = bold.width(time, size);
                let from = ((px + pw / 2.0) * s - width / 2.0, first * s);
                let to = ((open.open[0] + right) * s - width, (open.open[1] + middle - open.scroll) * s);
                let along = |a: f32, b: f32| a + (b - a) * t;
                let (tx, ty) = (along(from.0, to.0), along(from.1, to.1));
                under_clock = (ty + size * 0.6) as i32;
                // Scrolled away, it leaves with the header.
                if t < 0.99 || ty - size / 2.0 >= open.open[1] * s {
                    bold.draw(&mut target, time, tx.round(), ty, size, [1.0, 1.0, 1.0, 0.97]);
                }
            }

            // The content waits in its final place and is uncovered.
            let [x, y, rw, rh] = rect.map(|v| (v * s).round() as i32);
            let [_, oy, _, oh] = open.open.map(|v| (v * s).round() as i32);
            // By the picture's own width, which during a change of page is that of the wider one.
            let slack = match (&open.content, &open.pixels) {
                (Content::Home(_), _) | (_, None) => 0.0,
                (_, Some(picture)) => (open.open[2] - picture.width() as f32 / s) / 2.0,
            };
            let ox = ((open.open[0] + slack) * s).round() as i32;
            let clip = {
                // Never under the clock while it is on its way up.
                let top = y.max(oy).max(if t < 0.99 { under_clock } else { 0 });
                [x + scale, top + scale, rw - scale * 2, (y + rh).min(oy + oh) - top - scale * 2]
            };
            // In late on the way up, out early on the way back.
            let shown = if open.morph.target > 0.0 { (p - 0.35) / 0.65 } else { (p - 0.6) / 0.4 };
            if let Some(content) = &open.pixels {
                blend(canvas, (w, h), content, (ox, oy - (open.scroll * s).round() as i32), clip, shown);
            }
            if alpha < 1.0 {
                fade(canvas, w, bounds, alpha);
            }

            let surface = open.layer.wl_surface();
            // On its way back to a button, the clicks are the pill's.
            let takes = !open.rise || open.morph.target > 0.0;
            let shape = (rect.map(|v| v.round() as i32), radius.round() as i32, blur, takes);
            if open.region != Some(shape) {
                open.region = Some(shape);
                let region = Region::new(&self.compositor)?;
                for [x, y, w, h] in draw::rounded_rows(shape.0, shape.1) {
                    region.add(x, y, w, h);
                }
                let none = Region::new(&self.compositor)?;
                surface.set_input_region(Some(if takes { region.wl_region() } else { none.wl_region() }));
                if let Some(effect) = &open.effect {
                    effect.set_blur_region(blur.then(|| region.wl_region()));
                }
            }
            surface.set_buffer_scale(scale);
            // What the last frame covered and what this one does.
            // At rest twice over with the same glass, only the content differs.
            let still = key.is_some() && std::mem::replace(&mut open.rested, key) == key && open.drawn == bounds;
            let [x, y, w, h] = match changed {
                Some([x, y, w, h]) if still && !matches!(open.content, Content::Home(_)) => clip_to([ox + x, oy - (open.scroll * s).round() as i32 + y, w, h], (w_surface, h_surface)),
                _ => union(open.drawn, bounds),
            };
            surface.damage_buffer(x, y, w, h);
            open.drawn = bounds;
            open.moving = !settled || open.animating;
            if open.started {
                surface.frame(&self.qh, FrameCallbackData(surface.clone()));
                open.frame_pending = true;
            }
            open.buffers[i].0.attach_to(surface)?;
            open.layer.commit();
            Ok(())
        })();
        if let Err(e) = result {
            eprintln!("smooth-linux: cannot draw the panel: {e}");
            self.panel.open[kind as usize] = None;
            self.clock.changed = true;
            self.redraw();
        }
    }

    /// Lay the content out again and show it, painting it at most once a frame.
    pub(crate) fn panel_refresh(&mut self, kind: Kind) {
        self.quick_run(kind);
        self.notices_run(kind);
        let animate = self.theme.animate;
        let accent = self.theme.accent;
        let timer = self.panel.timer;
        let Some(open) = &mut self.panel.open[kind as usize] else { return };
        let now = Instant::now();
        let before = open.under();
        open.content.clock(now, animate);
        open.content.build(&Env { fonts: &open.fonts, accent, scale: open.scale, time: &self.clock.lines[0], timer });
        let size = [open.content.width(), open.content.height().min(open.max_height).floor()];
        open.resize.aim(now, size, animate && open.content.eases());
        open.reshape(now);
        open.stale = true;
        if let Some(pointer) = open.pointer.filter(|_| open.morph.settled(now)) {
            let after = open.under();
            open.guard.shifted(pointer, before, after, now);
        }
        let tall = open.resize.to[1];
        self.panel_draw(kind);
        // The list is as tall as the time panel.
        if kind == Kind::Clock
            && let Some(Content::Notices(list)) = self.panel.content(Kind::Notices)
            && list.height != tall
        {
            list.height = tall;
            self.panel_refresh(Kind::Notices);
        }
    }

    /// Run the countdown and the seconds of what is shown.
    pub(crate) fn panel_tick(&mut self) {
        let ticks = milliseconds();
        if let Some(timer) = self.panel.timer.filter(|t| t.done(ticks)) {
            if self.link.ring(timer) {
                media::notify("Timer done", "Your smooth-linux timer has finished.");
            }
            self.panel.timer = self.link.timer();
        }
        // The island may be where the timer shows.
        let island = island::takes_timer(&self.config);
        let visible = !self.side_hidden(place::CLOCK) || self.panel.open(Kind::Clock) || island && !self.side_hidden(place::ISLAND);
        let timer = self.panel.timer;
        // Hidden, only its end matters.
        let at = timer.filter(|t| t.running()).and_then(|t| if visible { t.next_change(ticks) } else { Some(ticks + t.left(ticks)) });
        self.panel.set_alarm(at);
        let running = timer.filter(|_| !island).map(|t| format!("Timer {}", t.shown(ticks)));
        if visible && self.clock.update(running) && !self.panel.lifted(Kind::Clock) {
            self.redraw();
        }
        for kind in KINDS {
            // Painting the content takes a few frames' worth of time, so not while the shape moves.
            let now = Instant::now();
            if self.panel.open[kind as usize].as_mut().is_some_and(|o| o.morph.settled(now) && o.content.tick(timer)) {
                self.panel_refresh(kind);
            }
        }
    }

    /// Key repeat, and what arrived on the descriptors.
    pub(crate) fn panel_wake(&mut self, readable: bool) {
        if readable {
            let mut count = [0_u8; 8];
            if rustix::io::read(&self.panel.alarm, &mut count).is_ok() {
                self.panel.alarm_at = None;
            }
        }
        // Asked after all events of the round: the keyboard may have only moved between the two.
        if std::mem::take(&mut self.panel.unfocused) && !self.panel.focus.is_some_and(Kind::paired) {
            self.panel_close(Kind::Clock);
            self.panel_close(Kind::Notices);
        }
        let now = Instant::now();
        for kind in KINDS {
            if readable && self.panel.open[kind as usize].as_mut().is_some_and(|o| o.content.dispatch()) {
                self.panel_refresh(kind);
            }
            if self.panel.open[kind as usize].as_mut().is_some_and(|o| o.content.expire(now)) {
                self.panel_refresh(kind);
            }
        }
        if let Some((_, interval)) = self.panel.repeat
            && self.panel.held.as_ref().is_some_and(|h| now >= h.1)
            && let Some((event, _)) = self.panel.held.take()
        {
            self.panel.held = Some((event.clone(), now + interval));
            self.panel_type(&event);
        }
    }

    fn effect(&mut self, kind: Kind, effect: Option<Effect>) {
        // Before anything closes it.
        self.quick_run(kind);
        self.notices_run(kind);
        let timer = self.panel.timer;
        match effect {
            Some(Effect::Close) => return self.panel_close(kind),
            Some(Effect::Media(command)) => {
                if let Some(open) = &mut self.panel.open[kind as usize] {
                    open.content.send(command);
                }
            }
            Some(Effect::Start(seconds)) => self.panel.timer = Some(Timer::start(seconds, milliseconds())),
            Some(Effect::ToggleTimer) => {
                if let Some(timer) = &mut self.panel.timer {
                    timer.toggle(milliseconds());
                }
            }
            Some(Effect::StopTimer) => self.panel.timer = None,
            Some(Effect::Copy(text)) => self.copy(text),
            Some(Effect::Run(act)) => {
                if let finder::Act::Copy(text) = act {
                    self.copy(text);
                } else if let Some(command) = act.command() {
                    self.start(command, self.panel.serial);
                }
                return self.panel_close(kind);
            }
            Some(Effect::Session(session)) => {
                if let Some(system) = &self.system {
                    system.send(system::Command::Session(session));
                }
                return self.panel_close(kind);
            }
            Some(Effect::Pin { path, start, pin }) => self.start_pin(&path, start, pin),
            Some(Effect::Paste) => {
                if let Some(text) = self.clipboard()
                    && let Some(open) = &mut self.panel.open[kind as usize]
                {
                    open.content.paste(&text);
                }
            }
            None => {}
        }
        if self.panel.timer != timer {
            self.link.set_timer(self.panel.timer);
        }
        self.panel_tick();
        self.panel_refresh(kind);
    }

    /// Change the open Start menu and show it.
    pub(crate) fn panel_start(&mut self, change: impl FnOnce(&mut start::Start)) {
        if let Some(open) = &mut self.panel.open[Kind::Start as usize]
            && let Content::Start(c) = &mut open.content
        {
            change(&mut c.start);
            self.panel_refresh(Kind::Start);
        }
    }

    fn copy(&mut self, text: String) {
        if let (Some(manager), Some(device)) = (&self.panel.manager, &self.panel.device) {
            let source = manager.create_copy_paste_source(&self.qh, TEXT);
            source.set_selection(device, self.panel.serial);
            self.panel.copied = Some((source, text));
        }
    }

    /// The text on the clipboard.
    fn clipboard(&mut self) -> Option<String> {
        // Our own would have to be answered by this same loop.
        if let Some((_, text)) = &self.panel.copied {
            return Some(text.clone());
        }
        let offer = self.panel.device.as_ref()?.data().selection_offer()?;
        let mime = offer.with_mime_types(|types| TEXT.iter().find(|t| types.iter().any(|o| o == **t)).map(|t| t.to_string()))?;
        let (read, write) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC).ok()?;
        receive_to_fd(offer.inner(), mime, write);
        self.conn.flush().ok()?;
        let until = Instant::now() + Duration::from_millis(500);
        let mut file = std::fs::File::from(read);
        let mut bytes = Vec::new();
        let mut chunk = [0_u8; 1024];
        // The other program may be slow or gone, so never wait long for it.
        while bytes.len() < 4096 {
            let left = until.saturating_duration_since(Instant::now());
            let mut fds = [rustix::event::PollFd::new(&file, rustix::event::PollFlags::IN)];
            let timeout = Timespec::try_from(left).ok();
            if left.is_zero() || rustix::event::poll(&mut fds, timeout.as_ref()).unwrap_or(0) == 0 {
                break;
            }
            match file.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => bytes.extend_from_slice(&chunk[..n]),
            }
        }
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn panel_type(&mut self, event: &KeyEvent) {
        let modifiers = self.panel.modifiers;
        let text = event.utf8.clone().unwrap_or_default();
        let key = match event.keysym {
            Keysym::Tab | Keysym::ISO_Left_Tab => Key::Tab,
            Keysym::Return | Keysym::KP_Enter => Key::Enter,
            Keysym::Escape => Key::Escape,
            Keysym::BackSpace => Key::Backspace,
            Keysym::Delete => Key::Delete,
            Keysym::Left => Key::Left,
            Keysym::Right => Key::Right,
            Keysym::Up => Key::Up,
            Keysym::Down => Key::Down,
            Keysym::Home => Key::Home,
            Keysym::End => Key::End,
            Keysym::a | Keysym::A if modifiers.ctrl => Key::SelectAll,
            Keysym::c | Keysym::C if modifiers.ctrl => Key::Copy,
            Keysym::x | Keysym::X if modifiers.ctrl => Key::Cut,
            Keysym::v | Keysym::V if modifiers.ctrl => Key::Paste,
            _ if !modifiers.ctrl && !text.is_empty() && !text.chars().any(char::is_control) => Key::Text(&text),
            _ => return,
        };
        let Some(kind) = self.panel.active() else { return };
        let Some(open) = &mut self.panel.open[kind as usize] else { return };
        let effect = open.content.key(key, modifiers.shift);
        self.effect(kind, effect);
        // Keep what has the focus in view.
        let Some(open) = &mut self.panel.open[kind as usize] else { return };
        if let Some([_, y, _, h]) = open.content.focused() {
            let view = open.open[3];
            let scroll = open.scroll.min(y - 8.0).max(y + h + 8.0 - view).clamp(0.0, (open.content.height() - view).max(0.0));
            if scroll != open.scroll {
                open.scroll = scroll;
                self.panel_draw(kind);
            }
        }
    }

    pub(crate) fn panel_pointer(&mut self, conn: &Connection, event: &PointerEvent) {
        let Some(kind) = self.panel.kind_of(&event.surface) else { return };
        let (accent, timer) = (self.theme.accent, self.panel.timer);
        let Some(open) = &mut self.panel.open[kind as usize] else { return };
        let (x, y) = (event.position.0 as f32, event.position.1 as f32);
        let env = Env { fonts: &open.fonts, accent, scale: open.scale, time: &self.clock.lines[0], timer };
        // While it grows or shrinks, a click where the pill was turns it round.
        let [px, py, pw, ph] = open.closed;
        if matches!(event.kind, PointerEventKind::Press { button: BTN_LEFT, .. }) && !open.morph.settled(Instant::now()) && (px..px + pw).contains(&x) && (py..py + ph).contains(&y) {
            // Nothing stays pressed.
            open.content.pointer(Pointer::Press { blocked: true }, (0.0, 0.0), false, &env);
            self.panel_flip(kind);
            return;
        }
        let [ox, oy, w, h] = open.open;
        let inside = open.morph.target > 0.0 && (ox..ox + w).contains(&x) && (oy..oy + h).contains(&y);
        let (cx, cy) = (x - ox - open.slack(), y - oy + open.scroll);
        open.pointer = (!matches!(event.kind, PointerEventKind::Leave { .. })).then_some((x, y));
        let pointer = match event.kind {
            PointerEventKind::Press { button: BTN_LEFT, serial, .. } => {
                self.panel.serial = serial;
                Pointer::Press { blocked: open.guard.blocks((x, y), Instant::now()) }
            }
            PointerEventKind::Release { button: BTN_LEFT, serial, .. } => {
                self.panel.serial = serial;
                Pointer::Release
            }
            PointerEventKind::Release { button: button @ (BTN_RIGHT | BTN_MIDDLE), serial, .. } => {
                self.panel.serial = serial;
                if open.guard.blocks((x, y), Instant::now()) { Pointer::Move } else { Pointer::Button(button) }
            }
            PointerEventKind::Axis { vertical, .. } => {
                if let Some(moved) = open.content.wheel(cx, cy, vertical.absolute as f32).filter(|_| inside) {
                    if moved {
                        self.panel_refresh(kind);
                    }
                    return;
                }
                let room = (open.content.height() - h).max(0.0);
                let scroll = (open.scroll + vertical.absolute as f32 * 2.0).clamp(0.0, room);
                if scroll != open.scroll {
                    open.scroll = scroll;
                    return self.panel_draw(kind);
                }
                Pointer::Move
            }
            PointerEventKind::Leave { .. } => Pointer::Leave,
            PointerEventKind::Enter { .. } => {
                self.cursor = None;
                Pointer::Move
            }
            _ => Pointer::Move,
        };
        let reply = open.content.pointer(pointer, (cx, cy), inside, &env);
        if pointer != Pointer::Leave {
            self.set_cursor(conn, reply.cursor);
        }
        match reply.click {
            Some(effect) => self.effect(kind, effect),
            None if reply.dirty => self.panel_refresh(kind),
            None => {}
        }
    }

    pub(crate) fn keyboard_added(&mut self, qh: &QueueHandle<Pill>, seat: &wayland_client::protocol::wl_seat::WlSeat) {
        if self.panel.keyboard.is_none() {
            match self.seats.get_keyboard(qh, seat, None) {
                Ok(keyboard) => self.panel.keyboard = Some(keyboard),
                Err(e) => eprintln!("smooth-linux: no keyboard: {e}"),
            }
            self.panel.device = self.panel.manager.as_ref().map(|m| m.get_data_device(qh, seat));
        }
    }

    pub(crate) fn keyboard_removed(&mut self) {
        if let Some(keyboard) = self.panel.keyboard.take() {
            keyboard.release();
        }
        self.panel.held = None;
        self.panel.device = None;
    }
}

impl Open {
    /// The control under the pointer and where it is on the surface.
    fn under(&self) -> Option<(Under, [f32; 4])> {
        let (x, y) = self.pointer?;
        let [ox, oy, ..] = self.open;
        let ox = ox + self.slack();
        let top = oy - self.scroll;
        self.content.under(x - ox, y - top).map(|(id, [rx, ry, w, h])| (id, [rx + ox, ry + top, w, h]))
    }

    /// Where the content's left is from the panel's: a menu stays centred while the width eases.
    fn slack(&self) -> f32 {
        match self.content {
            Content::Home(_) => 0.0,
            _ => (self.open[2] - self.content.width()) / 2.0,
        }
    }

    /// Put the panel where its size at `now` says.
    fn reshape(&mut self, now: Instant) {
        self.open = self.hang.rect(self.resize.at(now));
        self.scroll = self.scroll.clamp(0.0, (self.content.height() - self.resize.to[1]).max(0.0));
    }
}

impl KeyboardHandler for Pill {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, surface: &wl_surface::WlSurface, serial: u32, _: &[u32], _: &[Keysym]) {
        self.panel.serial = serial;
        self.panel.focus = self.panel.kind_of(surface);
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, surface: &wl_surface::WlSurface, _: u32) {
        self.panel.held = None;
        // The focus went elsewhere: a click outside.
        self.panel.focus = None;
        match self.panel.kind_of(surface) {
            Some(kind) if kind.paired() => self.panel.unfocused = true,
            Some(kind) => self.panel_close(kind),
            None => {}
        }
    }
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, serial: u32, event: KeyEvent) {
        self.panel.serial = serial;
        if self.organize.is_some() {
            return self.organize_key(&event);
        }
        // Only keys that type or move repeat.
        let repeats = !matches!(event.keysym, Keysym::Return | Keysym::KP_Enter | Keysym::Escape);
        self.panel.held = self.panel.repeat.filter(|_| repeats).map(|(delay, _)| (event.clone(), Instant::now() + delay));
        self.panel_type(&event);
    }
    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, serial: u32, event: KeyEvent) {
        self.panel.serial = serial;
        if self.organize.is_some() {
            return self.organize_key(&event);
        }
        self.panel_type(&event);
    }
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        if self.panel.held.as_ref().is_some_and(|h| h.0.raw_code == event.raw_code) {
            self.panel.held = None;
        }
    }
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, modifiers: Modifiers, _: RawModifiers, _: u32) {
        self.panel.modifiers = modifiers;
    }
    fn update_repeat_info(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, info: RepeatInfo) {
        self.panel.repeat = match info {
            RepeatInfo::Repeat { rate, delay } => Some((Duration::from_millis(delay.into()), Duration::from_millis(u64::from(1000 / rate).max(1)))),
            RepeatInfo::Disable => None,
        };
    }
}

impl DataSourceHandler for Pill {
    fn accept_mime(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_source::WlDataSource, _: Option<String>) {}
    fn send_request(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &wl_data_source::WlDataSource, _: String, pipe: WritePipe) {
        if let Some((_, text)) = self.panel.copied.as_ref().filter(|(s, _)| s.inner() == source) {
            let text = text.clone();
            // Apart from the loop, which must not wait for a slow reader.
            std::thread::spawn(move || std::fs::File::from(OwnedFd::from(pipe)).write_all(text.as_bytes()));
        }
    }
    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &wl_data_source::WlDataSource) {
        if self.panel.copied.as_ref().is_some_and(|(s, _)| s.inner() == source) {
            self.panel.copied = None;
        }
    }
    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_source::WlDataSource) {}
    fn dnd_finished(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_source::WlDataSource) {}
    fn action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_source::WlDataSource, _: DndAction) {}
}

/// Only the clipboard is used; nothing is dragged here.
impl DataDeviceHandler for Pill {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_device::WlDataDevice, _: f64, _: f64, _: &wl_surface::WlSurface) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_device::WlDataDevice) {}
    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_device::WlDataDevice, _: f64, _: f64) {}
    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_device::WlDataDevice) {}
    fn drop_performed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_data_device::WlDataDevice) {}
}

impl DataOfferHandler for Pill {
    fn source_actions(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
    fn selected_action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &mut DragOffer, _: DndAction) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pills::place::Align;

    #[test]
    fn a_reused_buffer_keeps_nothing_of_what_was_vacated() {
        for (old, new) in [([0, 0, 8, 8], [2, 2, 4, 4]), ([1, 1, 3, 3], [5, 5, 3, 3]), ([2, 0, 6, 8], [0, 3, 5, 2]), ([2, 2, 2, 2], [0, 0, 8, 8])] {
            let inside = |[x, y, w, h]: [i32; 4], px: i32, py: i32| (x..x + w).contains(&px) && (y..y + h).contains(&py);
            let mut canvas = vec![1_u8; 8 * 8 * 4];
            clear_outside(&mut canvas, 8, old, new);
            for (i, p) in canvas.chunks(4).enumerate() {
                let (x, y) = (i as i32 % 8, i as i32 / 8);
                assert_eq!(p[0] == 0, inside(old, x, y) && !inside(new, x, y), "{old:?} {new:?} at {x},{y}");
                assert!(inside(union(old, new), x, y) || !(inside(old, x, y) || inside(new, x, y)));
            }
        }
        assert_eq!(clip_to([-3, 5, 10, 10], (8, 8)), [0, 5, 7, 3]);
        assert_eq!(union([0; 4], [1, 2, 3, 4]), [1, 2, 3, 4]);
    }

    #[test]
    fn only_what_differs_is_damaged() {
        let a = Pixmap::new(8, 8).unwrap();
        let mut b = a.clone();
        assert_eq!(difference(&a, &b), Some([0; 4]));
        for (x, y) in [(2, 3), (5, 6)] {
            b.data_mut()[(y * 8 + x) * 4 + 1] = 9;
        }
        assert_eq!(difference(&a, &b), Some([2, 3, 4, 4]));
        assert_eq!(difference(&a, &Pixmap::new(8, 7).unwrap()), None);
    }

    #[test]
    fn a_new_size_is_reached_without_going_past_it() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut size = Size { from: [640.0, 500.0], to: [640.0, 500.0], start: None };
        size.aim(start, [800.0, 300.0], true);
        assert_eq!(size.at(start), [640.0, 500.0]);
        let mut last = [640.0, 500.0];
        for ms in (10..=500).step_by(10) {
            let [w, h] = size.at(at(ms));
            assert!(w >= last[0] && w <= 800.0 && h <= last[1] && h >= 300.0, "{ms}: {w} {h}");
            last = [w, h];
        }
        assert!(size.settled(at(500)));
        // Aimed elsewhere on the way, it sets off from where it is.
        let mut back = Size { from: [640.0, 500.0], to: [800.0, 300.0], start: Some(start) };
        back.aim(at(100), [640.0, 500.0], true);
        assert_eq!(back.at(at(100)), size.at(at(100)));
        assert_eq!(back.at(at(600)), [640.0, 500.0]);
        back.aim(at(600), [100.0, 100.0], false);
        assert_eq!(back.at(at(600)), [100.0, 100.0]);
    }

    #[test]
    fn a_panel_can_rise_from_a_button_narrower_than_the_rounding() {
        let look = draw::Look { top: [0.1; 3], bottom: [0.05; 3], opacity: 0.5, border: 1.0, shadow: 1.0, gloss: 1.0, blur: true };
        for p in [-0.01, 0.0, 0.0001, 0.01, 0.3] {
            let rect = lerp([34.0, 28.0, 30.0, 36.0], [34.0, 28.0, 440.0, 600.0], p);
            let size = (rect[2] as i32 + 70, rect[3] as i32 + 70);
            let radius = corner(24.0, rect, true);
            assert!(Glass { size, rect, radius, reach: 34.0, drop: 6.0, zoom: 1.0 }.paint(&look, 1).is_some(), "{p}");
        }
    }

    #[test]
    fn a_risen_panel_rests_beyond_its_pill_inside_the_screen() {
        let (screen, gap, reach, above, below, pill) = ((1920, 1080), 8, 34, 28, 40, 56);
        let max = screen.1 - pill - gap * 3;
        for top in [true, false] {
            // The pill's top on the screen, and the surface's, from its margin.
            let pill_top = if top { gap } else { screen.1 - gap - pill };
            let (height, y, edge) = column(top, true, (above, below, gap), pill, max);
            let surface = if top { gap - above } else { screen.1 - (gap - below) - height };
            assert_eq!(surface + y, pill_top, "{top}");
            for (align, cx) in [(Align::Left, 8), (Align::Center, 660), (Align::Right, 1312)] {
                let mut hang = Hang { align, joined: false, screen: screen.0, gap, reach, pill: (cx, 600), left: None, at: 0, edge: edge as f32, top };
                let (at, width, _) = hang.span(800.0);
                hang.at = at;
                for size in [[640.0, max as f32], [800.0, 300.0]] {
                    let [x, py, w, h] = hang.rect(size);
                    let (sx, sy) = (at as f32 + x, surface as f32 + py);
                    assert!(sx >= gap as f32 && sx + w <= (screen.0 - gap) as f32, "{top} {align:?} {sx} {w}");
                    assert!(sy >= gap as f32 && sy + h <= (screen.1 - gap) as f32, "{top} {align:?} {sy} {h}");
                    let beyond = if top { sy - (pill_top + pill) as f32 } else { pill_top as f32 - (sy + h) };
                    assert_eq!(beyond, gap as f32, "{top} {align:?}");
                    assert!(x >= 0.0 && x + w <= width as f32, "on the surface");
                }
            }
        }
        // A lifted one keeps the pill's edge nearest the screen's.
        assert_eq!(column(false, false, (above, below, gap), pill, 800), (868, 772, 828));
        assert_eq!(column(true, false, (above, below, gap), pill, 800), (868, 28, 28));
    }
}

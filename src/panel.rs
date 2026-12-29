//! The time pill growing into the home panel. One glass shape on a surface of its own: it starts
//! as the closed pill, pixel for pixel, and springs from the pill's far edge (from the screen's)
//! into the panel and back.
//! The spring is ported from Smooth (crates/motion/src/lib.rs, by fursonek, GPL-3.0).
use crate::clock;
use crate::draw::{self, Panel as Glass};
use crate::place::{self, Place};
use crate::home::{Effect, Guard, Home, Id, Key, World};
use crate::media::{self, Media};
use crate::store::{self, Store};
use crate::text::Font;
use crate::timer::Timer;
use crate::{Pill, swap_red_blue};
use resvg::tiny_skia::{Pixmap, PixmapMut};
use rustix::time::{ClockId, Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, Timespec, clock_gettime, timerfd_create, timerfd_settime};
use smithay_client_toolkit::{
    compositor::{FrameCallbackData, Region},
    data_device_manager::{
        DataDeviceManagerState, WritePipe,
        data_device::{DataDevice, DataDeviceHandler},
        data_offer::{DataOfferHandler, DragOffer, receive_to_fd},
        data_source::{CopyPasteSource, DataSourceHandler},
    },
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers, RepeatInfo},
        pointer::{BTN_LEFT, CursorIcon, PointerEvent, PointerEventKind},
    },
    shell::{
        WaylandSurface,
        wlr_layer::{KeyboardInteractivity, Layer, LayerSurface},
    },
    shm::slot::{Buffer, SlotPool},
};
use std::io::{Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::process::Command;
use std::time::{Duration, Instant};
use wayland_client::{
    Connection, QueueHandle,
    protocol::{wl_data_device, wl_data_device_manager::DndAction, wl_data_source, wl_keyboard, wl_shm, wl_surface},
};
use wayland_protocols::ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1;

const TEXT: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];

/// A mass-1 spring: natural frequency in rad/s and damping ratio. Smooth's panel and retreat.
const OPEN: (f32, f32) = (15.0, 0.78);
const CLOSE: (f32, f32) = (19.0, 1.0);

/// Position and velocity `t` seconds after starting at `x0` with velocity `v0`.
fn sample((w, z): (f32, f32), x0: f32, v0: f32, target: f32, t: f32) -> (f32, f32) {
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

fn milliseconds() -> u64 {
    let t = clock_gettime(ClockId::Boottime);
    t.tv_sec as u64 * 1000 + t.tv_nsec as u64 / 1_000_000
}

struct Open {
    layer: LayerSurface,
    effect: Option<ExtBackgroundEffectSurfaceV1>,
    pool: SlotPool,
    /// Size of the surface.
    size: (i32, i32),
    /// The closed pill and the panel, inside the surface.
    closed: [f32; 4],
    open: [f32; 4],
    max_height: f32,
    /// Hanging from a pill at the top, so it grows downwards.
    top: bool,
    zoom: f32,
    scale: u32,
    morph: Morph,
    home: Home,
    media: Option<Media>,
    art: (String, Option<Pixmap>),
    fonts: (Font, Font),
    /// Buffers to draw in again, each with the part it has something in.
    buffers: Vec<(Buffer, [i32; 4])>,
    /// The part of the surface with something on it, in pixels.
    drawn: [i32; 4],
    /// The shape the input and blur regions were last made for.
    region: Option<([i32; 4], i32, bool)>,
    /// The content, its red and blue as `wl_shm` wants them.
    content: Option<Pixmap>,
    /// What the content was painted for, to notice the time passing.
    stamp: (u32, String, i64),
    scroll: f32,
    pressed: Option<Id>,
    /// The pointer on the surface, and the guard for what moves under it.
    pointer: Option<(f32, f32)>,
    guard: Guard,
    configured: bool,
    frame_pending: bool,
    /// The bar has given its pill to this surface.
    lifted: bool,
}

pub struct State {
    pub timer: Option<Timer>,
    /// Goes off when the shown seconds change or the timer ends.
    alarm: OwnedFd,
    alarm_at: Option<u64>,
    open: Option<Box<Open>>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    manager: Option<DataDeviceManagerState>,
    device: Option<DataDevice>,
    /// What we offer on the clipboard.
    copied: Option<(CopyPasteSource, String)>,
    modifiers: Modifiers,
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
            open: None,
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

    pub fn open(&self) -> bool {
        self.open.is_some()
    }

    /// The bar leaves out its time pill while this surface shows it.
    pub fn lifted(&self) -> bool {
        self.open.as_ref().is_some_and(|o| o.lifted)
    }

    pub fn owns(&self, surface: &wl_surface::WlSurface) -> bool {
        self.open.as_ref().is_some_and(|o| o.layer.wl_surface() == surface)
    }

    /// Take the panel away at once, with no animation; false when there was none.
    pub fn drop_open(&mut self) -> bool {
        self.held = None;
        self.open.take().is_some()
    }

    /// Descriptors the loop has to watch.
    pub fn fds(&self) -> impl Iterator<Item = BorrowedFd<'_>> {
        let media = self.open.as_ref().and_then(|o| o.media.as_ref()).map(Media::fd);
        std::iter::once(self.alarm.as_fd()).chain(media)
    }

    pub fn deadline(&self) -> Option<Instant> {
        let open = self.open.as_ref()?;
        let playing = open.media.as_ref().and_then(|m| m.player.as_ref()).filter(|p| p.playing && p.length > 0);
        let progress = playing.map(|p| Instant::now() + Duration::from_micros(1_000_000 - (p.position() % 1_000_000) as u64));
        [progress, open.home.expiry(), self.held.as_ref().map(|h| h.1)].into_iter().flatten().min()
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
fn user_name() -> String {
    // SAFETY: the entry is read right away, before anything else can reuse its storage.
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
    let alpha = (alpha.clamp(0.0, 1.0) * 256.0) as u32;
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
    let rows = &mut dst[top as usize * stride..bottom as usize * stride];
    draw::in_bands(rows, stride, wide / 4 * (bottom - top) as usize, |first, band| {
        for (row, to) in (top + first as i32..).zip(band.chunks_exact_mut(stride)) {
            let from = &src[(((row - y) * sw + left - x) * 4) as usize..][..wide];
            let to = &mut to[(left * 4) as usize..][..wide];
            for (to, from) in to.as_chunks_mut::<4>().0.iter_mut().zip(from.as_chunks::<4>().0) {
                if from[3] == 0 {
                    continue;
                }
                let keep = 255 - ((u32::from(from[3]) * alpha) >> 8);
                for (t, &f) in to.iter_mut().zip(from) {
                    *t = (((u32::from(f) * alpha) >> 8) + (u32::from(*t) * keep + 127) / 255).min(255) as u8;
                }
            }
        }
    });
}

fn lerp(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

impl Pill {
    /// Open the panel, or send it back.
    pub(crate) fn toggle_panel(&mut self) {
        let animate = self.theme.animate;
        if let Some(open) = &mut self.panel.open {
            let target = if open.morph.target > 0.0 { 0.0 } else { 1.0 };
            open.morph.go(Instant::now(), target, animate);
            self.panel.held = None;
            self.panel_draw();
        } else if let Err(e) = self.panel_show() {
            eprintln!("smooth-linux: cannot open the panel: {e}");
        }
    }

    pub(crate) fn panel_close(&mut self) {
        if self.panel.open.as_ref().is_some_and(|o| o.morph.target > 0.0) {
            self.toggle_panel();
        }
    }

    fn panel_show(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        self.preview_dismiss();
        let geo = self.shown();
        let screen = self.screen().and_then(|i| i.logical_size).unwrap_or((1920, 1080));
        let fonts = self.clock.fonts().ok_or("no font")?;
        let zoom = (geo.zoom * 0.85).min((screen.0 - geo.gap * 2) as f32 / crate::home::WIDTH);
        let max_height = (screen.1 as f32 * 0.8).floor();
        let now = clock::local(clock::unix());
        let path = store::path().ok_or("HOME is not set")?;
        let mut home = Home::new(Store::load(&path), now.date, user_name(), first_weekday(), zoom);
        if home.store.locked {
            eprintln!("smooth-linux: cannot read {}; nothing will be saved", path.display());
        }
        let media = Media::connect().map_err(|e| eprintln!("smooth-linux: no media controls: {e}")).ok();
        let clock_width = fonts.1.width(&self.clock.lines[0], home.clock_spot().2);
        home.build(&World { now, player: media.as_ref().and_then(|m| m.player.as_ref()), timer: self.panel.timer.as_ref(), ticks: milliseconds(), accent: self.theme.accent, clock_width });

        // Where the closed pill is across the screen.
        let joined = self.joined();
        let pill = if joined { geo } else { geo.leading(self.clock.width) };
        let pill_place = self.clock_place();
        let [cx, _, cw, ch] = place::layout(screen, [pill_place, Place::bar(&self.config)], &pill, joined)[place::CLOCK];
        let width = home.width();
        let (at, surface_width, left) = place::span(pill_place.align, joined, screen.0, geo.gap, geo.reach, (cx, cw), width.round() as i32);
        let surface_height = geo.reach - geo.drop + max_height as i32 + geo.below();
        let y = if pill_place.top { geo.reach - geo.drop } else { surface_height - geo.below() - ch };
        let closed = [(cx - at) as f32, y as f32, cw as f32, ch as f32];
        let open = [(left - at) as f32, 0.0, width, 0.0];

        let surface = self.compositor.create_surface(&self.qh);
        let effect = self.effects.get_background_effect(&surface, &self.qh).ok();
        let layer = self.layer_shell.create_layer_surface(&self.qh, surface, Layer::Top, Some("smooth-linux-panel"), None);
        layer.set_exclusive_zone(0);
        layer.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
        layer.set_size(surface_width as u32, surface_height as u32);
        place::pin(&layer, pill_place, &geo);
        layer.commit();
        let pool = SlotPool::new((surface_width * surface_height * 4) as usize * (self.scale * self.scale) as usize, &self.shm)?;
        let mut panel = Open {
            layer,
            effect,
            pool,
            size: (surface_width, surface_height),
            closed,
            open,
            max_height,
            top: pill_place.top,
            zoom,
            scale: self.scale,
            morph: Morph { from: 0.0, velocity: 0.0, target: 1.0, start: Instant::now(), instant: true },
            home,
            media,
            art: (String::new(), None),
            fonts,
            buffers: Vec::new(),
            drawn: [0; 4],
            region: None,
            content: None,
            stamp: (now.minutes, String::new(), 0),
            scroll: 0.0,
            pressed: None,
            pointer: None,
            guard: Guard::default(),
            configured: false,
            frame_pending: false,
            lifted: false,
        };
        panel.paint(self.theme.accent);
        self.panel.open = Some(Box::new(panel));
        Ok(())
    }

    pub(crate) fn panel_configured(&mut self) {
        let animate = self.theme.animate;
        let Some(open) = &mut self.panel.open else { return };
        if std::mem::replace(&mut open.configured, true) {
            return self.panel_draw();
        }
        // First the pill as it looks closed, then the bar gives its own up, then it grows.
        open.morph = Morph { from: 0.0, velocity: 0.0, target: 0.0, start: Instant::now(), instant: true };
        self.panel_draw();
        if let Some(open) = &mut self.panel.open {
            open.lifted = true;
            open.morph.go(Instant::now(), 1.0, animate);
        }
        self.clock.changed = true;
        self.redraw();
        self.panel_draw();
    }

    pub(crate) fn panel_frame(&mut self) {
        if let Some(open) = &mut self.panel.open {
            open.frame_pending = false;
        }
        self.panel_draw();
    }

    /// Put the shape as it is now on screen.
    fn panel_draw(&mut self) {
        let blur = self.blurs();
        let look = self.look(blur);
        let geo = self.shown();
        let lines = self.clock.lines.clone();
        let now = Instant::now();
        let Some(open) = &mut self.panel.open else { return };
        if !open.configured || open.frame_pending {
            return;
        }
        let (p, _) = open.morph.at(now);
        let settled = open.morph.settled(now);
        if settled && open.morph.target == 0.0 && open.lifted {
            // Back to the closed pill: the bar takes it over, then this surface goes.
            open.lifted = false;
            self.clock.changed = true;
            self.redraw();
            self.panel.open = None;
            self.panel.held = None;
            self.tick();
            return;
        }
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let s = open.scale as f32;
            let scale = open.scale as i32;
            let (w, h) = (open.size.0 * scale, open.size.1 * scale);
            let rect = lerp(open.closed, open.open, p);
            let t = p.clamp(0.0, 1.0);
            let radius = (geo.radius as f32 + (22.0 * open.zoom - geo.radius as f32) * t).min(rect[3] / 2.0);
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
            Glass { size, rect: inner, radius, reach, drop: geo.drop as f32, zoom: geo.zoom }.paint_into(&look, open.scale, canvas, (w, h), origin, true);

            // The time slides from the pill to the header; the date fades out on the way.
            let mut under_clock = 0;
            if let Some(mut target) = PixmapMut::from_bytes(canvas, w as u32, h as u32) {
                let [px, py, pw, ph] = open.closed;
                let (regular, bold) = &open.fonts;
                let [time, date] = &lines;
                let fade = 1.0 - (p * 4.0).clamp(0.0, 1.0);
                if fade > 0.0 {
                    let size = 10.5 * geo.zoom * s;
                    let left = (px + pw / 2.0) * s - regular.width(date, size) / 2.0;
                    regular.draw(&mut target, date, left.round(), (py + ph * 0.71) * s, size, [1.0, 1.0, 1.0, 0.62 * fade]);
                }
                let (right, middle, large) = open.home.clock_spot();
                let size = (13.5 * geo.zoom + (large - 13.5 * geo.zoom) * t) * s;
                let width = bold.width(time, size);
                let from = ((px + pw / 2.0) * s - width / 2.0, (py + ph * 0.35) * s);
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
            let [ox, oy, _, oh] = open.open.map(|v| (v * s).round() as i32);
            let clip = {
                // Never under the clock while it is on its way up.
                let top = y.max(oy).max(if t < 0.99 { under_clock } else { 0 });
                [x + scale, top + scale, rw - scale * 2, (y + rh).min(oy + oh) - top - scale * 2]
            };
            // In late on the way up, out early on the way back.
            let shown = if open.morph.target > 0.0 { (p - 0.35) / 0.65 } else { (p - 0.6) / 0.4 };
            if let Some(content) = &open.content {
                blend(canvas, (w, h), content, (ox, oy - (open.scroll * s).round() as i32), clip, shown);
            }

            let surface = open.layer.wl_surface();
            let shape = (rect.map(|v| v.round() as i32), radius.round() as i32, blur);
            if open.region != Some(shape) {
                open.region = Some(shape);
                let region = Region::new(&self.compositor)?;
                for [x, y, w, h] in draw::rounded_rows(shape.0, shape.1) {
                    region.add(x, y, w, h);
                }
                surface.set_input_region(Some(region.wl_region()));
                if let Some(effect) = &open.effect {
                    effect.set_blur_region(blur.then(|| region.wl_region()));
                }
            }
            surface.set_buffer_scale(scale);
            // What the last frame covered and what this one does.
            let [x, y, w, h] = union(open.drawn, bounds);
            surface.damage_buffer(x, y, w, h);
            open.drawn = bounds;
            if !settled {
                surface.frame(&self.qh, FrameCallbackData(surface.clone()));
                open.frame_pending = true;
            }
            open.buffers[i].0.attach_to(surface)?;
            open.layer.commit();
            Ok(())
        })();
        if let Err(e) = result {
            eprintln!("smooth-linux: cannot draw the panel: {e}");
            self.panel.open = None;
            self.clock.changed = true;
            self.redraw();
        }
    }

    /// Lay the content out again and show it.
    fn panel_refresh(&mut self) {
        let accent = self.theme.accent;
        let ticks = milliseconds();
        let now = clock::local(clock::unix());
        let timer = self.panel.timer;
        let Some(open) = &mut self.panel.open else { return };
        let before = open.under();
        let clock_width = open.fonts.1.width(&self.clock.lines[0], open.home.clock_spot().2);
        open.home.build(&World { now, player: open.media.as_ref().and_then(|m| m.player.as_ref()), timer: timer.as_ref(), ticks, accent, clock_width });
        open.paint(accent);
        if let Some(pointer) = open.pointer.filter(|_| open.morph.settled(Instant::now())) {
            let after = open.under();
            open.guard.shifted(pointer, before, after, Instant::now());
        }
        self.panel_draw();
    }

    /// Run the countdown and the seconds of what is shown.
    pub(crate) fn panel_tick(&mut self) {
        let ticks = milliseconds();
        if self.panel.timer.is_some_and(|t| t.done(ticks)) {
            self.panel.timer = None;
            media::notify("Timer done", "Your smooth-linux timer has finished.");
        }
        let visible = !self.clock_hidden() || self.panel.open.is_some();
        let timer = self.panel.timer;
        // Hidden, only its end matters.
        let at = timer.filter(|t| t.running()).and_then(|t| if visible { t.next_change(ticks) } else { Some(ticks + t.left(ticks)) });
        self.panel.set_alarm(at);
        let running = timer.map(|t| format!("Timer {}", t.shown(ticks)));
        let mut redraw = false;
        if visible && self.clock.update(running) {
            redraw = true;
        }
        if redraw && !self.panel.lifted() {
            self.redraw();
        }
        let Some(open) = &mut self.panel.open else { return };
        let player = open.media.as_ref().and_then(|m| m.player.as_ref());
        let stamp = (clock::local(clock::unix()).minutes, timer.map_or(String::new(), |t| t.shown(ticks)), player.map_or(0, |p| p.position() / 1_000_000));
        // Painting the content takes a few frames' worth of time, so not while the shape moves.
        redraw = stamp != open.stamp && open.morph.settled(Instant::now());
        if redraw {
            open.stamp = stamp;
        }
        if redraw {
            self.panel_refresh();
        }
    }

    /// Key repeat, and what arrived on the descriptors.
    pub(crate) fn panel_wake(&mut self, readable: bool) {
        if readable {
            let mut count = [0_u8; 8];
            if rustix::io::read(&self.panel.alarm, &mut count).is_ok() {
                self.panel.alarm_at = None;
            }
            if self.panel.open.as_mut().and_then(|o| o.media.as_mut()).is_some_and(Media::dispatch) {
                self.panel_refresh();
            }
            if let Some(open) = &mut self.panel.open {
                open.media.take_if(|m| !m.connected());
            }
        }
        let now = Instant::now();
        if self.panel.open.as_mut().is_some_and(|o| o.home.expire(now)) {
            self.panel_refresh();
        }
        if let Some((_, interval)) = self.panel.repeat
            && self.panel.held.as_ref().is_some_and(|h| now >= h.1)
            && let Some((event, _)) = self.panel.held.take()
        {
            self.panel.held = Some((event.clone(), now + interval));
            self.panel_type(&event);
        }
    }

    fn effect(&mut self, effect: Option<Effect>) {
        match effect {
            Some(Effect::Close) => return self.panel_close(),
            Some(Effect::Media(command)) => {
                if let Some(media) = self.panel.open.as_mut().and_then(|o| o.media.as_mut()) {
                    media.send(command);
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
            Some(Effect::Paste) => {
                if let Some(text) = self.clipboard()
                    && let Some(open) = &mut self.panel.open
                {
                    open.home.paste(&text);
                }
            }
            None => {}
        }
        self.panel_tick();
        self.panel_refresh();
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
        let Some(open) = self.panel.open.as_mut().filter(|o| o.morph.target > 0.0) else { return };
        let effect = open.home.key(key, modifiers.shift);
        self.effect(effect);
        // Keep what has the focus in view.
        let Some(open) = &mut self.panel.open else { return };
        if let Some([_, y, _, h]) = open.home.focused() {
            let view = open.open[3];
            let scroll = open.scroll.min(y - 8.0).max(y + h + 8.0 - view).clamp(0.0, (open.home.height - view).max(0.0));
            if scroll != open.scroll {
                open.scroll = scroll;
                self.panel_draw();
            }
        }
    }

    pub(crate) fn panel_pointer(&mut self, conn: &Connection, event: &PointerEvent) {
        let Some(open) = &mut self.panel.open else { return };
        let (x, y) = (event.position.0 as f32, event.position.1 as f32);
        // While it grows or shrinks, a click where the pill was turns it round.
        let [px, py, pw, ph] = open.closed;
        if matches!(event.kind, PointerEventKind::Press { button: BTN_LEFT, .. }) && !open.morph.settled(Instant::now()) && (px..px + pw).contains(&x) && (py..py + ph).contains(&y) {
            open.pressed = None;
            return self.toggle_panel();
        }
        let [ox, oy, w, h] = open.open;
        let inside = open.morph.target > 0.0 && (ox..ox + w).contains(&x) && (oy..oy + h).contains(&y);
        let (cx, cy) = (x - ox, y - oy + open.scroll);
        let hit = open.home.hit(cx, cy).filter(|_| inside && !matches!(event.kind, PointerEventKind::Leave { .. }));
        let mut effect = None;
        let mut dirty = false;
        open.pointer = (!matches!(event.kind, PointerEventKind::Leave { .. })).then_some((x, y));
        match event.kind {
            PointerEventKind::Press { button: BTN_LEFT, serial, .. } => {
                self.panel.serial = serial;
                let blocked = open.guard.blocks((x, y), Instant::now());
                open.pressed = hit.map(|h| h.0).filter(|_| !blocked);
            }
            PointerEventKind::Release { button: BTN_LEFT, serial, .. } => {
                self.panel.serial = serial;
                if let Some((id, rect)) = hit.filter(|h| open.pressed == Some(h.0)) {
                    effect = Some(open.home.click(id, cx, rect, Some(&open.fonts.0)));
                    dirty = true;
                }
                open.pressed = None;
            }
            PointerEventKind::Axis { vertical, .. } => {
                if let Some(moved) = open.home.wheel(cx, cy, vertical.absolute as f32).filter(|_| inside) {
                    if moved {
                        self.panel_refresh();
                    }
                    return;
                }
                let room = (open.home.height - h).max(0.0);
                let scroll = (open.scroll + vertical.absolute as f32 * 2.0).clamp(0.0, room);
                if scroll != open.scroll {
                    open.scroll = scroll;
                    return self.panel_draw();
                }
            }
            PointerEventKind::Enter { .. } => self.cursor = None,
            _ => {}
        }
        let hover = hit.map(|h| h.0);
        dirty |= open.home.hover != hover;
        open.home.hover = hover;
        if !matches!(event.kind, PointerEventKind::Leave { .. }) {
            let icon = match hover {
                Some(Id::Duration | Id::TodoField | Id::EventField) => CursorIcon::Text,
                Some(_) => CursorIcon::Pointer,
                None => CursorIcon::Default,
            };
            self.set_cursor(conn, icon);
        }
        match effect {
            Some(effect) => self.effect(effect),
            None if dirty => self.panel_refresh(),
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
    fn under(&self) -> Option<(Id, [f32; 4])> {
        let (x, y) = self.pointer?;
        let [ox, oy, ..] = self.open;
        let top = oy - self.scroll;
        self.home.hit(x - ox, y - top).map(|(id, [rx, ry, w, h])| (id, [rx + ox, ry + top, w, h]))
    }

    /// Paint the content for the elements built last, and size the panel to it.
    fn paint(&mut self, accent: [f32; 3]) {
        let side = (84.0 * self.zoom * self.scale as f32).round() as u32;
        let url = self.media.as_ref().and_then(|m| m.player.as_ref()).map_or("", |p| &p.art_url);
        if url != self.art.0 {
            self.art = (url.to_string(), media::art(url, side));
        }
        self.content = self.home.paint(&self.fonts.0, &self.fonts.1, self.art.1.as_ref(), accent, self.scale);
        if let Some(content) = &mut self.content {
            swap_red_blue(content.data_mut());
        }
        let height = self.home.height.min(self.max_height).floor();
        // The pill's edge nearest the screen's stays where it is.
        let y = if self.top { self.closed[1] } else { self.closed[1] + self.closed[3] - height };
        (self.open[1], self.open[3]) = (y, height);
        self.scroll = self.scroll.clamp(0.0, (self.home.height - height).max(0.0));
    }
}

impl KeyboardHandler for Pill {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, serial: u32, _: &[u32], _: &[Keysym]) {
        self.panel.serial = serial;
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, surface: &wl_surface::WlSurface, _: u32) {
        self.panel.held = None;
        // The focus went elsewhere: a click outside.
        if self.panel.owns(surface) {
            self.panel_close();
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
    use super::{clear_outside, clip_to, union};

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
}

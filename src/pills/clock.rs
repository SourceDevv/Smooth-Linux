//! The time pill: local time, one timer per minute, and what the closed capsule shows.
use crate::date::{self, Date, MONTHS, WEEKDAYS};
use crate::paint::draw::{self, Look, Panel};
use crate::paint::text::Font;
use crate::paint::ui::{self, Icon, draw_icon, white};
use resvg::tiny_skia::Pixmap;
use rustix::time::{Itimerspec, TimerfdClockId, TimerfdFlags, TimerfdTimerFlags, Timespec, timerfd_create, timerfd_settime};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::time::{SystemTime, UNIX_EPOCH};

/// Sizes at zoom 1.
pub(crate) const TIME: f32 = ui::HEAD;
pub(crate) const DATE: f32 = ui::TEXT;
const PAD: f32 = 12.0;
/// What the moon and the badge add to the capsule, their middles from its ends and the badge's.
const MOON: f32 = 30.0;
const BADGE: f32 = 34.0;
const MOON_AT: f32 = 26.0;
const BADGE_AT: f32 = 27.0;
const BADGE_SIZE: f32 = 22.0;

/// What the capsule shows of the notifications.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Marks {
    pub missed: usize,
    /// Do not disturb.
    pub quiet: bool,
}

impl Marks {
    /// How much wider the capsule is for them, at zoom 1.
    pub fn extra(self) -> f32 {
        f32::from(u8::from(self.quiet)) * MOON + if self.missed > 0 { BADGE } else { 0.0 }
    }

    fn badge(self) -> Option<String> {
        (self.missed > 0).then(|| if self.missed > 9 { "9+".into() } else { self.missed.to_string() })
    }

    /// The part of the capsule at `rect` that the time and date are centred in.
    pub fn room(self, [x, y, w, h]: [f32; 4], zoom: f32) -> [f32; 4] {
        let left = if self.quiet { MOON * zoom } else { 0.0 };
        [x + left, y, w - self.extra() * zoom, h]
    }

    /// The moon at the left of the capsule at `rect`, the count at its right.
    #[allow(clippy::too_many_arguments)]
    pub fn paint(self, out: &mut Pixmap, [x, y, w, h]: [f32; 4], zoom: f32, scale: u32, accent: [f32; 3], bold: &Font, alpha: f32) {
        let s = scale as f32;
        let middle = (y + h / 2.0) * s;
        if self.quiet {
            draw_icon(out, Icon::Moon, (x + MOON_AT * zoom) * s, middle, 18.0 * zoom * s, white(0.85 * alpha));
        }
        if let Some(count) = self.badge() {
            let (cx, size) = ((x + w - BADGE_AT * zoom) * s, BADGE_SIZE * zoom * s);
            draw::fill(&mut out.as_mut(), [cx - size / 2.0, middle - size / 2.0, size, size], size / 2.0, [accent[0], accent[1], accent[2], alpha]);
            let text = ui::TEXT * zoom * s;
            bold.draw(&mut out.as_mut(), &count, (cx - bold.width(&count, text) / 2.0).round(), middle, text, white(0.97 * alpha));
        }
    }
}

/// Seconds since 1970 by the system clock.
pub fn unix() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_secs() as i64)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Now {
    pub date: Date,
    /// Minutes after midnight.
    pub minutes: u32,
}

/// The date and time on the user's clock, in the zone set right now.
pub fn local(unix: i64) -> Now {
    let time = unix as libc::time_t;
    // SAFETY: `tm` is plain data that localtime_r fills; both pointers are valid for the call.
    let tm = unsafe {
        // Rereads /etc/localtime if the zone was changed.
        libc::tzset();
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&time, &mut tm);
        tm
    };
    Now { date: Date::new(tm.tm_year + 1900, tm.tm_mon as u8 + 1, tm.tm_mday as u8), minutes: (tm.tm_hour * 60 + tm.tm_min) as u32 }
}

/// Wakes the loop at the start of each minute. A timer on the wall clock, so it also goes off at
/// once after a suspend or when the clock is set.
pub struct Ticker {
    fd: OwnedFd,
    at: Option<i64>,
}

impl Ticker {
    pub fn new() -> std::io::Result<Ticker> {
        let fd = timerfd_create(TimerfdClockId::Realtime, TimerfdFlags::NONBLOCK | TimerfdFlags::CLOEXEC)?;
        Ok(Ticker { fd, at: None })
    }

    pub fn fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }

    /// Sleep until the next minute, or not at all while nothing shows the time.
    pub fn set(&mut self, on: bool) {
        let at = on.then(|| (unix() / 60 + 1) * 60);
        if at == self.at {
            return;
        }
        self.at = at;
        let zero = Timespec { tv_sec: 0, tv_nsec: 0 };
        let value = Itimerspec { it_interval: zero, it_value: Timespec { tv_sec: at.unwrap_or(0), tv_nsec: 0 } };
        let flags = TimerfdTimerFlags::ABSTIME | TimerfdTimerFlags::CANCEL_ON_SET;
        if let Err(e) = timerfd_settime(&self.fd, flags, &value) {
            eprintln!("smooth-linux: the clock will not update: {e}");
        }
    }

    /// Empty the timer after it woke the loop. A clock that was set reads as an error, and also
    /// means the timer has to be set again.
    pub fn drain(&mut self) {
        let mut count = [0_u8; 8];
        if rustix::io::read(&self.fd, &mut count) != Err(rustix::io::Errno::AGAIN) {
            self.at = None;
        }
    }
}

/// The two lines of the closed capsule.
pub fn lines(now: Now, running: Option<String>) -> [String; 2] {
    [date::clock(now.minutes), running.unwrap_or_else(|| now.date.long())]
}

/// Width of the capsule at zoom 1: room for the widest time and date, so it never twitches.
pub fn width(regular: &Font, bold: &Font) -> f32 {
    let widest = |font: &Font, size: f32, words: &[&'static str]| {
        words.iter().copied().max_by(|a, b| font.width(a, size).total_cmp(&font.width(b, size))).unwrap_or_default()
    };
    let date = format!("{} - {} 00 - 0000", widest(regular, DATE, &WEEKDAYS), widest(regular, DATE, &MONTHS));
    let time = ["10:00 A.M.", "12:00 P.M."].map(|t| bold.width(t, TIME));
    regular.width(&date, DATE).max(time[0]).max(time[1]) + PAD * 2.0
}

/// The capsule with its shadow, in RGBA, on a surface `reach` wider all round; `rect` is the
/// capsule in logical pixels inside it.
#[allow(clippy::too_many_arguments)]
pub fn face(look: &Look, panel: &Panel, scale: u32, lines: &[String; 2], regular: &Font, bold: &Font, marks: Marks, accent: [f32; 3]) -> Option<Pixmap> {
    let mut out = panel.paint(look, scale)?;
    text(&mut out, marks.room(panel.rect, panel.zoom), panel.zoom, scale, lines, regular, bold, 1.0);
    marks.paint(&mut out, panel.rect, panel.zoom, scale, accent, bold, 1.0);
    Some(out)
}

/// The middle of each line, in `rect`'s units, for a capsule at `y` of height `h`: the lines keep
/// together in one as tall as the bar.
pub fn middles(y: f32, h: f32, zoom: f32) -> [f32; 2] {
    [0.35, 0.71].map(|at| y + h / 2.0 + (at - 0.5) * 40.0 * zoom)
}

/// The two lines, centred in `rect` of logical pixels.
#[allow(clippy::too_many_arguments)]
pub fn text(out: &mut Pixmap, [x, y, w, h]: [f32; 4], zoom: f32, scale: u32, lines: &[String; 2], regular: &Font, bold: &Font, alpha: f32) {
    let s = scale as f32;
    let target = &mut out.as_mut();
    let [time, date] = middles(y, h, zoom);
    for (line, font, size, middle, ink) in [(&lines[0], bold, TIME, time, 0.97), (&lines[1], regular, DATE, date, 0.62)] {
        let size = size * zoom * s;
        let left = (x + w / 2.0) * s - font.width(line, size) / 2.0;
        font.draw(target, line, left.round(), middle * s, size, [1.0, 1.0, 1.0, ink * alpha]);
    }
}

/// The capsule's [`Panel`] on its own surface: `width` by `height` with the bar's shadow.
pub fn capsule(geo: &draw::Geometry, width: i32) -> Panel {
    let (reach, drop) = (geo.reach, geo.drop);
    Panel {
        size: (width + reach * 2, reach - drop + geo.height + geo.below()),
        rect: [reach as f32, (reach - drop) as f32, width as f32, geo.height as f32],
        radius: geo.radius as f32,
        reach: reach as f32,
        drop: drop as f32,
        zoom: geo.zoom,
    }
}

/// What the closed time pill shows, painted only when it changes. No font is kept.
pub struct Closed {
    regular: Option<(String, u32)>,
    bold: Option<(String, u32)>,
    /// Width of the capsule at zoom 1, the marks included; 0 without a font.
    pub width: f32,
    /// That of the time and date alone.
    plain: f32,
    pub marks: Marks,
    pub ticker: Ticker,
    pub lines: [String; 2],
    /// Painted again since it was last put on screen.
    pub changed: bool,
    face: Option<(FaceKey, Pixmap)>,
}

type FaceKey = (draw::Geometry, Look, u32, [String; 2], Marks, [f32; 3]);

impl Closed {
    pub fn new(family: &str) -> std::io::Result<Closed> {
        let regular = Font::locate(family);
        let bold = Font::locate(&format!("{family}:semibold"));
        let fonts = open(&regular).zip(open(&bold));
        let width = fonts.map_or(0.0, |(r, b)| width(&r, &b));
        Ok(Closed { regular, bold, width, plain: width, marks: Marks::default(), ticker: Ticker::new()?, lines: Default::default(), changed: false, face: None })
    }

    pub fn fonts(&self) -> Option<(Font, Font)> {
        open(&self.regular).zip(open(&self.bold))
    }

    /// Show these; true when that is another thing than before.
    pub fn mark(&mut self, marks: Marks) -> bool {
        let changed = marks != self.marks && self.plain > 0.0;
        if changed {
            (self.marks, self.changed) = (marks, true);
            self.width = self.plain + marks.extra();
        }
        changed
    }

    /// Take the time of now; true when the text is another one.
    pub fn update(&mut self, running: Option<String>) -> bool {
        let lines = lines(local(unix()), running);
        let changed = lines != self.lines;
        self.lines = lines;
        self.changed |= changed;
        changed
    }

    /// The capsule painted for these, its red and blue already as `wl_shm` wants them.
    pub fn face(&mut self, geo: draw::Geometry, look: Look, scale: u32, accent: [f32; 3]) -> Option<&Pixmap> {
        // Only the sizes matter, not how wide the bar is.
        let sizes = draw::Geometry { apps: 0, pins: 0, room: 0, extra: 0, ..geo };
        let key = (sizes, look, scale, self.lines.clone(), self.marks, accent);
        if self.face.as_ref().is_none_or(|(k, _)| *k != key) {
            let (regular, bold) = self.fonts()?;
            let mut pixels = face(&look, &capsule(&geo, geo.clock_width()), scale, &self.lines, &regular, &bold, self.marks, accent)?;
            crate::swap_red_blue(pixels.data_mut());
            self.face = Some((key, pixels));
        }
        self.face.as_ref().map(|(_, p)| p)
    }
}

fn open(at: &Option<(String, u32)>) -> Option<Font> {
    at.as_ref().and_then(|(file, index)| Font::open(file, *index))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_widen_the_capsule_and_the_text_keeps_the_middle_of_the_rest() {
        let of = |missed, quiet| Marks { missed, quiet };
        let wide = |m: Marks| 214.0 + m.extra();
        assert_eq!([of(0, false), of(3, false), of(0, true)].map(wide), [214.0, 248.0, 244.0]);
        for marks in [of(0, false), of(3, false), of(0, true), of(3, true)] {
            let [x, _, w, _] = marks.room([10.0, 0.0, wide(marks), 40.0], 1.0);
            assert_eq!((x, w), (10.0 + if marks.quiet { 30.0 } else { 0.0 }, 214.0));
        }
        assert_eq!([0, 1, 9, 10, 250].map(|n| of(n, false).badge()), [None, Some("1".into()), Some("9".into()), Some("9+".into()), Some("9+".into())]);
    }

    #[test]
    fn local_time_is_a_real_date_and_minute() {
        let now = local(1_798_476_000);
        assert_eq!((now.date.y, now.date.m), (2026, 12));
        assert!(now.minutes < 24 * 60);
    }
}

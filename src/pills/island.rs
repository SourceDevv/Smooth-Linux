//! The island: a pill that is only there while it has something to show, a timer before a file
//! job before the media player.
use crate::config::{Config, Key};
use crate::paint::draw::{self, Look};
use crate::paint::ease::Eases;
use crate::services::media::{self, Command, Song};
use crate::notify::notices::{self, Notice};
use crate::pills::place::{Align, ISLAND};
use crate::panels::preview::ellipsize;
use crate::services::system::clean;
use crate::paint::text::Font;
use crate::pills::timer::Timer;
use crate::paint::ui::{self, Icon};
use crate::{Pill, pills::clock, pills::meters, panels::panel, swap_red_blue};
use resvg::tiny_skia::{FillRule, FilterQuality, Paint, PathBuilder, Pattern, Pixmap, PixmapMut, SpreadMode, Transform};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A paused player goes after this long.
const PAUSED: Duration = Duration::from_secs(300);
/// Songs changing report nothing for a moment: media stays this long after it has gone.
const GRACE: Duration = Duration::from_secs(1);
const GROW: Duration = Duration::from_millis(220);
/// No more than 15 frames a second for the wave.
const WAVE: Duration = Duration::from_millis(67);
/// The wave's bars at zoom 1: how wide, how far apart they start, the most they are high, and how
/// far from the pill's right end the first one is.
const BAR_WIDE: f32 = 3.0;
const BAR_STEP: f32 = 5.75;
const BAR_HIGH: f32 = 18.0;
const WAVE_FROM_END: f32 = 16.0 + 26.0;
/// Sizes at zoom 1, as the pill is 40 high: the dot it grows from, the width in Reorganize, the
/// cover, the title's least and most, the room for a media key and for the timer's button.
const DOT: f32 = 40.0;
const TYPICAL: f32 = 220.0;
const COVER: f32 = 30.0;
const TITLE: (f32, f32) = (60.0, 210.0);
const KEY: f32 = 22.0;
/// The least title worth showing beside the media keys, and where the cover ends.
const BESIDE_KEYS: f32 = 84.0;
const COVER_END: f32 = 8.0 + COVER;
const BUTTON: f32 = 26.0;
const BARS: usize = 5;

#[derive(Clone, PartialEq, Debug)]
pub enum Show {
    Timer { time: String, left: u8, running: bool },
    Job { title: String, percent: Option<u8>, icon: Option<Arc<Pixmap>> },
    /// `can`: previous, play or pause, next. `at`: seconds gone and in all.
    Media { title: String, artist: String, art: Option<Arc<Pixmap>>, playing: bool, can: [bool; 3], at: Option<(i64, i64)> },
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Part {
    Previous,
    Toggle,
    Next,
    Rest,
}

/// Whether the island is where the timer shows, so the time pill keeps to the time.
pub fn takes_timer(config: &Config) -> bool {
    config.on(Key::Island) && config.on(Key::IslandTimer)
}

/// What there is to show, the most pressing first. `ticks` is the timer's clock.
pub fn choose(config: &Config, timer: Option<Timer>, ticks: u64, jobs: &[Arc<Notice>], song: Option<&Song>, now: Instant) -> Option<Show> {
    if !config.on(Key::Island) {
        return None;
    }
    if let Some(timer) = timer.filter(|_| config.on(Key::IslandTimer)) {
        return Some(Show::Timer { time: timer.shown(ticks), left: timer.percent_left(ticks), running: timer.running() });
    }
    // Newest first.
    let job = jobs.iter().find(|n| n.progress.as_ref().is_some_and(|p| !p.paused));
    if let Some(job) = job.filter(|_| config.on(Key::IslandJobs)) {
        let title = clean(if job.title.is_empty() { &job.app } else { &job.title }, 200);
        return Some(Show::Job { title, percent: job.progress.as_ref().and_then(|p| p.percent), icon: job.icon.clone() });
    }
    let song = song.filter(|_| config.on(Key::IslandMedia))?;
    let player = &song.player;
    let lately = player.paused && song.paused.is_some_and(|since| now.duration_since(since) < PAUSED);
    if !(player.playing || lately) || (player.title.is_empty() && player.artist.is_empty()) {
        return None;
    }
    let at = (player.length > 0).then(|| (player.position() / 1_000_000, (player.length / 1_000_000).max(1)));
    Some(Show::Media { title: player.title.clone(), artist: player.artist.clone(), art: song.art.clone(), playing: player.playing, can: [player.can_previous, player.can_toggle, player.can_next], at })
}

/// The width of a title, however long it is.
fn title_width(width: f32) -> f32 {
    (width + 2.0).clamp(TITLE.0, TITLE.1)
}

/// The width of the time, the same whatever its digits are.
fn time_width(bold: &Font, time: &str) -> f32 {
    bold.width(&time.replace(|c: char| c.is_ascii_digit(), "8"), ui::HEAD)
}

fn label_width(regular: &Font) -> f32 {
    regular.width("Paused", ui::TEXT).max(regular.width("Timer", ui::TEXT))
}

/// The pill's width at zoom 1.
fn measure(show: &Show, regular: &Font, bold: &Font) -> f32 {
    match show {
        Show::Timer { time, .. } => 10.0 + 28.0 + 10.0 + time_width(bold, time) + 8.0 + label_width(regular) + 10.0 + BUTTON + 8.0,
        Show::Job { title, .. } => 10.0 + 24.0 + 10.0 + title_width(bold.width(title, ui::HEAD)) + 10.0 + regular.width("100%", ui::TEXT) + 8.0 + 20.0 + 10.0,
        Show::Media { title, artist, .. } => 8.0 + COVER + 10.0 + title_width(bold.width(title, ui::HEAD).max(regular.width(artist, ui::TEXT))) + 14.0 + 26.0 + 16.0,
    }
}

/// Where the first media key starts in a pill `width` wide, how far apart they are, and the room
/// left for the title; none when it has to go, and the keys take everything right of the cover.
fn keys(width: f32) -> (f32, f32, Option<f32>) {
    let title = width - (COVER_END + 10.0) - 10.0 - KEY * 3.0 - 12.0;
    if title >= BESIDE_KEYS {
        return (width - 12.0 - KEY * 3.0, KEY, Some(title));
    }
    let room = width - COVER_END;
    let step = ((room - 8.0) / 3.0).clamp(KEY, KEY + 10.0);
    (COVER_END + (room - 3.0 * step) / 2.0, step, None)
}

/// What is at `x` of a pill `width` wide that shows `show`, at zoom 1.
fn part(show: &Show, x: f32, width: f32) -> Part {
    match show {
        Show::Timer { .. } if (width - 8.0 - BUTTON..width - 8.0).contains(&x) => Part::Toggle,
        Show::Media { .. } => {
            let (from, step, _) = keys(width);
            let i = (x - from) / step;
            if (0.0..3.0).contains(&i) { [Part::Previous, Part::Toggle, Part::Next][i as usize] } else { Part::Rest }
        }
        _ => Part::Rest,
    }
}

/// How far from the left something `inner` wide is in `outer`, held to the pill's side.
fn held(align: Align, outer: f32, inner: f32) -> f32 {
    match align {
        Align::Left => 0.0,
        Align::Center => (outer - inner) / 2.0,
        Align::Right => outer - inner,
    }
}

type FaceKey = (draw::Geometry, Look, u32, Option<Show>, Option<Part>, Option<Part>, u32, [u32; 3]);

pub struct Island {
    fonts: Option<(Font, Font)>,
    /// What is drawn; kept while it shrinks away.
    pub show: Option<Show>,
    /// The width it is going to, 0 to leave, and the room it takes meanwhile.
    to: f32,
    room: f32,
    eases: Eases<()>,
    ends: Option<Instant>,
    gone: Option<Instant>,
    /// When a paused player is to go.
    expires: Option<Instant>,
    next_second: Option<Instant>,
    wave_at: Instant,
    phase: u32,
    /// Whether the wave is in motion.
    pub waving: bool,
    pub hover: Option<Part>,
    pub pressed: Option<Part>,
    /// Reorganize is opening or open: it is there to be placed.
    pub placing: bool,
    face: Option<(FaceKey, Pixmap)>,
    pub changed: bool,
}

impl Island {
    pub fn new(fonts: Option<(Font, Font)>) -> Island {
        Island { fonts, show: None, to: 0.0, room: 0.0, eases: Eases::new(), ends: None, gone: None, expires: None, next_second: None, wave_at: Instant::now(), phase: 0, waving: false, hover: None, pressed: None, placing: false, face: None, changed: false }
    }

    /// Width of the pill's place at zoom 1; 0 when there is none, as without a font.
    pub fn width(&self) -> f32 {
        if self.placing { TYPICAL } else { self.room }
    }

    pub fn animating(&self) -> bool {
        self.ends.is_some_and(|at| Instant::now() < at)
    }

    fn goal(&self) -> f32 {
        if self.to == 0.0 { DOT } else { self.to }
    }

    /// The width drawn now.
    fn drawn(&self) -> f32 {
        self.eases.tick(Instant::now());
        self.eases.from((), DOT, self.goal(), GROW)
    }

    /// Media that has just gone is waited for.
    fn wait(&mut self, wanted: Option<Show>, now: Instant) -> Option<Show> {
        let waits = wanted.is_none() && self.to > 0.0 && matches!(self.show, Some(Show::Media { .. }));
        if waits && now < *self.gone.get_or_insert(now) + GRACE {
            return self.show.clone();
        }
        self.gone = None;
        wanted
    }

    /// Take what there is to show; whether it looks different, and whether its room changed.
    fn update(&mut self, wanted: Option<Show>, now: Instant, animate: bool) -> (bool, bool) {
        let wanted = self.wait(wanted, now);
        // Under the pointer media keeps its width, or the keys would run away with the next song.
        let media = |show: &Option<Show>| matches!(show, Some(Show::Media { .. }));
        let keep = self.hover.is_some() && self.to > 0.0 && media(&self.show) && media(&wanted);
        let to = match (&wanted, &self.fonts) {
            _ if keep => self.to,
            (Some(show), Some((regular, bold))) => measure(show, regular, bold).ceil(),
            _ => 0.0,
        };
        let (before, room) = (self.show.clone(), self.room);
        self.eases.animate = animate;
        self.eases.tick(now);
        if to > 0.0 {
            self.show = wanted;
        }
        if to != self.to {
            if self.room == 0.0 {
                self.eases.set((), DOT);
            }
            self.to = to;
            let current = self.eases.from((), DOT, self.goal(), GROW);
            self.room = current.max(self.goal()).ceil();
            self.ends = animate.then(|| now + GROW);
        }
        // The last frame of the movement is drawn when it ends.
        let ended = self.ends.is_some_and(|at| now >= at);
        if self.ends.is_none_or(|at| now >= at) {
            self.ends = None;
            self.room = self.to;
            if self.to == 0.0 {
                (self.show, self.hover, self.pressed) = (None, None, None);
            }
        }
        let resized = self.room != room;
        (ended || resized || self.show != before, resized)
    }

    /// Move the wave on when it is time; `busy` while the last frame has not been shown.
    fn wave(&mut self, now: Instant, may: bool, busy: bool) -> bool {
        self.waving = may && self.has_wave();
        if !self.waving || busy || now < self.wave_at {
            return false;
        }
        self.wave_at = now + WAVE;
        self.phase = self.phase.wrapping_add(1);
        true
    }

    fn deadline(&self, busy: bool) -> Option<Instant> {
        let wave = (self.waving && !busy).then_some(self.wave_at);
        [self.ends, self.gone.map(|at| at + GRACE), self.expires, self.next_second, wave].into_iter().flatten().min()
    }

    /// Whether the wave is on the pill. It is left out of the pill's picture and drawn over the
    /// finished pixels, so that a step of it costs little.
    pub fn has_wave(&self) -> bool {
        !self.placing && self.hover.is_none() && matches!(self.show, Some(Show::Media { playing: true, .. }))
    }

    /// Draw the bars into `canvas`, `size` pixels in `wl_shm`'s order, `dy` rows down, for the pill
    /// in the place `rect`. Returns the part that holds them, whatever their heights.
    #[allow(clippy::too_many_arguments)]
    pub fn paint_wave(&self, canvas: &mut [u8], (w, h): (i32, i32), rect: [i32; 4], (align, zoom): (Align, f32), scale: u32, dy: i32, [r, g, b]: [f32; 3]) -> Option<[i32; 4]> {
        if !self.has_wave() {
            return None;
        }
        let mut target = PixmapMut::from_bytes(canvas, w as u32, h as u32)?;
        let s = scale as f32;
        let [left, top, drawn, height] = self.span(rect, align);
        let width = rect[2] as f32;
        let full = if self.room > 0.0 { (width * self.to.max(DOT) / self.room).min(width) } else { width };
        let z = zoom * s;
        let from = (left as f32 + held(align, drawn as f32, full) + full) * s - WAVE_FROM_END * z;
        let middle = top as f32 * s + (height as f32 * s / 2.0).round() + dy as f32;
        for i in 0..BARS {
            let at = from + i as f32 * BAR_STEP * z;
            // The capsule may still be growing to where the wave goes.
            if at + BAR_WIDE * z <= (left + drawn) as f32 * s {
                let tall = bar(self.phase, i) * z;
                // Red and blue change places in the buffer.
                draw::fill(&mut target, [at, middle - tall / 2.0, BAR_WIDE * z, tall], BAR_WIDE / 2.0 * z, [b, g, r, 0.95]);
            }
        }
        let long = ((BARS - 1) as f32 * BAR_STEP + BAR_WIDE) * z;
        let (x, y) = (from.floor() as i32 - 1, (middle - BAR_HIGH / 2.0 * z).floor() as i32 - 1);
        Some([x, y, long.ceil() as i32 + 3, (BAR_HIGH * z).ceil() as i32 + 3])
    }

    /// The capsule drawn now, in the place `[x, y, w, h]` that the layout gave it.
    pub fn span(&self, [x, y, w, h]: [i32; 4], align: Align) -> [i32; 4] {
        if self.placing || self.room == 0.0 {
            return [x, y, w, h];
        }
        let drawn = ((w as f32 * self.drawn() / self.room).round() as i32).min(w);
        [x + held(align, w as f32, drawn as f32).round() as i32, y, drawn, h]
    }

    /// The pill's glass with its content and shadow, in RGBA, in a place as wide as `geo` gives it.
    pub fn picture(&self, look: &Look, geo: &draw::Geometry, scale: u32, accent: [f32; 3]) -> Option<Pixmap> {
        let (regular, bold) = self.fonts.as_ref()?;
        let width = geo.pill_width(ISLAND);
        let place = clock::capsule(geo, width).size;
        let mut out = Pixmap::new(place.0 as u32 * scale, place.1 as u32 * scale)?;
        let [left, _, drawn, height] = self.span([0, 0, width, geo.height], geo.align);
        if drawn <= 0 {
            return Some(out);
        }
        let panel = clock::capsule(geo, drawn);
        let glass = panel.paint(look, scale)?;
        let s = scale as f32;
        out.draw_pixmap(left * scale as i32, 0, glass.as_ref(), &Default::default(), Transform::identity(), None);
        let mut content = Pixmap::new(drawn as u32 * scale, height as u32 * scale)?;
        let z = geo.zoom * s;
        match &self.show {
            Some(show) if !self.placing => {
                let full = if self.room > 0.0 { width as f32 * self.to.max(DOT) / self.room } else { width as f32 };
                let from = held(geo.align, drawn as f32, full.min(width as f32)) * s;
                self.content(&mut content, show, [from, full.min(width as f32) * s], z, accent, (regular, bold));
            }
            _ => {
                let size = ui::TEXT * z;
                let at = (content.width() as f32 - bold.width("Island", size)) / 2.0;
                let middle = (content.height() as f32 / 2.0).round();
                bold.draw(&mut content.as_mut(), "Island", at.round(), middle, size, [1.0, 1.0, 1.0, 0.7]);
            }
        }
        let at = ((panel.rect[0] as i32 + left) * scale as i32, panel.rect[1] as i32 * scale as i32);
        out.draw_pixmap(at.0, at.1, content.as_ref(), &Default::default(), Transform::identity(), None);
        Some(out)
    }

    /// What it shows, over `out`, whose left edge the pill's content starts `left` px after.
    fn content(&self, out: &mut Pixmap, show: &Show, [left, w]: [f32; 2], z: f32, accent: [f32; 3], (regular, bold): (&Font, &Font)) {
        let h = out.height() as f32;
        let middle = (h / 2.0).round();
        let white = |a: f32| [1.0, 1.0, 1.0, a];
        let x = |units: f32| left + units * z;
        let end = |units: f32| left + w - units * z;
        let text = |out: &mut Pixmap, font: &Font, says: &str, at: f32, middle: f32, size: f32, color: [f32; 4]| {
            font.draw(&mut out.as_mut(), says, at.round(), middle.round(), size * z, color);
        };
        // A round key `size` wide with its middle at `cx`.
        let key = |out: &mut Pixmap, part: Part, icon: Icon, cx: f32, size: f32, can: bool| {
            if can && self.hover == Some(part) {
                let back = white(if self.pressed == Some(part) { 0.18 } else { 0.10 });
                draw::fill(&mut out.as_mut(), [cx - size * z / 2.0, middle - size * z / 2.0, size * z, size * z], size * z / 2.0, back);
            }
            ui::draw_icon(out, icon, cx.round(), middle, (13.0 * z).round(), white(if can { 0.92 } else { 0.3 }));
        };
        match show {
            Show::Timer { time, left: rest, running } => {
                let tint = if *running { accent } else { [0.7; 3] };
                meters::ring(out, (x(24.0).round(), middle), 12.0 * z, 3.0 * z, *rest, tint);
                text(out, bold, time, x(48.0), middle, ui::HEAD, white(0.97));
                let label = if *running { "Timer" } else { "Paused" };
                text(out, regular, label, x(56.0 + time_width(bold, time)), middle, ui::TEXT, white(0.6));
                key(out, Part::Toggle, if *running { Icon::Pause } else { Icon::Play }, end(8.0 + BUTTON / 2.0), BUTTON, true);
            }
            Show::Job { title, percent, icon } => {
                match icon {
                    Some(icon) => cover(out, icon, [x(10.0).round(), (middle - 12.0 * z).round(), (24.0 * z).round()], 5.0 * z),
                    None => ui::draw_icon(out, Icon::File, x(22.0).round(), middle, (18.0 * z).round(), white(0.85)),
                }
                let room = title_width(bold.width(title, ui::HEAD));
                text(out, bold, &ellipsize(bold, title, ui::HEAD, room), x(44.0), middle, ui::HEAD, white(0.97));
                if let Some(percent) = percent {
                    let says = format!("{}%", percent.min(&100));
                    text(out, regular, &says, end(38.0 + regular.width(&says, ui::TEXT)), middle, ui::TEXT, white(0.7));
                }
                meters::ring(out, (end(20.0).round(), middle), 8.5 * z, 3.0 * z, percent.unwrap_or(0).min(100), accent);
            }
            Show::Media { title, artist, art, playing, can, at } => {
                let side = (COVER * z).round();
                let frame = [x(8.0).round(), (middle - side / 2.0).round(), side];
                match art {
                    Some(art) => cover(out, art, frame, 9.0 * z),
                    None => {
                        draw::fill(&mut out.as_mut(), [frame[0], frame[1], side, side], 9.0 * z, white(0.12));
                        ui::draw_icon(out, Icon::Note, frame[0] + side / 2.0, middle, (16.0 * z).round(), white(0.75));
                    }
                }
                // The keys take their room from the title, so the pill keeps its width.
                let pointed = self.hover.map(|_| keys(w / z));
                let room = pointed.map_or(Some(w / z - 48.0 - 56.0), |(.., room)| room);
                if let Some(room) = room {
                    text(out, bold, &ellipsize(bold, title, ui::HEAD, room), x(48.0), middle - 6.5 * z, ui::HEAD, white(0.97));
                    text(out, regular, &ellipsize(regular, artist, ui::TEXT, room), x(48.0), middle + 7.0 * z, ui::TEXT, white(0.6));
                }
                if let Some((from, step, _)) = pointed {
                    let at = |i: f32| x(from + step * (i + 0.5));
                    key(out, Part::Previous, Icon::Previous, at(0.0), KEY, can[0]);
                    key(out, Part::Toggle, if *playing { Icon::Pause } else { Icon::Play }, at(1.0), KEY, can[1]);
                    key(out, Part::Next, Icon::Next, at(2.0), KEY, can[2]);
                }
                if let Some((gone, length)) = at {
                    // Along the bottom, between the rounded ends.
                    let (from, long) = (x(20.0), w - 40.0 * z);
                    let part = (*gone as f32 / *length as f32).clamp(0.0, 1.0);
                    draw::fill(&mut out.as_mut(), [from, h - 4.5 * z, long, 2.0 * z], z, white(0.14));
                    draw::fill(&mut out.as_mut(), [from, h - 4.5 * z, long * part, 2.0 * z], z, [accent[0], accent[1], accent[2], 0.9]);
                }
            }
        }
    }

    /// [`Self::picture`] as it is now, painted only when it changes, its red and blue already as
    /// `wl_shm` wants them; none when there is no pill.
    pub fn face(&mut self, geo: draw::Geometry, look: Look, scale: u32, accent: [f32; 3]) -> Option<&Pixmap> {
        if self.show.is_none() && !self.placing {
            return None;
        }
        let sizes = draw::Geometry { apps: 0, pins: 0, room: 0, extra: 0, ..geo };
        let drawn = self.span([0, 0, geo.pill_width(ISLAND), geo.height], geo.align)[2] as u32;
        let key = (sizes, look, scale, self.show.clone().filter(|_| !self.placing), self.hover, self.pressed, drawn, accent.map(f32::to_bits));
        if self.face.as_ref().is_none_or(|(k, _)| *k != key) {
            let mut pixels = self.picture(&look, &geo, scale, accent)?;
            swap_red_blue(pixels.data_mut());
            self.face = Some((key, pixels));
            self.changed = true;
        }
        self.face.as_ref().map(|(_, p)| p)
    }
}

/// The height of bar `i` of the wave, at zoom 1: gentle and uneven, no real sound.
fn bar(phase: u32, i: usize) -> f32 {
    let at = phase as f32 * (0.32 + 0.09 * i as f32) + i as f32 * 1.9;
    5.0 + (BAR_HIGH - 5.0) * (at.sin() * (at * 0.37).cos()).abs()
}

/// `image` in the square `[x, y, side]` of `out`, with rounded corners.
fn cover(out: &mut Pixmap, image: &Pixmap, [x, y, side]: [f32; 3], r: f32) {
    let mut path = PathBuilder::new();
    let (right, bottom) = (x + side, y + side);
    path.move_to(x + r, y);
    path.line_to(right - r, y);
    path.quad_to(right, y, right, y + r);
    path.line_to(right, bottom - r);
    path.quad_to(right, bottom, right - r, bottom);
    path.line_to(x + r, bottom);
    path.quad_to(x, bottom, x, bottom - r);
    path.line_to(x, y + r);
    path.quad_to(x, y, x + r, y);
    let Some(path) = path.finish() else { return };
    let k = side / image.width() as f32;
    let shader = Pattern::new(image.as_ref(), SpreadMode::Pad, FilterQuality::Bilinear, 1.0, Transform::from_row(k, 0.0, 0.0, k, x, y));
    let paint = Paint { shader, anti_alias: true, ..Default::default() };
    let target: &mut PixmapMut = &mut out.as_mut();
    target.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
}

impl Pill {
    /// Where the capsule is drawn in the place the layout gave the pill.
    pub(crate) fn pill_shape(&self, pill: usize, rect: [i32; 4], align: Align) -> [i32; 4] {
        if pill == ISLAND { self.island.span(rect, align) } else { rect }
    }

    fn island_busy(&self) -> bool {
        if self.in_bar(ISLAND) { self.frame_pending } else { self.frame_waiting(ISLAND) }
    }

    /// Follow what there is to show, and draw what is new.
    pub(crate) fn island_tick(&mut self) {
        let now = Instant::now();
        if self.island.placing && self.organize.is_none() {
            self.island.placing = false;
            self.refit();
            self.redraw();
        }
        let timer = self.panel.timer;
        let wanted = notices::board().look(|state| media::board().look(|song| choose(&self.config, timer, panel::milliseconds(), &state.list, song, now)));
        // Only a change of player wakes the loop, not the end of its five minutes.
        self.island.expires = media::board().look(|song| song.and_then(|s| s.paused)).map(|at| at + PAUSED).filter(|&at| at > now);
        let (changed, resized) = self.island.update(wanted, now, self.theme.animate);
        let visible = !self.side_hidden(ISLAND) && !self.organize_hides();
        let next = match &self.island.show {
            Some(Show::Media { playing: true, at: Some(_), .. }) if visible => media::board().look(|song| song.map(|s| 1_000_000 - s.player.position() % 1_000_000)),
            _ => None,
        };
        self.island.next_second = next.map(|left| now + Duration::from_micros(left as u64 + 1000));
        let busy = self.island_busy();
        let wave = self.island.wave(now, visible && self.theme.animate, busy);
        if resized {
            self.refit();
            self.redraw();
        } else if changed || wave && !(if self.in_bar(ISLAND) { self.bar_wave() } else { self.side_wave() }) {
            self.island_draw();
        }
    }

    pub(crate) fn island_deadline(&self) -> Option<Instant> {
        self.island.deadline(self.island_busy())
    }

    fn island_draw(&mut self) {
        if self.in_bar(ISLAND) {
            // The wave asks for a frame, so that it waits while nothing shows.
            let callback = !self.frame_pending && (self.island.waving || !self.settled());
            self.draw(callback);
        } else {
            self.side_draw(ISLAND);
        }
    }

    /// The pointer is at `at` of the pill's capsule `[width, height]`, or not on it.
    pub(crate) fn island_point(&mut self, at: Option<f32>, width: i32, zoom: f32) {
        let hover = at.zip(self.island.show.as_ref()).map(|(x, show)| part(show, x / zoom, width as f32 / zoom));
        if hover != self.island.hover {
            self.island.hover = hover;
            self.island_draw();
        }
    }

    pub(crate) fn island_press(&mut self, left: bool) {
        let pressed = self.island.hover.filter(|_| left);
        if pressed != self.island.pressed {
            self.island.pressed = pressed;
            self.island_draw();
        }
    }

    /// Act on the button that was pressed and released on; the rest opens the time panel, which
    /// has the timer, the player and the notifications.
    pub(crate) fn island_release(&mut self) {
        let Some(part) = self.island.pressed.take() else { return };
        if self.island.hover != Some(part) {
            return self.island_draw();
        }
        if part == Part::Rest {
            self.toggle_panel();
        } else if matches!(self.island.show, Some(Show::Timer { .. })) {
            if let Some(timer) = &mut self.panel.timer {
                timer.toggle(panel::milliseconds());
                self.link.set_timer(self.panel.timer);
                self.panel_tick();
                self.panel_refresh(panel::Kind::Clock);
            }
        } else if let Some(Show::Media { can, .. }) = &self.island.show {
            let (i, command) = match part {
                Part::Previous => (0, Command::Previous),
                Part::Next => (2, Command::Next),
                _ => (1, Command::PlayPause),
            };
            if can[i] {
                media::board().send(command);
            }
        }
        self.island_draw();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::media::Player;
    use crate::notify::notices::Progress;

    fn song(playing: bool, since: Instant) -> Song {
        let mut player = Player::default();
        (player.title, player.artist, player.playing, player.paused) = ("Song".into(), "Band".into(), playing, !playing);
        Song { player, art: None, paused: (!playing).then_some(since) }
    }

    fn job(title: &str, paused: bool) -> Arc<Notice> {
        let progress = Some(Progress { percent: Some(40), paused, can_pause: false, can_cancel: false });
        Arc::new(Notice { title: title.into(), progress, ..crate::notify::notifier::blank() })
    }

    fn kind(show: Option<Show>) -> &'static str {
        match show {
            Some(Show::Timer { .. }) => "timer",
            Some(Show::Job { .. }) => "job",
            Some(Show::Media { .. }) => "media",
            None => "",
        }
    }

    #[test]
    fn a_timer_comes_before_a_job_before_media_and_each_has_its_switch() {
        let now = Instant::now();
        let (timer, jobs, song) = (Some(Timer::start(60, 0)), [job("paused", true), job("Copying", false)], song(true, now));
        let chosen = |config: &Config, timer| choose(config, timer, 0, &jobs, Some(&song), now);
        let mut config = Config::default();
        assert_eq!(kind(chosen(&config, timer)), "timer");
        assert!(matches!(chosen(&config, None), Some(Show::Job { title, percent: Some(40), .. }) if title == "Copying"), "the newest running one");
        config.set(Key::IslandTimer, 0.0);
        assert_eq!(kind(chosen(&config, timer)), "job");
        config.set(Key::IslandJobs, 0.0);
        assert_eq!(kind(chosen(&config, timer)), "media");
        config.set(Key::IslandMedia, 0.0);
        assert_eq!(kind(chosen(&config, timer)), "");
        let mut off = Config::default();
        off.set(Key::Island, 0.0);
        assert_eq!(kind(chosen(&off, timer)), "");
        assert!(takes_timer(&Config::default()) && !takes_timer(&off) && !takes_timer(&config), "else the time pill has it");
    }

    #[test]
    fn a_paused_player_goes_after_five_minutes_and_a_stopped_one_is_nothing() {
        let start = Instant::now();
        let shown = |song: &Song, after| kind(choose(&Config::default(), None, 0, &[], Some(song), start + Duration::from_secs(after)));
        let paused = song(false, start);
        assert_eq!((shown(&paused, 299), shown(&paused, 300)), ("media", ""));
        let mut stopped = paused.clone();
        stopped.player.paused = false;
        assert_eq!(shown(&stopped, 0), "");
    }

    #[test]
    fn media_that_has_gone_is_waited_for_a_second_and_a_timer_is_not() {
        let Some(font) = Font::load("sans-serif").zip(Font::load("sans-serif")) else { return };
        let mut island = Island::new(Some(font));
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let media = choose(&Config::default(), None, 0, &[], Some(&song(true, start)), start);
        assert_eq!(island.update(media.clone(), start, false), (true, true));
        let wide = island.width();
        assert!(wide > 0.0);
        assert_eq!(island.update(None, at(100), false), (false, false));
        assert_eq!(island.update(None, at(1099), false), (false, false));
        assert_eq!(island.update(None, at(1100), false), (true, true));
        assert_eq!((island.width(), island.show.is_none()), (0.0, true));
        let timer = choose(&Config::default(), Some(Timer::start(60, 0)), 0, &[], None, start);
        island.update(timer, at(2000), false);
        assert_eq!(island.update(None, at(2001), false), (true, true), "a stopped timer goes at once");
    }

    #[test]
    fn it_grows_from_a_dot_and_keeps_its_room_until_it_has_shrunk() {
        let Some(font) = Font::load("sans-serif").zip(Font::load("sans-serif")) else { return };
        let mut island = Island::new(Some(font));
        let start = Instant::now();
        let timer = choose(&Config::default(), Some(Timer::start(60, 0)), 0, &[], None, start);
        island.update(timer, start, true);
        let wide = island.width();
        assert_eq!(island.eases.from((), DOT, island.goal(), GROW), DOT);
        island.update(None, start + GROW, true);
        assert_eq!(island.width(), wide, "shrinking");
        assert!(island.show.is_some());
        island.update(None, start + GROW * 2, true);
        assert_eq!((island.width(), island.show.is_none()), (0.0, true));
    }

    #[test]
    fn media_under_the_pointer_keeps_its_width_until_it_leaves() {
        let Some(font) = Font::load("sans-serif").zip(Font::load("sans-serif")) else { return };
        let mut island = Island::new(Some(font));
        let start = Instant::now();
        let media = |title: &str| Some(Show::Media { title: title.into(), artist: String::new(), art: None, playing: true, can: [true; 3], at: None });
        island.update(media(&"long ".repeat(40)), start, false);
        let wide = island.width();
        island.hover = Some(Part::Next);
        island.update(media("a"), start, false);
        assert_eq!(island.width(), wide);
        island.hover = None;
        island.update(media("a"), start, false);
        assert!(island.width() < wide);
        // A timer taking over ends the hold.
        island.update(media(&"long ".repeat(40)), start, false);
        assert_eq!(island.width(), wide);
        island.hover = Some(Part::Next);
        island.update(Some(Show::Timer { time: "1:00".into(), left: 100, running: true }), start, false);
        assert!(island.width() < wide);
    }

    #[test]
    fn a_long_title_is_cut_and_the_keys_keep_the_width() {
        assert_eq!([title_width(10.0), title_width(100.0), title_width(900.0)], [60.0, 102.0, 210.0]);
        let show = Show::Media { title: String::new(), artist: String::new(), art: None, playing: true, can: [true; 3], at: None };
        // Beside a title, the keys are at the right end.
        assert_eq!(keys(300.0), (222.0, KEY, Some(164.0)));
        let parts = [10.0, 221.0, 222.0, 250.0, 270.0, 288.0].map(|x| part(&show, x, 300.0));
        assert_eq!(parts, [Part::Rest, Part::Rest, Part::Previous, Part::Toggle, Part::Next, Part::Rest]);
        // Without room for one they are spread over everything right of the cover.
        assert_eq!(keys(164.0), (53.0, 32.0, None));
        let parts = [52.0, 53.0, 85.0, 117.0, 149.0].map(|x| part(&show, x, 164.0));
        assert_eq!(parts, [Part::Rest, Part::Previous, Part::Toggle, Part::Next, Part::Rest]);
        assert_eq!((keys(219.0).2, keys(220.0).2), (None, Some(BESIDE_KEYS)));
        let timer = Show::Timer { time: "1:00".into(), left: 100, running: true };
        assert_eq!([part(&timer, 100.0, 200.0), part(&timer, 180.0, 200.0)], [Part::Rest, Part::Toggle]);
        let Some((regular, bold)) = Font::load("sans-serif").zip(Font::load("sans-serif")) else { return };
        assert_eq!(time_width(&bold, "1:11"), time_width(&bold, "4:58"));
        let wide = |title: &str| {
            let Show::Media { artist, art, playing, can, at, .. } = show.clone() else { unreachable!() };
            measure(&Show::Media { title: title.into(), artist, art, playing, can, at }, &regular, &bold)
        };
        assert_eq!(wide(&"long ".repeat(40)), wide(&"longer ".repeat(40)));
    }

    #[test]
    fn a_wave_step_changes_only_the_part_it_damages() {
        let mut island = Island::new(None);
        island.show = Some(Show::Media { title: "a".into(), artist: String::new(), art: None, playing: true, can: [true; 3], at: None });
        let size = (400, 100);
        let mut paint = |phase| {
            island.phase = phase;
            let mut canvas = vec![0_u8; 400 * 100 * 4];
            let part = island.paint_wave(&mut canvas, size, [10, 10, 180, 40], (Align::Left, 1.0), 2, 0, [1.0, 0.5, 0.0]).unwrap();
            (canvas, part)
        };
        let ((first, part), (second, same)) = (paint(1), paint(7));
        assert_eq!(part, same);
        assert_ne!(first, second);
        let [x, y, w, h] = part;
        for (i, _) in first.as_chunks::<4>().0.iter().enumerate().filter(|(_, p)| p[3] > 0) {
            let (px, py) = (i as i32 % 400, i as i32 / 400);
            assert!((x..x + w).contains(&px) && (y..y + h).contains(&py), "{px},{py} outside {part:?}");
        }
        island.hover = Some(Part::Rest);
        assert!(island.paint_wave(&mut [], size, [10, 10, 180, 40], (Align::Left, 1.0), 2, 0, [1.0; 3]).is_none(), "the keys are there");
    }

    #[test]
    fn the_wave_moves_at_most_15_times_a_second_and_only_while_it_may() {
        let mut island = Island::new(None);
        let start = island.wave_at;
        island.show = Some(Show::Media { title: "a".into(), artist: String::new(), art: None, playing: true, can: [true; 3], at: None });
        assert!(island.wave(start, true, false));
        assert!(!island.wave(start + WAVE / 2, true, false), "too soon");
        assert!(!island.wave(start + WAVE, true, true), "not shown yet");
        assert_eq!(island.deadline(true), None);
        assert_eq!(island.deadline(false), Some(start + WAVE));
        assert!(!island.wave(start + WAVE, false, false), "hidden");
        assert_eq!(island.deadline(false), None);
    }
}

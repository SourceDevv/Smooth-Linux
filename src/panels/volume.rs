//! The volume of one app, changed with the wheel over its preview: which sound streams are its
//! own, what a notch does to them and the bar that shows it. No Wayland here.
use crate::paint::draw;
use crate::paint::ease::Eases;
use crate::paint::text::Font;
use crate::paint::ui::{self, Icon};
use crate::pills::systempill;
use crate::services::system::{Command, Stream};
use resvg::tiny_skia::Pixmap;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How long the bar stays after the last notch.
const STAY: Duration = Duration::from_millis(1200);
const APPEAR: Duration = Duration::from_millis(160);
const GLIDE: Duration = Duration::from_millis(120);

/// The parent of process `pid`.
pub fn parent(pid: u32) -> Option<u32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name before it is in brackets and may hold anything.
    stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

/// The streams of the app whose windows belong to `pids` and go by `names`: those played by one
/// of these programs or by one they started, and those that go by one of the names, as a
/// sandboxed app's programs have numbers of their own.
pub fn matching<'a>(streams: &'a [Stream], pids: &[u32], names: &[&str], parent: impl Fn(u32) -> Option<u32>) -> Vec<&'a Stream> {
    // The first process is everyone's parent, and a walk is cut short in case it goes round.
    let started = |pid: u32| std::iter::successors(Some(pid), |&p| parent(p).filter(|&p| p > 1)).take(64).any(|p| pids.contains(&p));
    let named = |name: &str| names.iter().any(|n| !n.is_empty() && n.eq_ignore_ascii_case(name));
    streams.iter().filter(|s| s.pid.is_some_and(started) || named(&s.name) || s.binary.as_deref().is_some_and(named)).collect()
}

#[derive(Clone, Copy, PartialEq)]
enum Moves {
    Appear,
    Level,
}

pub struct Overlay {
    /// The window whose card it is on.
    uuid: String,
    /// Level and mute of each stream as last set.
    set: HashMap<u32, (f32, bool)>,
    until: Instant,
    /// Its time is up and it is on its way out.
    leaving: bool,
    ease: Eases<Moves>,
}

impl Overlay {
    pub fn new(uuid: String, animate: bool) -> Overlay {
        let mut ease = Eases::new();
        ease.animate = animate;
        Overlay { uuid, set: HashMap::new(), until: Instant::now(), leaving: false, ease }
    }

    pub fn uuid(&self) -> &str {
        &self.uuid
    }

    /// `notches` up on all of `streams`; what is to be asked of the system.
    pub fn scroll(&mut self, streams: &[&Stream], notches: f32, now: Instant) -> Vec<Command> {
        self.ease.tick(now);
        (self.until, self.leaving) = (now + STAY, false);
        let mut commands = Vec::new();
        let mut before = None;
        for stream in streams {
            let (mut volume, mut muted) = self.set.get(&stream.id).copied().unwrap_or((stream.volume, stream.muted));
            before = Some(before.map_or(volume, |b: f32| b.max(volume)));
            if notches > 0.0 && muted {
                commands.push(Command::StreamMute(stream.id, false));
                muted = false;
            }
            let to = systempill::step(volume, notches);
            if to != volume {
                commands.push(Command::StreamVolume(stream.id, to));
                volume = to;
            }
            self.set.insert(stream.id, (volume, muted));
        }
        // The level glides from what it was.
        if let Some((before, (to, _))) = before.zip(self.level()) {
            self.ease.from(Moves::Level, before.min(1.0), to.min(1.0), GLIDE);
        }
        commands
    }

    /// The loudest of them and whether all are muted; none while the app plays nothing.
    fn level(&self) -> Option<(f32, bool)> {
        self.set.values().copied().reduce(|a, b| (a.0.max(b.0), a.1 && b.1))
    }

    pub fn deadline(&self) -> Option<Instant> {
        (!self.leaving).then_some(self.until)
    }

    /// Whether its time has just run out.
    pub fn expire(&mut self, now: Instant) -> bool {
        let just = !self.leaving && now >= self.until;
        self.leaving |= just;
        just
    }

    pub fn moving(&self) -> bool {
        self.ease.moving()
    }

    /// Whether it has faded away.
    pub fn gone(&self, now: Instant) -> bool {
        self.ease.tick(now);
        self.leaving && self.ease.from(Moves::Appear, 0.0, 0.0, APPEAR) <= 0.0
    }

    /// Near the bottom of the picture at `[x, y, w, h]`, sliding up as it fades in.
    pub fn paint(&self, target: &mut Pixmap, [x, y, w, h]: [i32; 4], z: f32, scale: u32, font: Option<&Font>, accent: [f32; 3]) {
        self.ease.tick(Instant::now());
        let appear = self.ease.from(Moves::Appear, 0.0, if self.leaving { 0.0 } else { 1.0 }, APPEAR);
        let s = scale as f32;
        let unit = z * s;
        let (width, height) = (w as f32 * s - 4.0 * unit, 22.0 * unit);
        let left = x as f32 * s + 2.0 * unit;
        let top = (y + h) as f32 * s - height - 4.0 * unit + (1.0 - appear) * 6.0 * unit;
        let middle = top + height / 2.0;
        let white = |a: f32| [1.0, 1.0, 1.0, a * appear];
        let face = [left, top, width, height];
        draw::fill(&mut target.as_mut(), face, height / 2.0, [0.07, 0.08, 0.10, 0.92 * appear]);
        draw::ring(&mut target.as_mut(), face, height / 2.0, unit, white(0.14));
        let level = self.level();
        let icon = match level {
            None | Some((_, true)) => Icon::VolumeMuted,
            Some((v, _)) if v > 0.66 => Icon::Volume(3),
            Some((v, _)) if v > 0.33 => Icon::Volume(2),
            Some((v, _)) if v > 0.0 => Icon::Volume(1),
            Some(_) => Icon::Volume(0),
        };
        let size = ui::SMALL * unit;
        let word = level.map_or("No sound".to_string(), |(v, _)| format!("{}%", (v * 100.0).round() as u32));
        let word_width = font.map_or(0.0, |f| f.width(&word, size));
        let icon_at = left + 11.0 * unit;
        ui::draw_icon(target, icon, icon_at, middle, 12.0 * unit, white(0.95));
        let right = left + width - 8.0 * unit;
        let word_left = match level {
            None => icon_at + 11.0 * unit,
            Some((v, muted)) => {
                // Room for the widest number, so the bar keeps its length.
                let number = font.map_or(0.0, |f| f.width("100%", size));
                let from = icon_at + 10.0 * unit;
                let length = (right - number - 6.0 * unit - from).max(0.0);
                let filled = self.ease.toward(Moves::Level, v.min(1.0), GLIDE);
                draw::fill(&mut target.as_mut(), [from, middle - 2.0 * unit, length, 4.0 * unit], 2.0 * unit, white(0.18));
                let [r, g, b] = if muted { [0.6, 0.6, 0.6] } else { accent };
                if filled > 0.0 {
                    draw::fill(&mut target.as_mut(), [from, middle - 2.0 * unit, length * filled, 4.0 * unit], 2.0 * unit, [r, g, b, appear]);
                }
                right - word_width
            }
        };
        if let Some(font) = font {
            font.draw(&mut target.as_mut(), &word, word_left, middle, size, white(0.95));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(id: u32, pid: Option<u32>, name: &str, binary: &str) -> Stream {
        Stream { id, pid, name: name.into(), binary: (!binary.is_empty()).then(|| binary.into()), volume: 0.5, ..Default::default() }
    }

    fn ids(streams: Vec<&Stream>) -> Vec<u32> {
        streams.iter().map(|s| s.id).collect()
    }

    #[test]
    fn an_apps_streams_are_its_programs_or_go_by_its_name() {
        let streams = [
            stream(1, Some(100), "Audio stream", "player"),
            stream(2, Some(300), "Audio stream", "helper"),
            stream(3, Some(400), "Firefox", "firefox-bin"),
            stream(4, Some(2), "Music", "ELECTRON-app"),
            stream(5, None, "Firefox Developer", "fire"),
        ];
        // 300 is a child of 200, which is a child of 100.
        let parent = |pid| match pid {
            300 => Some(200),
            200 => Some(100),
            100 | 400 => Some(1),
            _ => None,
        };
        assert_eq!(ids(matching(&streams, &[100], &[], parent)), [1, 2], "the program and what it started");
        assert_eq!(ids(matching(&streams, &[200], &[], parent)), [2], "not what started it");
        assert_eq!(ids(matching(&streams, &[999], &["firefox", ""], parent)), [3], "a name, whole and in any case");
        assert_eq!(ids(matching(&streams, &[999], &["electron-app"], parent)), [4], "or the program's file name");
        assert!(matching(&streams, &[999], &["fire fox", ""], parent).is_empty());
        assert!(matching(&streams, &[], &[], parent).is_empty());
        // A loop in what is read ends the walk.
        assert!(matching(&streams, &[7], &[], Some).is_empty());
        assert_eq!(parent_of_self(), Some(std::os::unix::process::parent_id()));
    }

    fn parent_of_self() -> Option<u32> {
        super::parent(std::process::id())
    }

    fn volumes(commands: Vec<Command>) -> Vec<String> {
        commands.iter().map(|c| match c {
            Command::StreamVolume(id, v) => format!("{id} {}", (v * 100.0).round()),
            Command::StreamMute(id, m) => format!("{id} mute {m}"),
            other => format!("{other:?}"),
        }).collect()
    }

    #[test]
    fn notches_add_up_from_what_was_last_set() {
        let now = Instant::now();
        let stale = stream(1, None, "a", "");
        let loud = Stream { volume: 1.3, ..stream(2, None, "b", "") };
        let mut bar = Overlay::new("w".into(), false);
        assert_eq!(volumes(bar.scroll(&[&stale], -1.0, now)), ["1 45"]);
        assert_eq!(volumes(bar.scroll(&[&stale], -2.0, now)), ["1 35"], "what is read back is old");
        assert_eq!(volumes(bar.scroll(&[&stale], -20.0, now)), ["1 0"]);
        assert!(bar.scroll(&[&stale], -1.0, now).is_empty(), "nothing below silence");
        assert_eq!(bar.level(), Some((0.0, false)));
        let mut bar = Overlay::new("w".into(), false);
        assert!(bar.scroll(&[&loud], 1.0, now).is_empty(), "above full stays");
        assert_eq!(volumes(bar.scroll(&[&loud], -1.0, now)), ["2 125"], "and does not jump down to it");
        let muted = Stream { muted: true, ..stream(3, None, "c", "") };
        assert_eq!(volumes(bar.scroll(&[&muted], -1.0, now)), ["3 45"], "turning down stays muted");
        assert_eq!(volumes(bar.scroll(&[&muted], 1.0, now)), ["3 mute false", "3 50"], "turning up unmutes");
    }

    #[test]
    fn it_stays_a_while_after_the_last_notch() {
        let now = Instant::now();
        let mut bar = Overlay::new("w".into(), false);
        assert!(bar.scroll(&[], 1.0, now).is_empty());
        assert_eq!((bar.level(), bar.deadline()), (None, Some(now + STAY)));
        assert!(!bar.expire(now + STAY - Duration::from_millis(1)) && !bar.gone(now));
        assert!(bar.expire(now + STAY) && !bar.expire(now + STAY));
        assert_eq!(bar.deadline(), None);
        assert!(bar.gone(now + STAY));
    }
}

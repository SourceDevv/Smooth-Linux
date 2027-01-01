//! The sound of a window that starts to ask for attention, and when it is due.
use crate::paint::theme;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Windows already asking this long after the first shell started were asking before it.
const GRACE: Duration = Duration::from_secs(3);
/// A window is heard at most once in this time, however often it asks.
const QUIET: Duration = Duration::from_secs(5);

/// What the shells of all screens have heard about windows asking. One for all of them, so each
/// window rings once and not once per screen.
#[derive(Default)]
pub struct Ringing {
    born: Option<Instant>,
    /// Whether each window asks, and when it last rang; only those that ask or just rang.
    windows: HashMap<String, (bool, Option<Instant>)>,
}

impl Ringing {
    /// A shell sees the window `uuid` asking or not; true when the sound is due.
    pub fn hear(&mut self, uuid: &str, asking: bool, now: Instant) -> bool {
        let starting = now < *self.born.get_or_insert(now) + GRACE;
        let quiet = |rang: Option<Instant>| rang.is_some_and(|at| now < at + QUIET);
        let (was, rang) = self.windows.get(uuid).copied().unwrap_or_default();
        let ring = asking && !was && !quiet(rang) && !(starting && !self.windows.contains_key(uuid));
        let rang = if ring { Some(now) } else { rang };
        if asking || quiet(rang) {
            self.windows.insert(uuid.to_string(), (asking, rang));
        } else {
            self.windows.remove(uuid);
        }
        ring
    }
}

/// Play the system's sound for it, unless sounds are switched off. Silent when nothing can play it.
pub fn play() {
    let Some(theme) = theme::sound_theme() else { return };
    // shortcut: themes are only looked for where packages put them; search XDG_DATA_HOME too when
    // someone has one of their own.
    let sounds = [format!("{theme}/stereo/message-attention.oga"), "freedesktop/stereo/window-attention.oga".into()];
    let Some(sound) = sounds.iter().map(|s| PathBuf::from("/usr/share/sounds").join(s)).find(|p| p.exists()) else { return };
    // The first that is installed.
    for (player, option) in [("pw-play", None), ("paplay", None), ("canberra-gtk-play", Some("-f"))] {
        let mut command = Command::new(player);
        command.args(option).arg(&sound).stderr(Stdio::null());
        if crate::start_detached(command).is_ok() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rings_once_when_a_window_starts_to_ask() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut r = Ringing::default();
        assert!(!r.hear("old", true, at(0)), "asking when the shell started");
        assert!(!r.hear("old", true, at(10_000)), "still asking");
        assert!(!r.hear("a", false, at(10_000)));
        assert!(r.hear("a", true, at(11_000)), "starts to ask");
        assert!(!r.hear("a", true, at(11_001)), "the other screen hears the same");
        assert!(!r.hear("a", true, at(60_000)), "still asking");
        assert!(!r.hear("a", false, at(61_000)));
        assert!(r.hear("a", true, at(70_000)), "asked again later");
        for ms in [70_100, 70_300, 72_000] {
            assert!(!r.hear("a", false, at(ms)));
            assert!(!r.hear("a", true, at(ms + 50)), "flapping");
        }
        assert!(!r.hear("a", false, at(80_000)));
        assert!(r.hear("a", true, at(80_001)));
        assert!(r.hear("new", true, at(80_002)), "a window that opens asking");
        assert!(!r.hear("old", false, at(90_000)));
        assert!(r.hear("old", true, at(90_001)));
    }
}

//! The launch cooldown and the hold that asks for another window. No Wayland here.
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

/// Clicks stay ignored this long after the new window shows up.
const SETTLE: Duration = Duration::from_millis(400);
/// And at most this long when it never does.
const LIMIT: Duration = Duration::from_secs(5);
/// A hold shows nothing before this, so ordinary clicks do not flash.
const SHOW: Duration = Duration::from_millis(200);
pub const HOLD: Duration = Duration::from_millis(1000);

struct Opening {
    since: Instant,
    /// The windows it had when launched; any other one is the new window.
    known: HashSet<String>,
    appeared: Option<Instant>,
}

impl Opening {
    fn until(&self) -> Instant {
        let limit = self.since + LIMIT;
        self.appeared.map_or(limit, |at| (at + SETTLE).min(limit))
    }
}

/// The apps being opened, by app key.
#[derive(Default)]
pub struct Launches(HashMap<String, Opening>);

impl Launches {
    /// When the launch of `key` began, while it is still going on.
    pub fn opening(&self, key: &str) -> Option<Instant> {
        self.0.get(key).map(|o| o.since)
    }

    /// Remember a launch. `false` means one is going on, so this one must not happen.
    pub fn start(&mut self, key: &str, known: HashSet<String>, now: Instant) -> bool {
        if self.0.contains_key(key) {
            return false;
        }
        self.0.insert(key.to_string(), Opening { since: now, known, appeared: None });
        true
    }

    /// Look for new windows and end the launches that are over.
    pub fn update(&mut self, windows: impl Fn(&str) -> HashSet<String>, now: Instant) {
        self.0.retain(|key, o| {
            if o.appeared.is_none() && windows(key).difference(&o.known).next().is_some() {
                o.appeared = Some(now);
            }
            now < o.until()
        })
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.0.values().map(Opening::until).min()
    }
}

/// The left button held down on one app.
pub struct Hold {
    pub key: String,
    since: Instant,
    pub fired: bool,
}

impl Hold {
    pub fn new(key: String, now: Instant) -> Hold {
        Hold { key, since: now, fired: false }
    }

    /// How full the outline is, 0 to 1.
    pub fn progress(&self, now: Instant) -> f32 {
        let filled = now.saturating_duration_since(self.since).saturating_sub(SHOW);
        (filled.as_secs_f32() / (HOLD - SHOW).as_secs_f32()).min(1.0)
    }

    /// The outline is growing, so frames are needed.
    pub fn filling(&self, now: Instant) -> bool {
        !self.fired && now >= self.since + SHOW
    }

    /// Whether the hold just completed; only says so once.
    pub fn fire(&mut self, now: Instant) -> bool {
        let due = !self.fired && now >= self.since + HOLD;
        self.fired |= due;
        due
    }

    /// When something next happens without any event.
    pub fn deadline(&self, now: Instant) -> Option<Instant> {
        let next = if now < self.since + SHOW { self.since + SHOW } else { self.since + HOLD };
        (!self.fired).then_some(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(list: &[&str]) -> HashSet<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_second_click_does_nothing_until_the_window_is_up() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut launches = Launches::default();
        assert!(launches.start("a", ids(&["old"]), at(0)));
        assert!(!launches.start("a", ids(&[]), at(100)), "double click");
        assert!(launches.start("b", ids(&[]), at(100)), "another app is free");
        launches.update(|k| if k == "a" { ids(&["old"]) } else { ids(&[]) }, at(900));
        assert!(launches.opening("a").is_some(), "the old window does not count");
        launches.update(|k| if k == "a" { ids(&["old", "new"]) } else { ids(&[]) }, at(1000));
        assert_eq!(launches.deadline(), Some(at(1400)));
        launches.update(|_| ids(&["old", "new"]), at(1399));
        assert!(launches.opening("a").is_some());
        launches.update(|_| ids(&["old", "new"]), at(1400));
        assert!(launches.opening("a").is_none() && launches.opening("b").is_some());
        launches.update(|_| ids(&[]), at(5100));
        assert!(launches.opening("b").is_none(), "gives up after 5 s");
        assert_eq!(launches.deadline(), None);
    }

    #[test]
    fn holding_fills_after_a_moment_and_fires_once() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut hold = Hold::new("a".into(), t);
        assert_eq!(hold.progress(at(150)), 0.0);
        assert_eq!(hold.deadline(at(0)), Some(at(200)));
        assert!((hold.progress(at(600)) - 0.5).abs() < 0.01);
        assert_eq!(hold.deadline(at(600)), Some(at(1000)));
        assert!(!hold.fire(at(999)));
        assert_eq!(hold.progress(at(1000)), 1.0);
        assert!(hold.fire(at(1000)));
        assert!(!hold.fire(at(1100)));
        assert_eq!(hold.deadline(at(1100)), None);
    }
}

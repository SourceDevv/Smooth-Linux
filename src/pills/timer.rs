//! A countdown. Times are milliseconds on a clock that keeps running during suspend.

#[derive(Clone, Copy, Debug, PartialEq)]
enum State {
    Running { end: u64 },
    Paused { left: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Timer {
    state: State,
    /// What it was started with, in milliseconds.
    total: u64,
}

impl Timer {
    pub fn start(seconds: u64, now: u64) -> Timer {
        Timer { state: State::Running { end: now + seconds * 1000 }, total: seconds * 1000 }
    }

    /// The percent of the time that is still to run.
    pub fn percent_left(&self, now: u64) -> u8 {
        (self.left(now) * 100).div_ceil(self.total.max(1)).min(100) as u8
    }

    pub fn left(&self, now: u64) -> u64 {
        match self.state {
            State::Running { end } => end.saturating_sub(now),
            State::Paused { left } => left,
        }
    }

    pub fn running(&self) -> bool {
        matches!(self.state, State::Running { .. })
    }

    pub fn toggle(&mut self, now: u64) {
        self.state = match self.state {
            State::Running { .. } => State::Paused { left: self.left(now) },
            State::Paused { left } => State::Running { end: now + left },
        };
    }

    pub fn done(&self, now: u64) -> bool {
        self.running() && self.left(now) == 0
    }

    /// When the shown seconds change next.
    pub fn next_change(&self, now: u64) -> Option<u64> {
        let left = self.running().then(|| self.left(now))?;
        Some(now + if left == 0 { 0 } else { (left - 1) % 1000 + 1 })
    }

    /// `1:05`, `1:02:03`; a part of a second counts as one.
    pub fn shown(&self, now: u64) -> String {
        let s = self.left(now).div_ceil(1000);
        if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
    }
}

/// `1h 30`, `90`, `1h30m`, `45s`, `2:30` (minutes and seconds) as seconds. A bare number is
/// minutes, or the unit after the one before it.
pub fn parse(text: &str) -> Option<u64> {
    let text: String = text.to_lowercase().replace("min", "m").replace("sec", "s").chars().filter(|c| !c.is_whitespace()).collect();
    let total = if let Some((m, s)) = text.split_once(':') {
        m.parse::<u64>().ok()?.checked_mul(60)?.checked_add(s.parse::<u64>().ok().filter(|&s| s < 60)?)?
    } else {
        let (mut total, mut number, mut bare) = (0_u64, String::new(), 60);
        for c in text.chars() {
            if c.is_ascii_digit() {
                number.push(c);
                continue;
            }
            let unit = match c {
                'h' => 3600,
                'm' => 60,
                's' => 1,
                _ => return None,
            };
            total = total.checked_add(number.parse::<u64>().ok()?.checked_mul(unit)?)?;
            number.clear();
            bare = (unit / 60).max(1);
        }
        if !number.is_empty() {
            total = total.checked_add(number.parse::<u64>().ok()?.checked_mul(bare)?)?;
        }
        total
    };
    (1..=99 * 3600).contains(&total).then_some(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_typed_durations() {
        for (text, seconds) in [("1h 30", 5400), ("1h30m", 5400), ("90", 5400), ("5 min", 300), ("45s", 45), ("2:30", 150), ("1m 30", 90)] {
            assert_eq!(parse(text), Some(seconds), "{text}");
        }
        for text in ["", "h", "abc", "0", "1:90", "999999999999999999h"] {
            assert_eq!(parse(text), None, "{text}");
        }
    }

    #[test]
    fn counts_down_through_pause_and_suspend() {
        let mut t = Timer::start(300, 1000);
        assert_eq!((t.shown(1000).as_str(), t.next_change(1000)), ("5:00", Some(2000)));
        assert_eq!((t.shown(1500).as_str(), t.next_change(1500)), ("5:00", Some(2000)));
        t.toggle(61_000);
        assert_eq!((t.left(999_000), t.next_change(999_000), t.done(999_000)), (240_000, None, false));
        assert_eq!(t.percent_left(999_000), 80);
        t.toggle(100_000);
        assert!(!t.done(339_999));
        // Asleep well past the end: done at once, not later.
        assert!(t.done(10_000_000));
        assert_eq!(t.next_change(10_000_000), Some(10_000_000));
    }
}

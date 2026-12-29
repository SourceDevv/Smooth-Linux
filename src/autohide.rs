//! When the pill hides: a delay after nothing needs it any more.
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct AutoHide {
    hidden: bool,
    hide_at: Option<Instant>,
}

impl AutoHide {
    /// Whether the pill is to be hidden now. `keep` says something needs it: the pointer is on
    /// it, a button is held, its menu is open or an app asks for attention.
    pub fn update(&mut self, auto: bool, delay: Duration, keep: bool, now: Instant) -> bool {
        if !auto || keep {
            (self.hidden, self.hide_at) = (false, None);
        } else if !self.hidden && now >= *self.hide_at.get_or_insert(now + delay) {
            (self.hidden, self.hide_at) = (true, None);
        }
        self.hidden
    }

    /// When to ask again; `None` while nothing is counting down.
    pub fn deadline(&self) -> Option<Instant> {
        self.hide_at
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DELAY: Duration = Duration::from_millis(300);

    #[test]
    fn hides_only_after_the_delay_and_comes_back_on_touch() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut hide = AutoHide::default();
        assert!(!hide.update(true, DELAY, true, at(0)));
        assert_eq!(hide.deadline(), None);
        assert!(!hide.update(true, DELAY, false, at(10)));
        assert_eq!(hide.deadline(), Some(at(310)));
        assert!(!hide.update(true, DELAY, false, at(309)));
        assert!(!hide.update(true, DELAY, true, at(320)), "the pointer came back");
        assert!(!hide.update(true, DELAY, false, at(400)), "so the delay starts again");
        assert!(hide.update(true, DELAY, false, at(700)));
        assert!(hide.update(true, DELAY, false, at(9000)));
        assert_eq!(hide.deadline(), None, "no timer while hidden");
        assert!(!hide.update(true, DELAY, true, at(9001)), "touched, menu or attention");
    }

    #[test]
    fn always_visible_never_hides() {
        let t = Instant::now();
        let mut hide = AutoHide::default();
        assert!(!hide.update(true, Duration::ZERO, true, t));
        assert!(hide.update(true, Duration::ZERO, false, t));
        assert!(!hide.update(false, DELAY, false, t));
        assert_eq!(hide.deadline(), None);
    }
}

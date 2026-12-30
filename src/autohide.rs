//! When the pill hides: a delay after nothing needs it any more.
use std::time::{Duration, Instant};

/// How long the pointer rests at the edge to call back a pill that a window covers: less, and
/// reaching for a browser tab would keep calling it.
const REST: Duration = Duration::from_millis(250);
/// How long the edge is left free after a click on it, so the next one gets through.
const FREE: Duration = Duration::from_secs(1);

#[derive(Default)]
pub struct AutoHide {
    hidden: bool,
    hide_at: Option<Instant>,
    reveal_at: Option<Instant>,
    off_until: Option<Instant>,
    turn_at: Option<Instant>,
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

    /// Whether the pill is away on screen: `away` until `want` has differed from it for `wait`,
    /// its place in the group's stair.
    pub fn turn(&mut self, away: bool, want: bool, wait: Duration, now: Instant) -> bool {
        if want == away {
            self.turn_at = None;
        } else if now >= *self.turn_at.get_or_insert(now + wait) {
            self.turn_at = None;
            return want;
        }
        away
    }

    /// Whether the pointer, `on` the pill's surface, is to keep it. With `covered`, the pill is
    /// away because of a window, and only a pointer that rests calls it back.
    pub fn pointer(&mut self, on: bool, covered: bool, now: Instant) -> bool {
        if !on || !covered || self.off_until.is_some() {
            self.reveal_at = None;
            return on && !covered;
        }
        let rested = now >= *self.reveal_at.get_or_insert(now + REST);
        if rested {
            self.reveal_at = None;
        }
        rested
    }

    /// A button went down on the edge of a covered pill: it was meant for what is there.
    pub fn press(&mut self, now: Instant) {
        (self.reveal_at, self.off_until) = (None, Some(now + FREE));
    }

    /// Whether the edge is to be left out of the input region.
    pub fn strip_off(&self) -> bool {
        self.off_until.is_some()
    }

    /// True once, when the edge is due back.
    pub fn restore(&mut self, now: Instant) -> bool {
        self.off_until.take_if(|at| now >= *at).is_some()
    }

    /// When to ask again; `None` while nothing is counting down.
    pub fn deadline(&self) -> Option<Instant> {
        [self.hide_at, self.reveal_at, self.off_until, self.turn_at].into_iter().flatten().min()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DELAY: Duration = Duration::from_millis(300);

    #[test]
    fn the_screen_follows_once_the_wait_is_over_and_a_change_of_mind_cancels_it() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let wait = Duration::from_millis(70);
        let mut hide = AutoHide::default();
        assert!(hide.turn(true, false, wait, at(0)), "still away while waiting");
        assert_eq!(hide.deadline(), Some(at(70)));
        assert!(hide.turn(true, false, Duration::ZERO, at(69)), "the first wait stands");
        assert!(!hide.turn(true, false, wait, at(70)));
        assert_eq!(hide.deadline(), None);
        assert!(!hide.turn(false, true, wait, at(80)));
        assert!(!hide.turn(false, false, wait, at(90)), "called back before it left");
        assert_eq!(hide.deadline(), None);
        assert!(hide.turn(false, true, Duration::ZERO, at(100)));
    }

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
    fn a_covered_pill_comes_back_only_for_a_resting_pointer() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut hide = AutoHide::default();
        assert!(hide.pointer(true, false, at(0)), "while shown the pointer counts at once");
        assert!(!hide.pointer(true, true, at(0)));
        assert_eq!(hide.deadline(), Some(at(250)));
        assert!(!hide.pointer(false, true, at(100)), "left too soon");
        assert_eq!(hide.deadline(), None);
        assert!(!hide.pointer(true, true, at(200)));
        assert!(!hide.pointer(true, true, at(449)));
        assert!(hide.pointer(true, true, at(450)));
        assert_eq!(hide.deadline(), None);
    }

    #[test]
    fn a_press_before_the_reveal_cancels_it_and_frees_the_edge_for_a_second() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let mut hide = AutoHide::default();
        assert!(!hide.pointer(true, true, at(0)));
        hide.press(at(100));
        assert!(hide.strip_off());
        assert_eq!(hide.deadline(), Some(at(1100)));
        assert!(!hide.pointer(true, true, at(900)), "nothing counts while it is off");
        assert!(!hide.restore(at(1099)) && hide.strip_off());
        assert!(hide.restore(at(1100)) && !hide.strip_off());
        assert!(!hide.restore(at(1101)), "once");
        assert_eq!(hide.deadline(), None);
        assert!(!hide.pointer(true, true, at(1200)));
        assert!(hide.pointer(true, true, at(1450)));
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

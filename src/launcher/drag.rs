//! Dragging an icon to another place among the pins. No Wayland here.

/// How far a press moves sideways, at zoom 1, before it is a drag and not a click or a hold.
const THRESHOLD: f32 = 8.0;

pub struct Drag {
    pub key: String,
    /// Horizontal position of the pointer.
    x: f32,
    /// Where on the icon it was taken: pointer minus the icon's centre.
    grab: f32,
}

impl Drag {
    /// Where the icon's centre follows the pointer to.
    pub fn centre(&self) -> f32 {
        self.x - self.grab
    }
}

/// A press that may become a drag, keyed by app so the entries around it may change.
#[derive(Default)]
pub struct Gesture {
    /// Key, pointer and icon centre at the press.
    from: Option<(String, f32, f32)>,
    pub drag: Option<Drag>,
}

impl Gesture {
    pub fn press(&mut self, key: &str, x: f32, centre: f32) {
        *self = Gesture { from: Some((key.to_string(), x, centre)), drag: None };
    }

    /// The pointer moved with the button down. True on the move that starts the drag.
    pub fn motion(&mut self, x: f32, zoom: f32) -> bool {
        if let Some(drag) = &mut self.drag {
            drag.x = x;
        } else if let Some((key, pressed, centre)) = self.from.take_if(|(_, at, _)| (x - *at).abs() > THRESHOLD * zoom) {
            self.drag = Some(Drag { key, x, grab: pressed - centre });
            return true;
        }
        false
    }

    /// Forget the press; returns the drag it had become.
    pub fn end(&mut self) -> Option<Drag> {
        self.from = None;
        self.drag.take()
    }
}

/// Where the entries of the bar go while `keys[from]` is held with its centre at `x`: their new
/// order, as old indices, and how many of them are pins. `None` while it would not move: a pin
/// taken past the separator snaps back, and apps without a pin only move by becoming one.
/// `left` is where the first slot starts.
pub fn plan(keys: &[&str], pins: usize, key: &str, x: f32, left: f32, slot: f32, sep: f32) -> Option<(Vec<usize>, usize)> {
    let from = keys.iter().position(|k| *k == key)?;
    let pinned = from < pins;
    // Half the separator past the last pin; with no pins, half the first slot.
    let edge = if pins == 0 { slot / 2.0 } else { slot * pins as f32 + sep / 2.0 };
    if x - left > edge && (keys.len() > pins || !pinned) {
        return None;
    }
    let count = pins + usize::from(!pinned);
    let to = (((x - left) / slot).floor().max(0.0) as usize).min(count - 1);
    if pinned && to == from {
        return None;
    }
    let mut order: Vec<usize> = (0..keys.len()).filter(|&i| i != from).collect();
    order.insert(to, from);
    Some((order, count))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEYS: [&str; 5] = ["a", "b", "c", "x", "y"];

    /// Three pins of 40 px slots from 0, a 10 px separator, two open apps.
    fn at(key: &str, x: f32) -> Option<(Vec<usize>, usize)> {
        plan(&KEYS, 3, key, x, 0.0, 40.0, 10.0)
    }

    #[test]
    fn only_a_sideways_move_past_the_threshold_drags() {
        let mut gesture = Gesture::default();
        gesture.press("a", 25.0, 20.0);
        assert!(!gesture.motion(33.0, 1.0), "8 px is still a press");
        assert!(!gesture.motion(36.0, 1.5), "scaled");
        assert!(gesture.motion(34.0, 1.0));
        assert_eq!(gesture.drag.as_ref().map(|d| (d.key.as_str(), d.centre())), Some(("a", 29.0)));
        assert!(!gesture.motion(90.0, 1.0), "started once");
        assert_eq!(gesture.drag.as_ref().map(Drag::centre), Some(85.0));
        assert!(gesture.end().is_some());
        assert!(!gesture.motion(200.0, 1.0), "cancelled or released: nothing left");
    }

    #[test]
    fn a_pin_moves_among_the_pins_and_snaps_back_past_the_separator() {
        assert_eq!(at("a", 100.0), Some((vec![1, 2, 0, 3, 4], 3)));
        assert_eq!(at("c", -50.0), Some((vec![2, 0, 1, 3, 4], 3)));
        assert_eq!(at("b", 60.0), None, "its own place");
        assert_eq!(at("a", 126.0), None, "past the separator");
        assert_eq!(plan(&["a", "b"], 2, "a", 500.0, 0.0, 40.0, 10.0), Some((vec![1, 0], 2)), "no separator: clamped");
    }

    #[test]
    fn an_open_app_pins_by_being_dragged_among_the_pins() {
        assert_eq!(at("y", 45.0), Some((vec![0, 4, 1, 2, 3], 4)));
        assert_eq!(at("x", 124.0), Some((vec![0, 1, 2, 3, 4], 4)), "as the last pin");
        assert_eq!(at("x", 140.0), None, "unpinned apps do not reorder among themselves");
        assert_eq!(plan(&["x", "y"], 0, "y", 5.0, 0.0, 40.0, 10.0), Some((vec![1, 0], 1)), "the first pin");
    }

    #[test]
    fn nothing_is_dropped_before_the_start_icon() {
        let geo = crate::paint::draw::Geometry::new(1.0, 5, &crate::config::Config::default()).pinned(3).started();
        let left = geo.apps_left() as f32;
        assert_eq!(left, (geo.origin().0 + geo.pad + geo.slot) as f32);
        // Over the Start icon it is still the first pin's place.
        let over_start = geo.start_center();
        assert_eq!(plan(&KEYS, 3, "c", over_start, left, geo.slot as f32, geo.sep as f32), Some((vec![2, 0, 1, 3, 4], 3)));
        assert_eq!(geo.slot_at(f64::from(over_start), f64::from(geo.origin().1 + 1)), None);
        assert!(geo.on_start(f64::from(over_start), f64::from(geo.origin().1 + 1)));
        assert!(geo.icon_center(0) > over_start);
    }

    #[test]
    fn entries_that_appear_mid_drag_do_not_change_what_is_held() {
        let more = ["a", "b", "c", "x", "y", "z"];
        assert_eq!(plan(&more, 3, "c", 10.0, 0.0, 40.0, 10.0), Some((vec![2, 0, 1, 3, 4, 5], 3)));
        assert_eq!(plan(&more, 3, "gone", 10.0, 0.0, 40.0, 10.0), None, "and one that left cancels");
    }
}

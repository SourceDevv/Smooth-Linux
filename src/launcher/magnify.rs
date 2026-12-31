//! The dock-style magnification: how big an icon wants to be, and how it gets there.

/// Distance, in slots, at which the pointer no longer affects an icon.
const RANGE: f32 = 2.0;
/// Time constant of the approach; from rest to peak it settles in about 170 ms.
const TAU: f32 = 0.030;
const SNAP: f32 = 0.002;

/// The scale of an icon whose centre is `slots` away from the pointer; `peak` right under it.
pub fn scale_at(slots: f32, peak: f32) -> f32 {
    let near = (slots.abs() / RANGE).min(1.0);
    1.0 + (peak - 1.0) * (1.0 + (near * std::f32::consts::PI).cos()) / 2.0
}

/// Move `current` towards `target` for `dt` seconds. Exponential, so it never overshoots and the
/// result does not depend on the frame rate.
pub fn ease(current: f32, target: f32, dt: f32) -> f32 {
    let next = target + (current - target) * (-dt / TAU).exp();
    if (next - target).abs() < SNAP { target } else { next }
}

/// Ease a length in pixels, with the same snap distance as for scales. It ends exactly on `to`,
/// which scaling down and back up would miss for some values, animating forever.
pub fn pixels(from: f32, to: f32, step: impl Fn(f32, f32) -> f32) -> f32 {
    let v = step(from / 100.0, to / 100.0);
    if v == to / 100.0 { to } else { v * 100.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PEAK: f32 = 1.5;

    #[test]
    fn falloff_peaks_under_the_pointer_and_ends_two_slots_away() {
        assert!((scale_at(0.0, PEAK) - PEAK).abs() < 1e-6);
        let mut last = PEAK;
        for i in 1..=30 {
            let d = i as f32 / 10.0;
            let s = scale_at(d, PEAK);
            assert_eq!(s, scale_at(-d, PEAK));
            assert!(s <= last && s >= 1.0, "{d}: {s}");
            last = s;
        }
        assert_eq!(scale_at(2.0, PEAK), 1.0);
        assert_eq!(scale_at(7.0, PEAK), 1.0);
    }

    #[test]
    fn easing_is_frame_rate_independent_and_settles_without_overshoot() {
        let one = ease(1.0, PEAK, 0.016);
        let two = ease(ease(1.0, PEAK, 0.008), PEAK, 0.008);
        assert!((one - two).abs() < 1e-5, "{one} {two}");

        for (from, to) in [(1.0, PEAK), (PEAK, 1.0)] {
            let (mut s, mut frames) = (from, 0);
            while s != to {
                let next = ease(s, to, 1.0 / 144.0);
                assert!((next - to).abs() < (s - to).abs() && (next - to) * (from - to) >= 0.0);
                (s, frames) = (next, frames + 1);
                assert!(frames < 100, "never settles");
            }
            let ms = frames as f32 / 144.0 * 1000.0;
            assert!((120.0..=180.0).contains(&ms), "{ms} ms");
        }
        assert_eq!(ease(1.0, 1.0, 0.0), 1.0);
    }

    #[test]
    fn easing_pixels_arrives_exactly() {
        for to in 0..3000 {
            let to = to as f32;
            let mut v = 300.0;
            for _ in 0..200 {
                v = pixels(v, to, |a, b| ease(a, b, 0.016));
            }
            assert_eq!(v, to);
        }
    }
}

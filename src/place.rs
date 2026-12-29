//! Where the two pills go: a screen edge and a side each. No Wayland state here.
use crate::config::{Config, Key};
use crate::draw::Geometry;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, LayerSurface};

/// Index of each pill in the pairs used here.
pub const CLOCK: usize = 0;
pub const BAR: usize = 1;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Align {
    Left,
    Center,
    Right,
}

const ALIGNS: [Align; 3] = [Align::Left, Align::Center, Align::Right];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub top: bool,
    pub align: Align,
}

impl Place {
    /// The six spots a pill can be dropped on.
    pub const ALL: [Place; 6] = [
        Place { top: true, align: Align::Left },
        Place { top: true, align: Align::Center },
        Place { top: true, align: Align::Right },
        Place { top: false, align: Align::Left },
        Place { top: false, align: Align::Center },
        Place { top: false, align: Align::Right },
    ];

    fn read(config: &Config, top: Key, align: Key) -> Place {
        Place { top: config.on(top), align: ALIGNS[config.get(align).round() as usize] }
    }

    pub fn clock(config: &Config) -> Place {
        Place::read(config, Key::ClockTop, Key::ClockAlign)
    }

    pub fn bar(config: &Config) -> Place {
        Place::read(config, Key::BarTop, Key::BarAlign)
    }

    /// Put this place in the keys of pill `pill`.
    pub fn write(self, config: &mut Config, pill: usize) {
        let (top, align) = [(Key::ClockTop, Key::ClockAlign), (Key::BarTop, Key::BarAlign)][pill];
        config.set(top, f32::from(u8::from(self.top)));
        config.set(align, self.align as u8 as f32);
    }

    /// One side over, or `None` at the last one.
    pub fn beside(self, right: bool) -> Option<Place> {
        let i = (self.align as usize).checked_add_signed(if right { 1 } else { -1 })?;
        ALIGNS.get(i).map(|&align| Place { align, ..self })
    }

    /// The edges a surface holds on to; centred ones only to their edge.
    pub fn anchor(self) -> Anchor {
        let edge = if self.top { Anchor::TOP } else { Anchor::BOTTOM };
        match self.align {
            Align::Left => edge | Anchor::LEFT,
            Align::Center => edge,
            Align::Right => edge | Anchor::RIGHT,
        }
    }
}

/// Where something `size` wide starts in `space`, `gap` from the side it is aligned to.
pub fn start(align: Align, space: i32, size: i32, gap: i32) -> i32 {
    match align {
        Align::Left => gap,
        Align::Center => (space - size).div_euclid(2),
        Align::Right => space - gap - size,
    }
}

/// A centred surface this wide, made even with the screen so it lands on whole pixels.
pub fn parity(width: i32, screen: i32) -> i32 {
    width + ((screen - width) & 1)
}

/// Whether the pills are one surface: the same edge, and the same side or no room side by side.
/// `geo` has both, its `lead` set.
pub fn joined([clock, bar]: [Place; 2], geo: &Geometry, screen: i32) -> bool {
    let (cw, bw, space) = (geo.clock_width(), geo.width(), geo.lead - geo.clock_width());
    let (a, b) = (start(clock.align, screen, cw, geo.gap), start(bar.align, screen, bw, geo.gap));
    clock.top == bar.top && (clock.align == bar.align || (a < b + bw + space && b < a + cw + space))
}

/// Both capsules inside the usable area, `[x, y, w, h]`, clock first.
pub fn layout(area: (i32, i32), [clock, bar]: [Place; 2], geo: &Geometry, joined: bool) -> [[i32; 4]; 2] {
    let (cw, bw, h) = (geo.clock_width(), geo.width(), geo.height);
    let y = |p: Place| if p.top { geo.gap } else { area.1 - geo.gap - h };
    if joined {
        // One group, placed by the bar's side, the clock first.
        let x = start(bar.align, area.0, geo.lead + bw, geo.gap);
        [[x, y(bar), cw, h], [x + geo.lead, y(bar), bw, h]]
    } else {
        [[start(clock.align, area.0, cw, geo.gap), y(clock), cw, h], [start(bar.align, area.0, bw, geo.gap), y(bar), bw, h]]
    }
}

/// Margins `[top, right, bottom, left]` that leave the capsule `gap` from its edges; the room for
/// the shadow hangs over them.
fn margins(place: Place, geo: &Geometry) -> [i32; 4] {
    let side = geo.gap - geo.reach;
    let on = |yes: bool, v: i32| if yes { v } else { 0 };
    [on(place.top, geo.gap - (geo.reach - geo.drop)), on(place.align == Align::Right, side), on(!place.top, geo.gap - geo.below()), on(place.align == Align::Left, side)]
}

pub fn pin(layer: &LayerSurface, place: Place, geo: &Geometry) {
    let [top, right, bottom, left] = margins(place, geo);
    layer.set_anchor(place.anchor());
    layer.set_margin(top, right, bottom, left);
}

/// The panel's surface across the screen: its left edge, its width, and the panel's left, all in
/// screen pixels. It lines up with the side its pill holds to, and stays `gap` inside the screen.
pub fn span(align: Align, joined: bool, screen: i32, gap: i32, reach: i32, (cx, cw): (i32, i32), width: i32) -> (i32, i32, i32) {
    let left = match align {
        Align::Left => cx,
        Align::Right => cx + cw - width,
        // Joined, it grows away from the apps bar, which stays usable.
        Align::Center if joined => cx + cw - width,
        Align::Center => cx + cw / 2 - width / 2,
    };
    let left = left.clamp(gap, (screen - gap - width).max(gap));
    let (from, to) = (left.min(cx) - reach, (left + width).max(cx + cw) + reach);
    let (x, w) = match align {
        Align::Left => (gap - reach, to - (gap - reach)),
        Align::Right => (from, screen - gap + reach - from),
        Align::Center => {
            let w = parity((screen / 2 - from).max(to - screen / 2) * 2, screen).min(screen);
            ((screen - w) / 2, w)
        }
    };
    (x, w.min(screen), left)
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: (i32, i32) = (1920, 1200);

    fn geo() -> Geometry {
        Geometry::new(1.0, 10, &Config::default()).leading(180.0)
    }

    fn at(top: bool, align: Align) -> Place {
        Place { top, align }
    }

    #[test]
    fn joined_on_the_same_edge_and_side_or_without_room() {
        let centre = at(false, Align::Center);
        assert!(joined([centre, centre], &geo(), AREA.0));
        assert!(!joined([at(true, Align::Center), centre], &geo(), AREA.0));
        assert!(!joined([at(false, Align::Left), centre], &geo(), AREA.0));
        assert!(joined([at(false, Align::Left), centre], &geo(), 700), "they would overlap");
    }

    #[test]
    fn places_round_trip_and_default_to_the_bottom_centre() {
        let mut config = Config::default();
        assert_eq!((Place::clock(&config), Place::bar(&config)), (at(false, Align::Center), at(false, Align::Center)));
        for place in Place::ALL {
            place.write(&mut config, CLOCK);
            assert_eq!(Place::clock(&config), place);
            assert_eq!(Place::bar(&config), at(false, Align::Center));
        }
        assert_eq!(at(true, Align::Left).beside(false), None);
        assert_eq!(at(true, Align::Left).beside(true), Some(at(true, Align::Center)));
    }

    /// The overlay draws `layout`; the surfaces are positioned by the compositor from their anchors
    /// and margins. Both must give the same pixel.
    #[test]
    fn surfaces_land_where_the_layout_says() {
        for screen in [1920, 1919] {
            for place in Place::ALL {
                for (lead, room) in [(0.0, 900), (180.0, 1000), (180.0, 0)] {
                    let mut geo = Geometry { top: place.top, align: place.align, ..Geometry::new(1.0, 10, &Config::default()).leading(lead) };
                    geo.room = parity(room.max(geo.surface_size().0), screen);
                    let (sw, sh) = geo.surface_size();
                    let [top, right, bottom, left] = margins(place, &geo);
                    let x = match place.align {
                        Align::Left => left,
                        Align::Center => (screen - sw) / 2,
                        Align::Right => screen - sw - right,
                    };
                    let y = if place.top { top } else { AREA.1 - sh - bottom };
                    let (ox, oy) = geo.origin();
                    let [clock, bar] = layout((screen, AREA.1), [place, place], &geo, lead > 0.0);
                    assert_eq!([x + ox, y + oy, geo.width(), geo.height], bar, "{place:?} {lead} {screen}");
                    if lead > 0.0 {
                        let [cx, cy, ..] = geo.clock();
                        assert_eq!([x + cx, y + cy], [clock[0], clock[1]]);
                    }
                }
            }
        }
    }

    #[test]
    fn the_panel_lines_up_with_its_pill_inside_the_screen() {
        let (screen, gap, reach, width) = (1920, 8, 34, 500);
        for (align, joined, cx, left) in [
            (Align::Left, false, 8, 8),
            (Align::Right, false, 1732, 1412),
            (Align::Center, false, 870, 710),
            (Align::Center, true, 700, 380),
            (Align::Right, true, 1000, 680),
            (Align::Center, true, 100, 8),
        ] {
            let (x, w, got) = span(align, joined, screen, gap, reach, (cx, 180), width);
            assert_eq!(got, left, "{align:?} {joined}");
            // The room for the shadow stops at the screen's edge.
            assert!(x <= (got.min(cx) - reach).max(0) && x + w >= (got + width).max(cx + 180) + reach, "{align:?} {x} {w}");

            match align {
                Align::Left => assert_eq!(x, gap - reach),
                Align::Right => assert_eq!(x + w, screen - gap + reach),
                Align::Center => assert_eq!((screen - w) % 2, 0),
            }
        }
    }
}

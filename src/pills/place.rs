//! Where the pills go: a screen edge and a side each. No Wayland state here.
use crate::config::{Config, Key};
use crate::paint::draw::Geometry;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, LayerSurface};

/// Index of each pill in the arrays used here. Side by side they go in this order, unless the
/// config ranks them otherwise.
pub const DESKTOPS: usize = 0;
pub const CLOCK: usize = 1;
pub const BAR: usize = 2;
pub const SYSTEM: usize = 3;
pub const USAGE: usize = 4;
pub const TEMPERATURES: usize = 5;
pub const ISLAND: usize = 6;
pub const PILLS: usize = 7;

/// The keys of each pill's edge and side.
const KEYS: [(Key, Key); PILLS] = [(Key::DesktopsTop, Key::DesktopsAlign), (Key::ClockTop, Key::ClockAlign), (Key::BarTop, Key::BarAlign), (Key::SystemTop, Key::SystemAlign), (Key::UsageTop, Key::UsageAlign), (Key::TemperaturesTop, Key::TemperaturesAlign), (Key::IslandTop, Key::IslandAlign)];

/// The key of each pill's rank among those side by side.
const RANKS: [Key; PILLS] = [Key::DesktopsOrder, Key::ClockOrder, Key::BarOrder, Key::SystemOrder, Key::UsageOrder, Key::TemperaturesOrder, Key::IslandOrder];

/// Each pill's position, left to right, as the pills are numbered.
pub const ORDER: [u8; PILLS] = [0, 1, 2, 3, 4, 5, 6];

/// Each pill's position by the config's ranks; equal ones keep the usual order, so any values do.
pub fn order(config: &Config) -> [u8; PILLS] {
    let mut pills: [usize; PILLS] = std::array::from_fn(|i| i);
    pills.sort_by(|&a, &b| config.get(RANKS[a]).total_cmp(&config.get(RANKS[b])));
    ranked(pills)
}

/// The order with `pills` from left to right.
fn ranked(pills: [usize; PILLS]) -> [u8; PILLS] {
    let mut order = ORDER;
    for (pill, at) in pills.into_iter().zip(0..) {
        order[pill] = at;
    }
    order
}

/// The pills from left to right.
pub fn in_order(order: [u8; PILLS]) -> [usize; PILLS] {
    let mut pills = std::array::from_fn(|i| i);
    pills.sort_by_key(|&pill| order[pill]);
    pills
}

/// Put `order` in the config's ranks.
pub fn write_order(order: [u8; PILLS], config: &mut Config) {
    for pill in 0..PILLS {
        config.set(RANKS[pill], f32::from(order[pill]));
    }
}

/// `order` with `pill` after `k` of `others`, which go from left to right; as it was when it
/// already is, so no one else changes places.
pub fn inserted(order: [u8; PILLS], pill: usize, others: &[usize], k: usize) -> [u8; PILLS] {
    if others.is_empty() || others.iter().filter(|&&i| order[i] < order[pill]).count() == k {
        return order;
    }
    let mut pills = in_order(order).to_vec();
    pills.retain(|&i| i != pill);
    let at = |other: usize| pills.iter().position(|&i| i == other).unwrap_or_default();
    let at = others.get(k).map_or_else(|| at(others[others.len() - 1]) + 1, |&next| at(next));
    pills.insert(at, pill);
    ranked(std::array::from_fn(|i| pills[i]))
}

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

    /// Every pill's place.
    pub fn all(config: &Config) -> [Place; PILLS] {
        KEYS.map(|(top, align)| Place::read(config, top, align))
    }

    /// Put this place in the keys of pill `pill`.
    pub fn write(self, config: &mut Config, pill: usize) {
        let (top, align) = KEYS[pill];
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

/// The width of each pill in `geo`, which has room for every side pill; 0 for one that does not
/// exist.
pub fn widths(geo: &Geometry) -> [i32; PILLS] {
    std::array::from_fn(|i| if i == BAR { geo.width() } else { geo.pill_width(i) })
}

/// The side pills that the bar's surface of sizes `geo` holds.
pub fn held(geo: &Geometry) -> [bool; PILLS] {
    std::array::from_fn(|i| i != BAR && geo.sides[i] > 0)
}

/// How wide the pills of group `of` are side by side.
fn run(groups: &[usize; PILLS], of: usize, geo: &Geometry) -> i32 {
    let widths = widths(geo);
    let members = (0..PILLS).filter(|&i| groups[i] == of);
    members.map(|i| widths[i] + geo.space()).sum::<i32>() - geo.space()
}

/// Which pills go side by side: the same edge, and the same side or no room between them. Each
/// group is named by the pill whose side places it: the bar, else the first in it. `with_bar`
/// marks side pills that are in the bar's group whatever the room says.
pub fn groups(screen: i32, places: [Place; PILLS], geo: &Geometry, with_bar: [bool; PILLS]) -> [usize; PILLS] {
    let widths = widths(geo);
    let mut groups: [usize; PILLS] = std::array::from_fn(|i| i);
    let merge = |groups: &mut [usize; PILLS], a: usize, b: usize| {
        let to = if a == BAR || b == BAR { BAR } else { a.min(b) };
        groups.iter_mut().filter(|g| **g == a || **g == b).for_each(|g| *g = to);
    };
    for i in (0..PILLS).filter(|&i| with_bar[i] && widths[i] > 0) {
        let of = groups[i];
        merge(&mut groups, of, BAR);
    }
    let meet = |groups: &[usize; PILLS], a: usize, b: usize| {
        let (pa, pb) = (places[a], places[b]);
        let (wa, wb) = (run(groups, a, geo), run(groups, b, geo));
        let (x, y) = (start(pa.align, screen, wa, geo.gap), start(pb.align, screen, wb, geo.gap));
        pa.top == pb.top && (pa.align == pb.align || (x < y + wb + geo.space() && y < x + wa + geo.space()))
    };
    // Grown groups may reach others, so until nothing changes.
    while let Some((a, b)) = (0..PILLS)
        .flat_map(|i| (i + 1..PILLS).map(move |j| (i, j)))
        .filter(|&(i, j)| widths[i] > 0 && widths[j] > 0)
        .map(|(i, j)| (groups[i], groups[j]))
        .find(|&(a, b)| a != b && meet(&groups, a, b))
    {
        merge(&mut groups, a, b);
    }
    groups
}

/// Every capsule inside the usable area, `[x, y, w, h]`, by pill.
pub fn layout(area: (i32, i32), places: [Place; PILLS], geo: &Geometry, with_bar: [bool; PILLS]) -> [[i32; 4]; PILLS] {
    let groups = groups(area.0, places, geo, with_bar);
    let widths = widths(geo);
    std::array::from_fn(|i| {
        let of = groups[i];
        let place = places[of];
        let ahead = (0..PILLS).filter(|&j| geo.order[j] < geo.order[i] && groups[j] == of && widths[j] > 0);
        let before: i32 = ahead.map(|j| widths[j] + geo.space()).sum();
        let x = start(place.align, area.0, run(&groups, of, geo), geo.gap) + before;
        // In the bar's group they are in its surface, with its height.
        let height = if of == BAR { geo.height } else { geo.side_height() };
        let y = if place.top { geo.gap } else { area.1 - geo.gap - height };
        [x, y, widths[i], height]
    })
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

/// The side and margin that put a surface's capsule, `width` wide, at `x` on the screen: from the
/// right for a right-aligned group, so it keeps to that side, else from the left.
pub fn side_margin(align: Align, screen: i32, reach: i32, x: i32, width: i32) -> (Align, i32) {
    match align {
        Align::Right => (Align::Right, screen - x - width - reach),
        _ => (Align::Left, x - reach),
    }
}

/// [`pin`] for a surface held exactly where [`side_margin`] says.
pub fn pin_at(layer: &LayerSurface, place: Place, geo: &Geometry, (side, margin): (Align, i32)) {
    let [top, _, bottom, _] = margins(place, geo);
    let right = side == Align::Right;
    layer.set_anchor(Place { align: side, ..place }.anchor());
    layer.set_margin(top, if right { margin } else { 0 }, bottom, if right { 0 } else { margin });
}

/// The panel's surface across the screen: its left edge, its width, and the panel's left, all in
/// screen pixels. It lines up with the side its pill holds to, and stays `gap` inside the screen.
pub fn span(align: Align, joined: bool, screen: i32, gap: i32, reach: i32, pill @ (cx, cw): (i32, i32), width: i32) -> (i32, i32, i32) {
    let left = match align {
        Align::Left => cx,
        Align::Right => cx + cw - width,
        // Joined, it grows away from the apps bar, which stays usable.
        Align::Center if joined => cx + cw - width,
        Align::Center => cx + cw / 2 - width / 2,
    };
    let left = left.clamp(gap, (screen - gap - width).max(gap));
    let (x, w) = around(align, screen, gap, reach, pill, left, width);
    (x, w, left)
}

/// The surface's left edge and width for a panel `width` wide at `left` that grows from a pill.
pub fn around(align: Align, screen: i32, gap: i32, reach: i32, (cx, cw): (i32, i32), left: i32, width: i32) -> (i32, i32) {
    let (from, to) = (left.min(cx) - reach, (left + width).max(cx + cw) + reach);
    let (x, w) = match align {
        Align::Left => (gap - reach, to - (gap - reach)),
        Align::Right => (from, screen - gap + reach - from),
        Align::Center => {
            let w = parity((screen / 2 - from).max(to - screen / 2) * 2, screen).min(screen);
            ((screen - w) / 2, w)
        }
    };
    (x, w.min(screen))
}

/// Where a panel `width` wide and the list beside it, ideally `list` wide, go: the panel's left,
/// the list's left and its width; `None` when not even `least` is left for the list. Centred,
/// they are centred as one; else the panel stays where it is alone.
pub fn pair(align: Align, joined: bool, screen: i32, gap: i32, pill @ (cx, cw): (i32, i32), (width, list): (i32, i32), least: i32) -> Option<(i32, i32, i32)> {
    let usual = span(align, joined, screen, gap, 0, pill, width).2;
    let fits = |room: i32| Some(list.min(room)).filter(|&w| w >= least);
    match align {
        Align::Center if !joined => {
            let list = fits(screen - gap * 3 - width)?;
            let both = list + gap + width;
            let left = (cx + cw / 2 - both / 2).clamp(gap, screen - gap - both);
            Some((left + list + gap, left, list))
        }
        Align::Left => {
            let at = usual + width + gap;
            Some((usual, at, fits(screen - gap - at)?))
        }
        _ => {
            let list = fits(usual - gap * 2)?;
            Some((usual, usual - gap - list, list))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: (i32, i32) = (1920, 1200);

    #[test]
    fn a_pill_ranked_past_the_taskbar_stands_there_in_the_surface_and_on_the_screen() {
        let (config, clean) = Config::parse("bar_order = 1\nclock_order = 2\n");
        assert!(clean);
        let geo = Geometry::new(1.0, 10, &config).leading(180.0).tailing(160.0);
        let places = [Place { top: false, align: Align::Center }; PILLS];
        let with_bar = held(&geo);
        let at = layout((1920, 1200), places, &geo, with_bar);
        let (ox, _) = geo.origin();
        for (left, right) in [(BAR, CLOCK), (CLOCK, SYSTEM)] {
            assert_eq!(at[right][0], at[left][0] + at[left][2] + geo.space());
        }
        for pill in [CLOCK, SYSTEM] {
            assert_eq!(geo.rect(pill)[0] - ox, at[pill][0] - at[BAR][0]);
        }
        assert_eq!((geo.before(), geo.after()), (0, geo.sides[CLOCK] + geo.sides[SYSTEM]));
    }

    #[test]
    fn missing_or_equal_ranks_give_the_usual_order() {
        let read = |text: &str| order(&Config::parse(text).0);
        assert_eq!(read("clock_top = true\n"), ORDER);
        let equal = ["desktops", "clock", "bar", "system", "usage", "temperatures", "island"].map(|p| format!("{p}_order = 3\n"));
        assert_eq!(read(&equal.concat()), ORDER);
        assert_eq!(in_order(read("island_order = 1\n")), [DESKTOPS, CLOCK, ISLAND, BAR, SYSTEM, USAGE, TEMPERATURES]);
    }

    fn geo() -> Geometry {
        Geometry::new(1.0, 10, &Config::default()).leading(180.0)
    }

    const NONE: [bool; PILLS] = [false; PILLS];

    /// Clock and bar as they were before there were others.
    fn joined([clock, bar]: [Place; 2], geo: &Geometry, screen: i32) -> bool {
        groups(screen, [clock, clock, bar, clock, clock, clock, clock], geo, NONE)[CLOCK] == BAR
    }

    #[test]
    fn seven_pills_on_a_spot_go_in_order_and_the_new_ones_are_nothing_without_a_width() {
        let top = at(true, Align::Left);
        let geo = geo().dotted(100.0).tailing(160.0);
        let without = layout((3000, 1200), [top; PILLS], &geo, NONE);
        let six = geo.with(USAGE, 200.0).with(TEMPERATURES, 150.0);
        let seven = six.with(ISLAND, 220.0);
        let all = layout((3000, 1200), [top; PILLS], &six, NONE);
        assert_eq!(all[..USAGE], without[..USAGE]);
        assert_eq!((without[USAGE][2], without[TEMPERATURES][2]), (0, 0));
        assert!(all[..ISLAND].windows(2).all(|p| p[0][0] + p[0][2] + 8 == p[1][0]), "{all:?}");
        // Held by the bar, the surface has them after the system pill, where the layout does.
        let [sx, ..] = six.rect(SYSTEM);
        assert_eq!((six.rect(USAGE)[0], six.rect(TEMPERATURES)[0]), (sx + 128 + 8, sx + 128 + 8 + 160 + 8));
        assert_eq!(held(&six), [true, true, false, true, true, true, false]);
        let with = layout((3000, 1200), [top; PILLS], &seven, NONE);
        assert_eq!(with[..ISLAND], all[..ISLAND]);
        assert_eq!(with[ISLAND][0], with[TEMPERATURES][0] + with[TEMPERATURES][2] + 8, "it comes last");
        assert_eq!(seven.rect(ISLAND)[0], sx + 128 + 8 + 160 + 8 + 120 + 8);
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
    fn every_arrangement_of_four_keeps_them_apart_and_on_the_screen() {
        for (screen, apps) in [(1920, 10), (1919, 10), (1280, 6), (900, 10)] {
            let geo = Geometry::new(1.0, apps, &Config::default()).dotted(100.0).leading(180.0).tailing(160.0);
            let total = widths(&geo).iter().sum::<i32>() + geo.space() * 3 + geo.gap * 2;
            // The first four only; the others have no width here.
            for a in Place::ALL {
                for b in Place::ALL {
                    for (c, d) in Place::ALL.into_iter().flat_map(|c| Place::ALL.map(|d| (c, d))) {
                        let places = [a, b, c, d, a, a, a];
                        let rects = layout((screen, 800), places, &geo, NONE);
                        let of = groups(screen, places, &geo, NONE);
                        for i in 0..USAGE {
                            let [x, y, w, h] = rects[i];
                            assert_eq!(y == geo.gap, places[of[i]].top, "{places:?}");
                            assert_eq!(h, if of[i] == BAR { geo.height } else { geo.side_height() }, "{places:?}");
                            if total <= screen {
                                assert!(x >= 0 && x + w <= screen && y + h <= 800, "{places:?} {rects:?}");
                            }
                            for j in i + 1..USAGE {
                                let [ox, oy, ow, _] = rects[j];
                                assert!(y != oy || x + w + geo.space() <= ox || ox + ow + geo.space() <= x, "{screen} {places:?} {rects:?}");
                                if of[i] == of[j] {
                                    assert!(x < ox, "desktops, clock, bar, system from the left");
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn two_side_pills_group_without_the_bar_and_each_is_pinned_exactly() {
        let geo = Geometry::new(1.0, 10, &Config::default()).leading(180.0).tailing(160.0);
        let (top, bottom) = (at(true, Align::Center), at(false, Align::Center));
        let places = [top, top, bottom, top, top, top, top];
        assert_eq!(groups(1920, places, &geo, NONE), [DESKTOPS, CLOCK, BAR, CLOCK, USAGE, TEMPERATURES, ISLAND]);
        let [_, clock, bar, system, ..] = layout((1920, 1200), places, &geo, NONE);
        assert_eq!(system[0], clock[0] + clock[2] + 8);
        assert_eq!(clock[0], (1920 - (144 + 8 + 128)) / 2);
        assert_eq!((clock[3], bar[3], system[3]), (32, 40, 32), "apart from the bar they are smaller");
        assert_eq!(bar[0], (1920 - geo.width()) / 2);
        assert_eq!(side_margin(Align::Center, 1920, geo.reach, system[0], system[2]), (Align::Left, system[0] - geo.reach));
        assert_eq!(side_margin(Align::Right, 1920, geo.reach, 1784, 128), (Align::Right, 8 - geo.reach));
        // Forced into the bar's surface, the room no longer matters.
        assert_eq!(groups(1920, places, &geo, [false, false, false, true, false, false, false]), [DESKTOPS, CLOCK, BAR, BAR, USAGE, TEMPERATURES, ISLAND]);
        // All four on a spot, the desktops first.
        let all = layout((1920, 1200), [top; PILLS], &geo.dotted(100.0), NONE);
        assert!(all[..USAGE].windows(2).all(|p| p[0][0] + p[0][2] + 8 == p[1][0]), "{all:?}");
    }

    #[test]
    fn places_round_trip_and_default_to_the_bottom_centre() {
        let system = Place::all(&Config::default())[SYSTEM];
        assert_eq!(system, at(false, Align::Right));
        assert_eq!(Place::all(&Config::default())[DESKTOPS], at(false, Align::Left));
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
                for (desk, lead, room) in [(0.0, 0.0, 900), (0.0, 180.0, 1000), (100.0, 180.0, 0)] {
                    let mut geo = Geometry { top: place.top, align: place.align, ..Geometry::new(1.0, 10, &Config::default()).leading(lead) };
                    let tail = if lead > 0.0 { 160.0 } else { 0.0 };
                    let meters = if lead > 0.0 { 140.0 } else { 0.0 };
                    geo = geo.dotted(desk).tailing(tail).with(USAGE, meters).with(TEMPERATURES, meters);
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
                    // Without lead and tail there are no side pills.
                    let [dots, clock, bar, system, usage, temperatures, _] = layout((screen, AREA.1), [place; PILLS], &geo, NONE);
                    if lead > 0.0 {
                        for (pill, on_screen) in [(USAGE, usage), (TEMPERATURES, temperatures)] {
                            let [px, py, ..] = geo.rect(pill);
                            assert_eq!([x + px, y + py], [on_screen[0], on_screen[1]]);
                        }
                    }
                    if desk > 0.0 {
                        let [dx, dy, ..] = geo.rect(DESKTOPS);
                        assert_eq!([x + dx, y + dy], [dots[0], dots[1]]);
                    }
                    assert_eq!([x + ox, y + oy, geo.width(), geo.height], bar, "{place:?} {lead} {screen}");
                    if lead > 0.0 {
                        let [cx, cy, ..] = geo.rect(CLOCK);
                        assert_eq!([x + cx, y + cy], [clock[0], clock[1]]);
                        let [sx, sy, ..] = geo.rect(SYSTEM);
                        assert_eq!([x + sx, y + sy], [system[0], system[1]]);
                    }
                }
            }
        }
    }

    #[test]
    fn the_list_goes_beside_the_panel_by_the_clock_side() {
        let of = |align, joined, screen, cx| pair(align, joined, screen, 8, (cx, 200), (400, 390), 260);
        // Centred: the two as one, the panel a little right of where it was.
        assert_eq!(of(Align::Center, false, 1920, 860), Some((960 - 399 + 398, 561, 390)));
        assert_eq!(of(Align::Left, false, 1920, 8), Some((8, 416, 390)));
        assert_eq!(of(Align::Right, false, 1920, 1712), Some((1512, 1114, 390)));
        assert_eq!(of(Align::Center, true, 1920, 700), Some((500, 102, 390)), "joined, as to the right");
        // Too narrow for both: narrowed, then left out.
        assert_eq!(of(Align::Center, false, 750, 275), Some((342, 8, 326)));
        assert_eq!(of(Align::Right, false, 700, 492), Some((292, 8, 276)));
        assert_eq!(of(Align::Center, false, 600, 200), None);
        assert_eq!(of(Align::Left, false, 660, 8), None);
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

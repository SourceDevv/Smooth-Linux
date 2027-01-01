//! Geometry and painting of the pill. Values are logical pixels and follow Smooth's glass.
use crate::config::{Config, Key};
use crate::pills::place::{Align, BAR, CLOCK, DESKTOPS, PILLS, SYSTEM};
use resvg::tiny_skia::{FilterQuality, LineCap, Paint, PathBuilder, Pixmap, PixmapMut, PixmapPaint, Stroke, StrokeDash, Transform};

/// The short side of a screen at which the pill keeps Smooth's own sizes.
const REFERENCE_SIDE: f32 = 888.76;
/// Past this short side the pill grows with the square root only, or it looks heavy on a big screen.
const LARGE_SIDE: f32 = 1200.0;
/// The side pills' share of the bar's sizes.
const SIDE: f32 = 0.8;

/// Sizes of the pill in whole logical pixels, for one zoom and number of apps.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    pub apps: usize,
    pub height: i32,
    pub pad: i32,
    pub slot: i32,
    pub icon: i32,
    /// Corner radius of the capsule.
    pub radius: i32,
    /// How far the soft shadow goes, and how far it is pushed down.
    pub reach: i32,
    pub drop: i32,
    /// Distance between the capsule and the edge of the free screen area.
    pub gap: i32,
    /// Largest magnification; 1 with magnification off.
    pub peak: f32,
    pub zoom: f32,
    /// Entries before the separator.
    pub pins: usize,
    /// Width of the gap that holds the separator, when there are entries after the pins.
    pub sep: i32,
    /// Width of the surface, when it has room to spare for the capsule to grow into.
    pub room: i32,
    /// Added to the capsule's width while it animates.
    pub extra: i32,
    /// By pill, the room a side pill takes in the surface, with the space beside it: before the
    /// bar's capsule for those that come before it in [`crate::pills::place`], else after. 0 for none.
    pub sides: [i32; PILLS],
    /// By pill, its position from left to right, see [`crate::pills::place::order`].
    pub order: [u8; PILLS],
    /// The Start icon has the first slot, before the entries.
    pub start: bool,
    /// At the top of the screen: icons hang from the capsule's top and grow down.
    pub top: bool,
    pub align: Align,
}

impl Geometry {
    pub fn new(zoom: f32, apps: usize, config: &Config) -> Self {
        let px = |v: f32| (v * zoom).round() as i32;
        let height = px(40.0);
        let peak = if config.on(Key::Magnify) { config.get(Key::Strength) } else { 1.0 };
        // Leaves room under the icon for the window mark.
        let icon = px(26.0 * config.get(Key::IconSize) / 100.0).min(height - px(7.0)).max(1);
        // A slot always holds its icon at full magnification.
        let slot = px(42.0).max((icon as f32 * peak).ceil() as i32);
        let radius = px(config.get(Key::Radius)).min(height / 2);
        Self { apps, height, pad: px(5.0), slot, icon, radius, reach: px(34.0), drop: px(6.0), gap: px(config.get(Key::Gap)), peak, zoom, pins: apps, sep: px(11.0), room: 0, extra: 0, sides: [0; PILLS], order: crate::pills::place::order(config), start: false, top: false, align: Align::Center }
    }

    /// With a separator after the first `pins` entries, if there are more.
    pub fn pinned(mut self, pins: usize) -> Self {
        self.pins = pins;
        self
    }

    /// With the Start icon before the entries.
    pub fn started(mut self) -> Self {
        self.start = true;
        self
    }

    /// The space between two pills side by side.
    pub fn space(&self) -> i32 {
        (8.0 * self.zoom).round() as i32
    }

    fn beside(&self, width: f32) -> i32 {
        if width > 0.0 { ((width * SIDE + 8.0) * self.zoom).round() as i32 } else { 0 }
    }

    /// The zoom of what the side pills show.
    pub fn side_zoom(&self) -> f32 {
        self.zoom * SIDE
    }

    /// The height of a time or system pill apart from the bar.
    pub fn side_height(&self) -> i32 {
        (40.0 * self.side_zoom()).round() as i32
    }

    /// The sizes a time or system pill is drawn with: its own zoom and, `apart` from the bar, its
    /// own height and corners. In the bar's surface it keeps the bar's. Widths stay as they are, and
    /// so do the gap and the shadow.
    pub fn side(self, apart: bool) -> Geometry {
        let mut geo = Geometry { zoom: self.side_zoom(), ..self };
        if apart {
            geo.height = self.side_height();
            geo.radius = ((self.radius as f32 * SIDE).round() as i32).min(geo.height / 2);
        }
        // The space between pills goes by the zoom, so the widths are put back.
        let room = |width: i32| if width > 0 { width + geo.space() } else { 0 };
        geo.sides = std::array::from_fn(|pill| room(self.pill_width(pill)));
        geo
    }

    /// With room for side pill `pill`, `width` wide at zoom 1, 8 px apart; none for 0.
    pub fn with(mut self, pill: usize, width: f32) -> Self {
        self.sides[pill] = self.beside(width);
        self
    }

    /// Width of a side pill.
    pub fn pill_width(&self, pill: usize) -> i32 {
        (self.sides[pill] - self.space()).max(0)
    }

    /// The room of the side pills whose position is one `of`.
    fn taken(&self, of: impl Fn(u8) -> bool) -> i32 {
        (0..PILLS).filter(|&i| of(self.order[i])).map(|i| self.sides[i]).sum()
    }

    /// The room taken before the bar's capsule, and after it.
    pub fn before(&self) -> i32 {
        self.taken(|at| at < self.order[BAR])
    }

    pub fn after(&self) -> i32 {
        self.taken(|at| at > self.order[BAR])
    }

    /// Side pill `pill` inside the surface.
    pub fn rect(&self, pill: usize) -> [i32; 4] {
        let (ox, oy) = self.origin();
        let (mine, bar) = (self.order[pill], self.order[BAR]);
        let x = if mine < bar {
            ox - self.taken(|at| (mine..bar).contains(&at))
        } else {
            ox + self.width() + self.space() + self.taken(|at| at > bar && at < mine)
        };
        [x, oy, self.pill_width(pill), self.height]
    }

    #[cfg(test)]
    pub fn dotted(self, width: f32) -> Self {
        self.with(DESKTOPS, width)
    }

    #[cfg(test)]
    pub fn leading(self, width: f32) -> Self {
        self.with(CLOCK, width)
    }

    #[cfg(test)]
    pub fn tailing(self, width: f32) -> Self {
        self.with(SYSTEM, width)
    }

    /// Width of the desktops pill.
    pub fn desk_width(&self) -> i32 {
        self.pill_width(DESKTOPS)
    }

    /// Width of the time pill.
    pub fn clock_width(&self) -> i32 {
        self.pill_width(CLOCK)
    }

    /// Width of the system pill.
    pub fn tail_width(&self) -> i32 {
        self.pill_width(SYSTEM)
    }

    /// Where the first entry's slot starts.
    pub fn apps_left(&self) -> i32 {
        self.origin().0 + self.pad + if self.start { self.slot } else { 0 }
    }

    fn separated(&self) -> bool {
        self.pins > 0 && self.apps > self.pins
    }

    /// Top left corner of the capsule inside the surface.
    pub fn origin(&self) -> (i32, i32) {
        let spare = self.surface_size().0 - self.width() - self.before() - self.after();
        // Aligned to a side, that side stays put while the width animates.
        let x = match self.align {
            Align::Left => self.reach,
            Align::Center => spare / 2,
            Align::Right => spare - self.reach,
        };
        (x + self.before(), self.reach - self.drop)
    }

    /// The row where the free screen area ends, on the pill's side.
    pub fn edge(&self) -> i32 {
        let oy = self.origin().1;
        if self.top { oy - self.gap } else { oy + self.height + self.gap }
    }

    /// How far the surface moves to be wholly past the edge; negative is up.
    pub fn travel(&self) -> i32 {
        if self.top { self.edge() - self.surface_size().1 } else { self.edge() }
    }

    /// The rows of an `h` pixel high buffer that may hold something: none past the edge while
    /// slid by `offset` pixels, so nothing shows over what is there.
    pub fn rows(&self, offset: i32, scale: i32, h: i32) -> std::ops::Range<i32> {
        let edge = (self.edge() * scale).clamp(0, h);
        match (offset == 0, self.top) {
            (true, _) => 0..h,
            (false, true) => edge..h,
            (false, false) => 0..edge,
        }
    }

    /// A band `depth` rows deep reaching in from the edge: top and height.
    pub fn strip(&self, depth: i32) -> (i32, i32) {
        (if self.top { self.edge() } else { self.edge() - depth }, depth)
    }

    /// The part of the rows `from..to` on the screen side of the edge.
    pub fn clip(&self, from: i32, to: i32) -> (i32, i32) {
        if self.top { (from.max(self.edge()), to) } else { (from, to.min(self.edge())) }
    }

    /// Transparent space under the capsule that belongs to the shadow.
    pub fn below(&self) -> i32 {
        self.reach + self.drop
    }

    pub fn width(&self) -> i32 {
        // With nothing to show it stays wide enough to be right-clicked.
        let slots = (self.apps + usize::from(self.start)).max(1) as i32;
        self.pad * 2 + self.slot * slots + if self.separated() { self.sep } else { 0 } + self.extra
    }

    pub fn surface_size(&self) -> (i32, i32) {
        (self.room.max(self.width() + self.before() + self.after() + self.reach * 2), self.reach - self.drop + self.height + self.below())
    }

    /// The capsule as rectangles, for the blur and input regions: one per corner row and one for
    /// everything between them.
    pub fn capsule_rows(&self) -> Vec<[i32; 4]> {
        let (ox, oy) = self.origin();
        rounded_rows([ox, oy, self.width(), self.height], self.radius)
    }

    /// Where the icon of slot `i` rests: left, top, inside the surface.
    fn icon_at(&self, i: usize) -> (i32, i32) {
        let after = if self.separated() && i >= self.pins { self.sep } else { 0 };
        self.icon_from(self.apps_left() + self.slot * i as i32 + after)
    }

    /// Where an icon rests in a slot that starts at `left`.
    fn icon_from(&self, left: i32) -> (i32, i32) {
        let oy = self.origin().1;
        // Centred, then one pixel up.
        let up = self.zoom.round() as i32;
        let lowest = self.height - (7.0 * self.zoom).round() as i32 - self.icon;
        let y = ((self.height - self.icon) / 2 - up).min(lowest);
        let y = if self.top { self.height - self.icon - y } else { y };
        (left + (self.slot - self.icon) / 2, oy + y)
    }

    /// Horizontal centre of the Start icon.
    pub fn start_center(&self) -> f32 {
        self.icon_from(self.origin().0 + self.pad).0 as f32 + self.icon as f32 / 2.0
    }

    /// The Start icon at rest, `[x, y, w, h]` inside the surface.
    pub fn start_rect(&self) -> [i32; 4] {
        let (x, y) = self.icon_from(self.origin().0 + self.pad);
        [x, y, self.icon, self.icon]
    }

    /// Whether a point of the surface is in the Start icon's slot.
    pub fn on_start(&self, x: f64, y: f64) -> bool {
        let (ox, oy) = self.origin();
        let left = f64::from(ox + self.pad);
        self.start && (left..left + f64::from(self.slot)).contains(&x) && (f64::from(oy)..f64::from(oy + self.height)).contains(&y)
    }

    /// Horizontal centre of the icon of slot `i`.
    pub fn icon_center(&self, i: usize) -> f32 {
        self.icon_at(i).0 as f32 + self.icon as f32 / 2.0
    }

    /// The rows a frame can change (icons at any size, highlight and dots): top and height.
    pub fn band(&self) -> (i32, i32) {
        if self.top {
            // Mirrored: the icons hang down, the hold outline reaches a little further.
            let top = self.origin().1 - 1;
            let fall = self.icon_at(0).1 + (self.icon as f32 * self.peak).ceil() as i32 + (10.0 * self.zoom).round() as i32;
            let bottom = fall.max(self.origin().1 + self.height) + 1;
            return (top, bottom.min(self.surface_size().1) - top);
        }
        let rise = self.icon_at(0).1 + self.icon - (self.icon as f32 * self.peak).ceil() as i32;
        // The hold outline reaches a little above the icon.
        let rise = rise - (10.0 * self.zoom).round() as i32;
        let top = rise.min(self.origin().1 + (self.height - (34.0 * self.zoom).round() as i32) / 2) - 1;
        (top, self.origin().1 + self.height - top)
    }

    /// The app slot under a point of the surface.
    pub fn slot_at(&self, x: f64, y: f64) -> Option<usize> {
        let oy = self.origin().1;
        let (x, y) = (x - f64::from(self.apps_left()), y - f64::from(oy));
        let inside = x >= 0.0 && (0.0..f64::from(self.height)).contains(&y);
        let pinned = f64::from(self.slot * self.pins as i32);
        let x = if self.separated() && x >= pinned {
            if x < pinned + f64::from(self.sep) {
                return None;
            }
            x - f64::from(self.sep)
        } else {
            x
        };
        let slot = (x / f64::from(self.slot)) as usize;
        (inside && slot < self.apps).then_some(slot)
    }
}

/// A rounded rectangle `[x, y, w, h]` as plain ones: one per corner row and one for the rest.
pub fn rounded_rows([x, y, w, h]: [i32; 4], radius: i32) -> Vec<[i32; 4]> {
    let row = |dy: i32| {
        let dy = radius as f32 - dy as f32 - 0.5;
        (radius as f32 - ((radius * radius) as f32 - dy * dy).sqrt()).round() as i32
    };
    let mut rows: Vec<_> = (0..radius)
        .flat_map(|i| {
            let inset = row(i);
            [y + i, y + h - 1 - i].map(|top| [x + inset, top, w - inset * 2, 1])
        })
        .collect();
    rows.push([x, y + radius, w, h - radius * 2]);
    rows
}

/// How much to enlarge the pill on a screen: by the short side of its `logical` size, more
/// slowly past `LARGE_SIDE`, and never wider than the screen.
pub fn zoom(logical: (i32, i32), apps: usize, pins: usize, sides: [f32; PILLS], config: &Config) -> f32 {
    let side = logical.0.min(logical.1) as f32;
    let mut zoom = (side / REFERENCE_SIDE * (LARGE_SIDE / side).sqrt().min(1.0)).clamp(0.9, 3.0);
    zoom *= config.get(Key::BarSize) / 100.0;
    // Rounding to whole pixels makes the width uneven, so step down until it really fits.
    let fitted = |zoom| (0..PILLS).fold(Geometry::new(zoom, apps, config).pinned(pins).started(), |geo, pill| geo.with(pill, sides[pill]));
    while zoom > 0.1 && fitted(zoom).surface_size().0 > logical.0 {
        zoom -= 0.01;
    }
    zoom
}

pub fn hsl(h: f32, s: f32, l: f32) -> [f32; 3] {
    let a = s * l.min(1.0 - l);
    [0.0, 8.0, 4.0].map(|n: f32| {
        let k = (n + h / 30.0) % 12.0;
        l - a * (k - 3.0).min(9.0 - k).clamp(-1.0, 1.0)
    })
}

/// Hue in degrees of a `r,g,b` colour; `None` for greys.
pub fn hue(rgb: &str) -> Option<f32> {
    let mut parts = rgb.split(',').map(|p| p.trim().parse::<f32>().ok());
    let (r, g, b) = (parts.next()??, parts.next()??, parts.next()??);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let d = max - min;
    (d > 0.0).then(|| {
        let h = if max == r {
            (g - b) / d
        } else if max == g {
            (b - r) / d + 2.0
        } else {
            (r - g) / d + 4.0
        };
        (h * 60.0).rem_euclid(360.0)
    })
}

/// Fill the rows of `pixels`, `stride` bytes each, with `f(first row, those rows)`, over a few
/// threads when there is much to do (`area` in pixels): a core that was asleep a moment ago takes
/// several times as long as the work needs. Threads take short runs of rows in turn, as the costly
/// rows of a panel are at its top and bottom.
pub fn in_bands(pixels: &mut [u8], stride: usize, area: usize, f: impl Fn(usize, &mut [u8]) + Sync) {
    const RUN: usize = 16;
    let threads = if area > 100_000 { std::thread::available_parallelism().map_or(1, |n| n.get().min(8)) } else { 1 };
    if threads == 1 {
        return f(0, pixels);
    }
    let mut shares: Vec<Vec<(usize, &mut [u8])>> = (0..threads).map(|_| Vec::new()).collect();
    for (i, run) in pixels.chunks_mut(RUN * stride).enumerate() {
        shares[i % threads].push((i * RUN, run));
    }
    let work = |share: Vec<(usize, &mut [u8])>| share.into_iter().for_each(|(first, run)| f(first, run));
    std::thread::scope(|scope| {
        let mut shares = shares.into_iter();
        // One share is ours.
        let own = shares.next();
        for share in shares {
            let work = &work;
            scope.spawn(move || work(share));
        }
        own.into_iter().for_each(work);
    });
}

/// Signed distance from a point to a rounded rectangle `[x, y, w, h]`.
fn distance(px: f32, py: f32, [x, y, w, h]: [f32; 4], r: f32) -> f32 {
    let qx = (px - x - w / 2.0).abs() - w / 2.0 + r;
    let qy = (py - y - h / 2.0).abs() - h / 2.0 + r;
    // Not `hypot`, which is far slower, and this runs for every pixel.
    let (cx, cy) = (qx.max(0.0), qy.max(0.0));
    (cx * cx + cy * cy).sqrt() + qx.max(qy).min(0.0) - r
}

/// Source over destination, both premultiplied.
fn over(dst: &mut [f32; 4], rgb: [f32; 3], a: f32) {
    for (i, d) in dst.iter_mut().enumerate() {
        *d = if i < 3 { rgb[i] * a } else { a } + *d * (1.0 - a);
    }
}

#[derive(Clone, Copy, PartialEq)]
pub struct Look {
    /// The tint's colours, at the top and at the bottom.
    pub top: [f32; 3],
    pub bottom: [f32; 3],
    /// Mean opacity of the tint, 0 to 1.
    pub opacity: f32,
    /// Brightness of the light on the edge; 1 is the normal one.
    pub border: f32,
    /// Strength of the shadow and of the sheen; 1 is the normal one.
    pub shadow: f32,
    pub gloss: f32,
    /// The compositor blurs behind the capsule; without it the tint has to be nearly opaque.
    pub blur: bool,
}

/// A piece of glass: a rounded rectangle with its shadow, on a surface of `size`. All in logical
/// pixels; `reach` 0 leaves the shadow out.
pub struct Panel {
    pub size: (i32, i32),
    pub rect: [f32; 4],
    pub radius: f32,
    pub reach: f32,
    pub drop: f32,
    pub zoom: f32,
}

/// The pill without its icons. It only changes with its arguments, so the caller can keep it.
pub fn glass(look: &Look, geo: Geometry, scale: u32) -> Option<Pixmap> {
    let (ox, oy) = (geo.origin().0 as f32, geo.origin().1 as f32);
    let panel = Panel {
        size: geo.surface_size(),
        rect: [ox, oy, geo.width() as f32, geo.height as f32],
        radius: geo.radius as f32,
        reach: geo.reach as f32,
        drop: geo.drop as f32,
        zoom: geo.zoom,
    };
    panel.paint(look, scale)
}

impl Panel {
    pub fn paint(&self, look: &Look, scale: u32) -> Option<Pixmap> {
        let (w, h) = (self.size.0 as u32 * scale, self.size.1 as u32 * scale);
        let mut out = Pixmap::new(w, h)?;
        self.paint_into(look, scale, out.data_mut(), (w as i32, h as i32), (0, 0), false);
        Some(out)
    }

    /// Paint into a part of `dst`, `width` by `height` pixels, with the top left of this piece at
    /// `origin`. Every pixel of the piece that falls inside is written; `bgra` for `wl_shm`.
    pub fn paint_into(&self, look: &Look, scale: u32, dst: &mut [u8], into: (i32, i32), origin: (i32, i32), bgra: bool) {
        self.rows(look, scale, dst, into, origin, bgra, false);
    }

    /// `exact` works out every pixel on its own, which the shortcuts are compared against.
    #[allow(clippy::too_many_arguments)]
    fn rows(&self, look: &Look, scale: u32, dst: &mut [u8], (width_px, height_px): (i32, i32), (at_x, at_y): (i32, i32), bgra: bool, exact: bool) {
        let (w, h) = self.size;
        let s = scale as f32;
        let Panel { rect: capsule, radius, reach, drop, zoom, .. } = *self;
        let [ox, oy, width, height] = capsule;
        let shadow = [ox, oy + drop, width, height];
        // Black and white look the same either way round, so only the tint has to be swapped.
        let order = |[r, g, b]: [f32; 3]| if bgra { [b, g, r] } else { [r, g, b] };
        let (top, bottom) = (order(look.top), order(look.bottom));
        let spread = |v: f32| v.clamp(0.0, 1.0);
        let alphas = (spread(look.opacity - 0.06), spread(look.opacity + 0.06));
        // Without blur the tint has to be nearly opaque.
        let alphas = if look.blur { alphas } else { (alphas.0.max(0.92), alphas.1.max(0.92)) };
        // How strong the light on the edge is.
        let edge = 0.85 * look.border;

        let paint = |px: usize, py: usize| {
            let x = (px as f32 + 0.5) / s;
            let y = (py as f32 + 0.5) / s;
            // Coverage of a shape, antialiased over one physical pixel.
            let cover = |d: f32| (0.5 - d * s).clamp(0.0, 1.0);
            let d = distance(x, y, capsule, radius);
            let inside = cover(d);
            let mut c = [0.0_f32; 4];

            if inside < 1.0 && reach > 0.0 {
                let ds = distance(x, y, shadow, radius);
                let soft = (1.0 - (ds / reach + 0.12).clamp(0.0, 1.0)).powi(3) * 0.62;
                let tight = (1.0 - (ds / (reach * 0.22)).clamp(0.0, 1.0)).powi(2) * 0.30;
                over(&mut c, [0.0; 3], (soft + tight * 0.6) * 0.6 * (1.0 - inside) * look.shadow);
            }
            // Nothing else reaches outside the shape.
            if inside > 0.0 {
                let t = ((y - oy) / height).clamp(0.0, 1.0);
                let mix = |a: f32, b: f32| a + (b - a) * t;
                let tint = [0, 1, 2].map(|k| mix(top[k], bottom[k]));
                over(&mut c, tint, mix(alphas.0, alphas.1) * inside);

                // A sheen over the upper half.
                over(&mut c, [1.0; 3], 0.07 * (1.0 - t / 0.55).max(0.0).powi(2) * inside * look.gloss);
                // The light on the edge stops short of the inside, which is most of a panel.
                if d > -6.0 * zoom || d > -1.0 - 0.5 / s {
                    // How much this part of the edge faces the light at the top left (1) or away from it (-1).
                    let nx = x - x.clamp(ox + radius, ox + width - radius);
                    let ny = y - y.clamp(oy + radius, oy + height - radius);
                    let facing = -(nx + ny) / ((nx * nx + ny * ny).sqrt().max(0.001) * std::f32::consts::SQRT_2);
                    let (lit_side, far_side) = (facing.max(0.0), (-facing).max(0.0));
                    let along = ((x - ox) / width).clamp(0.0, 1.0);

                    // Light gathering in a thick curved edge.
                    let depth = (1.0 + d / (6.0 * zoom)).clamp(0.0, 1.0).powi(2);
                    over(&mut c, [1.0; 3], (depth * (0.05 + 0.10 * lit_side.powi(2) + 0.06 * far_side.powi(2)) * edge).min(1.0) * inside);
                    // The rim: a one pixel line just inside the edge, bright where the light catches it.
                    let glint = 0.55 * lit_side.powi(3) * (1.25 - 0.6 * along) + 0.30 * far_side.powi(3) * (0.65 + 0.6 * along);
                    over(&mut c, [1.0; 3], ((0.10 + glint) * edge).min(1.0) * (inside - cover(d + 1.0)));
                }
            }
            // Not `round`, a library call on plain x86-64, for four values of every pixel.
            c.map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8)
        };
        // Between the corners a row is one colour, except on the thin rim, whose light varies
        // along it: paint that colour once.
        let side = radius.max(6.0 * zoom) + 1.0;
        let columns = ((ox + side) * s).ceil().max(0.0) as usize..((ox + width - side) * s).floor().max(0.0) as usize;
        let rim = |py: usize| {
            let y = (py as f32 + 0.5) / s;
            (y - oy).abs() < 2.0 || (y - oy - height).abs() < 2.0
        };
        // Along the straight sides, rows a few apart differ by less than one step of colour (only
        // the slow gradient changes), so a tall panel is painted one row in eight; a stronger
        // sheen changes faster.
        let every = (8.0 / look.gloss.max(1.0)) as usize;
        let straight = ((oy + drop + radius + 1.0) * s).ceil().max(0.0) as usize..((oy + height - radius - 1.0) * s).floor().max(0.0) as usize;
        // The part of this piece that is inside `dst`, in its own pixels.
        let span = |at: i32, len: i32, into: i32| (-at).max(0).min(len) as usize..(into - at).clamp(0, len) as usize;
        let (xs, ys) = (span(at_x, w * scale as i32, width_px), span(at_y, h * scale as i32, height_px));
        if xs.is_empty() || ys.is_empty() {
            return;
        }
        let stride = width_px as usize * 4;
        let left = (at_x + xs.start as i32) as usize;
        let top = (at_y + ys.start as i32) as usize;
        in_bands(&mut dst[top * stride..(top + ys.len()) * stride], stride, xs.len() * ys.len(), |first, band| {
            let pixels = band.as_chunks_mut::<4>().0;
            let stride = stride / 4;
            for (n, py) in (ys.start + first..).take(pixels.len() / stride).enumerate() {
            let from = n * stride + left;
            if !exact && n > 0 && straight.len() > 64 && straight.contains(&py) && !(py - straight.start).is_multiple_of(every) {
                pixels.copy_within(from - stride..from - stride + xs.len(), from);
                continue;
            }
            let row = &mut pixels[from..from + xs.len()];
            let flat = if exact || rim(py) { 0..0 } else { columns.start.clamp(xs.start, xs.end)..columns.end.clamp(xs.start, xs.end) };
            let flat = flat.start..flat.end.max(flat.start);
            for px in (xs.start..flat.start).chain(flat.end.max(xs.start)..xs.end) {
                row[px - xs.start] = paint(px, py);
            }
            if !flat.is_empty() {
                row[flat.start - xs.start..flat.end - xs.start].fill(paint(flat.start, py));
            }
            }
        });
    }
}

/// An icon rasterised twice: at its resting size, which stays crisp, and at its largest, which is
/// scaled down while magnified.
pub struct Sprite {
    pub rest: Pixmap,
    pub large: Pixmap,
}

/// The neutral tile for an app without an icon.
pub fn tile(size: u32) -> Option<Pixmap> {
    let mut out = Pixmap::new(size, size)?;
    let side = size as f32;
    for (i, pixel) in out.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = ((i as u32 % size) as f32 + 0.5, (i as u32 / size) as f32 + 0.5);
        let alpha = 0.14 * (0.5 - distance(x, y, [0.0, 0.0, side, side], side * 7.0 / 26.0)).clamp(0.0, 1.0);
        *pixel = [(alpha * 255.0).round() as u8; 4];
    }
    Some(out)
}

/// Everything about one pinned app that animates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Item {
    /// Scale of the icon.
    pub size: f32,
    /// Width of the open-window mark at zoom 1; 0 with no window.
    pub dot: f32,
    /// Its colour, not premultiplied.
    pub color: [f32; 4],
    /// Opacity of the highlight that marks the active app, 0 to 1.
    pub highlight: f32,
    /// Opacity of the amber highlight of an app that asks for attention, 0 to 1.
    pub alert: f32,
    /// How much of the hold outline is drawn, 0 to 1.
    pub ring: f32,
    /// The outline's parting pop: 1 as it starts, 0 when over.
    pub pop: f32,
    /// Strength of the mark while the app is opening; 1 otherwise.
    pub pulse: f32,
    /// Opacity of the icon, for entries that just joined.
    pub appear: f32,
    /// Pixels the entry is away from its slot, sideways.
    pub shift: f32,
    /// How far a dragged icon is lifted, 0 to 1.
    pub lift: f32,
}

impl Item {
    pub const REST: Item = Item { size: 1.0, dot: 0.0, color: [1.0, 1.0, 1.0, 0.0], highlight: 0.0, alert: 0.0, ring: 0.0, pop: 0.0, pulse: 1.0, appear: 1.0, shift: 0.0, lift: 0.0 };

    /// The mark for an app with `open` windows, on top of its icon size.
    pub fn marked(size: f32, open: usize, active: bool, attention: bool, accent: [f32; 3]) -> Item {
        let tint = |c: [f32; 3], a| [c[0], c[1], c[2], a];
        let (dot, color) = match (open, active, attention) {
            (0, ..) => (0.0, Item::REST.color),
            (_, true, _) => (16.0, tint(accent, 1.0)),
            (n, _, true) => (if n > 1 { 9.0 } else { 4.0 }, tint(AMBER, 1.0)),
            (n, ..) => (if n > 1 { 9.0 } else { 4.0 }, [1.0, 1.0, 1.0, 0.42]),
        };
        let on = |yes: bool| if yes && open > 0 { 1.0 } else { 0.0 };
        // The active app wins, as with the mark.
        Item { size, dot, color, highlight: on(active), alert: on(attention && !active), ..Item::REST }
    }

    /// One animation step towards `to`.
    pub fn toward(self, to: Item, step: impl Fn(f32, f32) -> f32) -> Item {
        Item {
            size: step(self.size, to.size),
            dot: step(self.dot, to.dot),
            color: std::array::from_fn(|i| step(self.color[i], to.color[i])),
            highlight: step(self.highlight, to.highlight),
            alert: step(self.alert, to.alert),
            // Filling follows the clock exactly; taking it back is eased.
            ring: if to.ring >= self.ring { to.ring } else { step(self.ring, to.ring) },
            pop: step(self.pop, to.pop),
            pulse: to.pulse,
            appear: step(self.appear, to.appear),
            // A lifted icon stays with the pointer; in pixels, so scaled for the same snap.
            shift: if to.lift > 0.0 { to.shift } else { crate::launcher::magnify::pixels(self.shift, to.shift, &step) },
            lift: step(self.lift, to.lift),
        }
    }
}

/// How bright a colour looks, 0 to 1.
pub fn luma([r, g, b]: [f32; 3]) -> f32 {
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// Make an accent readable on the dark glass by mixing white into it.
pub fn readable(mut rgb: [f32; 3]) -> [f32; 3] {
    while luma(rgb) < 0.45 {
        rgb = rgb.map(|v| v + (1.0 - v) * 0.1);
    }
    rgb
}

/// `r,g,b` of a KDE colour.
pub fn rgb(text: &str) -> Option<[f32; 3]> {
    let mut parts = text.split(',').map(|p| p.trim().parse::<f32>().ok().map(|v| v / 255.0));
    Some([parts.next()??, parts.next()??, parts.next()??])
}

/// Blend a rounded rectangle, given in physical pixels, over premultiplied pixels.
pub fn fill(target: &mut PixmapMut, rect: [f32; 4], radius: f32, color: [f32; 4]) {
    ring(target, rect, radius, f32::INFINITY, color);
}

/// Like [`fill`], but only a line of `width` just inside the edge.
pub fn ring(target: &mut PixmapMut, rect: [f32; 4], radius: f32, width: f32, [r, g, b, a]: [f32; 4]) {
    let (w, h) = (target.width() as usize, target.height() as usize);
    let [x, y, rw, rh] = rect;
    if a <= 0.0 || rw <= 0.0 || rh <= 0.0 {
        return;
    }
    let data = target.data_mut();
    for py in (y.floor().max(0.0) as usize)..((y + rh).ceil().max(0.0) as usize).min(h) {
        for px in (x.floor().max(0.0) as usize)..((x + rw).ceil().max(0.0) as usize).min(w) {
            let d = distance(px as f32 + 0.5, py as f32 + 0.5, rect, radius.min(rw / 2.0).min(rh / 2.0));
            let cover = (0.5 - d).clamp(0.0, 1.0) - (0.5 - d - width).clamp(0.0, 1.0);
            let alpha = a * cover;
            let pixel = &mut data[(py * w + px) * 4..][..4];
            for (channel, source) in pixel.iter_mut().zip([r, g, b, 1.0]) {
                *channel = (source * alpha * 255.0 + f32::from(*channel) * (1.0 - alpha)).round() as u8;
            }
        }
    }
}

/// Copy one row of a capsule with its shadow into a narrower or wider one, keeping both ends and
/// dropping or repeating nothing but the middle. Spans are `(left, width)` in pixels, the source's
/// never narrower than the target's.
pub fn narrow(from: &[u8], to: &mut [u8], (from_left, from_width): (i32, i32), (to_left, to_width): (i32, i32)) {
    let width = to_width.min(from_width).max(0);
    let head = width / 2;
    let copy = |to: &mut [u8], a: i32, b: i32, n: i32| to[b as usize * 4..][..n as usize * 4].copy_from_slice(&from[a as usize * 4..][..n as usize * 4]);
    copy(to, from_left, to_left, head);
    copy(to, from_left + from_width - (width - head), to_left + head, width - head);
}

/// The outline around a held icon: `amount` of a rounded square, clockwise from the top.
fn outline(target: &mut PixmapMut, [x, y, side]: [f32; 3], radius: f32, width: f32, amount: f32, [r, g, b, a]: [f32; 4]) {
    let k = radius * 0.5523;
    let (right, bottom, middle) = (x + side, y + side, x + side / 2.0);
    let mut path = PathBuilder::new();
    path.move_to(middle, y);
    path.line_to(right - radius, y);
    path.cubic_to(right - radius + k, y, right, y + radius - k, right, y + radius);
    path.line_to(right, bottom - radius);
    path.cubic_to(right, bottom - radius + k, right - radius + k, bottom, right - radius, bottom);
    path.line_to(x + radius, bottom);
    path.cubic_to(x + radius - k, bottom, x, bottom - radius + k, x, bottom - radius);
    path.line_to(x, y + radius);
    path.cubic_to(x, y + radius - k, x + radius - k, y, x + radius, y);
    path.close();
    let Some(path) = path.finish() else { return };
    let length = 4.0 * (side - 2.0 * radius) + std::f32::consts::TAU * radius;
    let mut paint = Paint::default();
    paint.set_color_rgba8((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8, (a * 255.0) as u8);
    paint.anti_alias = true;
    let mut stroke = Stroke { width, line_cap: LineCap::Round, ..Default::default() };
    if amount < 1.0 {
        stroke.dash = StrokeDash::new(vec![(amount * length).max(0.01), length * 2.0], 0.0);
    }
    target.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}

/// The colour of an app that asks for attention.
const AMBER: [f32; 3] = [0.984, 0.749, 0.141];

/// The soft square behind the icon centred at `center`, in `color` as the target has it.
fn highlight(target: &mut PixmapMut, geo: &Geometry, center: f32, color: [f32; 4], scale: u32, dy: i32) {
    if color[3] <= 0.0 {
        return;
    }
    let (s, z) = (scale as f32, geo.zoom);
    let (w, h) = ((38.0 * z).round(), (34.0 * z).round());
    let down = ((geo.height as f32 - h) / 2.0).floor();
    let down = if geo.top { geo.height as f32 - h - down } else { down };
    let mut rect = [center - w / 2.0, geo.origin().1 as f32 + down, w, h].map(|v| v * s);
    rect[1] += dy as f32;
    fill(target, rect, 11.0 * z * s, color);
}

/// Smooth's Start mark, four rounded dots: two in the accent and two in a lighter tint of it.
/// Drawn at the size it is shown, so it is sharp however far it is magnified.
pub fn start(target: &mut PixmapMut, geo: Geometry, item: &Item, accent: [f32; 3], scale: u32, bgr: bool, dy: i32) {
    let (s, z) = (scale as f32, geo.zoom);
    let center = geo.start_center();
    highlight(target, &geo, center, [1.0, 1.0, 1.0, 0.08 * item.highlight], scale, dy);
    let side = geo.icon as f32 * item.size;
    let [_, y, _, icon] = geo.start_rect();
    let top = if geo.top { y as f32 } else { (y + icon) as f32 - side };
    let (cx, cy) = (center, top + side / 2.0);
    let (dot, half) = (side * 0.34, z * item.size);
    let light = accent.map(|v| v + (1.0 - v) * 0.55);
    for (dx, dy_) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
        let [r, g, b] = if dx * dy_ > 0.0 { accent } else { light };
        let color = if bgr { [b, g, r, 1.0] } else { [r, g, b, 1.0] };
        let x = cx + if dx < 0.0 { -half - dot } else { half };
        let y = cy + if dy_ < 0.0 { -half - dot } else { half };
        let mut rect = [x, y, dot, dot].map(|v| v * s);
        rect[1] += dy as f32;
        fill(target, rect, dot * 0.38 * s, color);
    }
}

/// Draw the separator, highlights, icons, window marks and hold outlines over the glass. Icons
/// grow up from their bottom edge, or down from the top one. `bgr` tells that the target's red and blue are swapped.
#[allow(clippy::too_many_arguments)]
pub fn items<'a>(target: &mut PixmapMut, geo: Geometry, entries: impl Iterator<Item = (Option<&'a Sprite>, &'a Item)>, accent: [f32; 3], scale: u32, bgr: bool, dy: i32, after: usize) {
    let s = scale as f32;
    let z = geo.zoom;
    let order = |[r, g, b, a]: [f32; 4]| if bgr { [b, g, r, a] } else { [r, g, b, a] };
    let oy = geo.origin().1;
    if geo.separated() {
        // `after` differs from the pins while a drag is about to add one.
        let x = (geo.apps_left() + geo.slot * after as i32) as f32 + geo.sep as f32 / 2.0;
        let h = (22.0 * z).round();
        let mut rect = [x - z / 2.0, oy as f32 + (geo.height as f32 - h) / 2.0, z, h].map(|v| v * s);
        rect[1] += dy as f32;
        fill(target, rect, 0.0, [1.0, 1.0, 1.0, 0.2]);
    }
    let mut entries: Vec<_> = entries.enumerate().collect();
    // A dragged icon goes over the others.
    entries.sort_by(|a, b| a.1.1.lift.total_cmp(&b.1.1.lift));
    for (i, (sprite, item)) in entries {
        let center = geo.icon_center(i) + item.shift;
        highlight(target, &geo, center, [1.0, 1.0, 1.0, 0.08 * item.highlight], scale, dy);
        let [r, g, b] = AMBER;
        highlight(target, &geo, center, order([r, g, b, 0.28 * item.alert]), scale, dy);
        let (x, y) = geo.icon_at(i);
        let paint = PixmapPaint { quality: FilterQuality::Bicubic, opacity: item.appear, ..Default::default() };
        let size = item.size * (1.0 + 0.12 * item.lift);
        // Where the top of an icon `side` high is: it grows away from the screen edge.
        let hang = |side: f32| if geo.top { y as f32 } else { (y + geo.icon) as f32 - side };
        if item.lift > 0.0 {
            // A soft shadow under the lifted icon.
            let side = geo.icon as f32 * size;
            let top = hang(side);
            for spread in [6.0, 4.0, 2.0] {
                let grow = spread * z;
                let mut rect = [center - side / 2.0 - grow / 2.0, top + 2.0 * z, side + grow, side + grow / 2.0].map(|v| v * s);
                rect[1] += dy as f32;
                fill(target, rect, 10.0 * z * s, [0.0, 0.0, 0.0, 0.09 * item.lift]);
            }
        }
        if let Some(sprite) = sprite {
            if size == 1.0 {
                let (x, y) = ((x + item.shift.round() as i32) * scale as i32, y * scale as i32 + dy);
                target.draw_pixmap(x, y, sprite.rest.as_ref(), &paint, Transform::identity(), None);
            } else {
                let size = geo.icon as f32 * size * s;
                let left = center * s - size / 2.0;
                let top = hang(size / s) * s + dy as f32;
                let k = size / sprite.large.width() as f32;
                target.draw_pixmap(0, 0, sprite.large.as_ref(), &paint, Transform::from_row(k, 0.0, 0.0, k, left, top), None);
            }
        }
        if item.dot > 0.0 {
            let (w, h) = (item.dot * z, 3.4 * z);
            let middle = if geo.top { oy as f32 + 4.2 * z } else { (oy + geo.height) as f32 - 4.2 * z };
            let mut rect = [center - w / 2.0, middle - h / 2.0, w, h].map(|v| v * s);
            rect[1] += dy as f32;
            let mut color = item.color;
            color[3] *= item.pulse;
            fill(target, rect, h * s / 2.0, order(color));
        }
        if item.ring > 0.0 || item.pop > 0.0 {
            let icon = geo.icon as f32 * item.size;
            let grow = if item.pop > 0.0 { (1.0 - item.pop) * 4.0 * z } else { 0.0 };
            let side = icon + 5.0 * z + grow * 2.0;
            let middle = hang(icon) + icon / 2.0;
            let square = [(center - side / 2.0) * s, (middle - side / 2.0) * s + dy as f32, side * s];
            let (amount, alpha) = if item.pop > 0.0 { (1.0, item.pop) } else { (item.ring, 1.0) };
            outline(target, square, 8.0 * z * s, 2.0 * z * s, amount, order([accent[0], accent[1], accent[2], alpha]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAPTOP: (i32, i32) = (1920, 1200);
    const OMEN: (i32, i32) = (2560, 1440);

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.01
    }

    fn fitted(screen: (i32, i32), apps: usize, config: &Config) -> f32 {
        zoom(screen, apps, apps, [0.0; PILLS], config)
    }

    #[test]
    fn the_pill_follows_the_screen_and_grows_slower_on_a_large_one() {
        for bar_size in [100.0, 115.0] {
            let mut config = Config::default();
            config.set(Key::BarSize, bar_size);
            // The laptop keeps what its 344 mm gave it at 105 dpi.
            let before = Geometry::new(1920.0 / (344.0 / 25.4) / 105.0 * bar_size / 100.0, 13, &config);
            let laptop = Geometry::new(fitted(LAPTOP, 13, &config), 13, &config);
            assert_eq!(Geometry { zoom: before.zoom, ..laptop }, before);
            assert!(near(fitted(OMEN, 13, &config), 1.48 * bar_size / 100.0));
        }
        let config = Config::default();
        assert!(near(fitted((1920, 1080), 13, &config), 1.215));
        // Upright, it is the short side still.
        assert!(near(fitted((1440, 2560), 13, &config), 1.48));
        assert!(near(fitted((1366, 768), 13, &config), 0.9));
        assert!(near(fitted((3840, 2160), 13, &config), 1.81));
    }

    #[test]
    fn zoom_shrinks_until_the_pill_fits() {
        let z = fitted((800, 600), 30, &Config::default());
        assert!(z < 0.9);
        assert!(Geometry::new(z, 30, &Config::default()).surface_size().0 <= 800);
    }

    #[test]
    fn region_stays_inside_the_capsule_and_fills_its_middle() {
        for (z, apps) in [(0.6, 30), (0.9, 1), (1.0, 13), (1.04, 13), (1.35, 13), (1.6, 13)] {
            let geo = Geometry::new(z, apps, &Config::default());
            assert_eq!(geo.radius, (12.0 * z).round() as i32);
            let (w, h, r) = (geo.width() as f32, geo.height as f32, geo.radius as f32);
            let (ox, oy) = geo.origin();
            let mut covered = vec![0; geo.height as usize];
            for [x, y, rw, rh] in geo.capsule_rows() {
                for y in y..y + rh {
                    let cy = (y - oy) as f32 + 0.5;
                    for px in [x, x + rw - 1] {
                        let cx = (px - ox) as f32 + 0.5;
                        let off = (cx - cx.clamp(r, w - r)).hypot(cy - cy.clamp(r, h - r));
                        assert!(off <= r, "{px},{y} is outside at {z}");
                    }
                    covered[(y - oy) as usize] += 1;
                }
                if y == oy + geo.radius {
                    assert_eq!((x, rw), (ox, geo.width()), "the middle is full width");
                }
            }
            assert!(covered.iter().all(|&n| n == 1), "every row once at {z}");
        }
    }

    #[test]
    fn settings_never_push_an_icon_out_of_its_place() {
        let extremes = |key: Key| [key.spec().min, key.spec().max, Config::default().get(key)];
        for zoom in [0.6, 0.9, 1.04, 1.35, 1.6, 2.4] {
            for icon in extremes(Key::IconSize) {
                for strength in extremes(Key::Strength) {
                    for (radius, gap) in [(0.0, 0.0), (20.0, 24.0)] {
                        let mut config = Config::default();
                        for (key, value) in [(Key::IconSize, icon), (Key::Strength, strength), (Key::Radius, radius), (Key::Gap, gap)] {
                            config.set(key, value);
                        }
                        let geo = Geometry::new(zoom, 3, &config);
                        let (x, y) = geo.icon_at(0);
                        let largest = (geo.icon as f32 * geo.peak).ceil() as i32;
                        assert!(largest <= geo.slot, "{geo:?}");
                        assert!(y >= geo.origin().1 && x >= geo.origin().0, "{geo:?}");
                        assert!(y + geo.icon <= geo.origin().1 + geo.height - (7.0 * zoom).round() as i32, "{geo:?}");
                        assert!(y + geo.icon >= largest, "clipped at the top: {geo:?}");
                        assert!(geo.radius * 2 <= geo.height);
                    }
                }
            }
        }
    }

    #[test]
    fn side_pills_are_smaller_and_in_the_bar_keep_its_height() {
        let bar = Geometry::new(1.0, 3, &Config::default()).leading(180.0).tailing(160.0);
        assert_eq!((bar.clock_width(), bar.tail_width()), (144, 128));
        let (apart, held) = (bar.side(true), bar.side(false));
        assert_eq!((apart.height, apart.radius, held.height, held.radius), (32, 10, 40, 12));
        for side in [apart, held] {
            assert_eq!((side.zoom, side.clock_width(), side.tail_width()), (0.8, 144, 128));
            assert_eq!((side.gap, side.reach, side.drop), (bar.gap, bar.reach, bar.drop));
        }
    }

    #[test]
    fn a_top_pill_mirrors_inside_the_capsule() {
        for zoom in [0.6, 1.0, 1.35, 2.4] {
            let below = Geometry::new(zoom, 3, &Config::default());
            let above = Geometry { top: true, ..below };
            let oy = below.origin().1;
            assert_eq!(above.icon_at(0).1 - oy, oy + below.height - below.icon_at(0).1 - below.icon);
            let (top, height) = above.band();
            let largest = (above.icon as f32 * above.peak).ceil() as i32;
            assert!(top < oy && top + height >= above.icon_at(0).1 + largest && top + height <= above.surface_size().1);
        }
    }

    #[test]
    fn the_edge_and_the_slide_mirror_for_the_top() {
        let below = Geometry::new(1.0, 3, &Config::default());
        let above = Geometry { top: true, ..below };
        let (oy, h) = (below.origin().1, below.surface_size().1);
        assert_eq!((below.edge(), above.edge()), (oy + below.height + below.gap, oy - below.gap));
        for geo in [below, above] {
            // Slid all the way, no row is both inside the surface's picture and on the screen.
            let rows = geo.rows(geo.travel(), 1, h);
            assert!(rows.start.max(geo.travel()) >= rows.end.min(h + geo.travel()), "{geo:?}");
            assert_eq!(geo.rows(0, 1, h), 0..h);
        }
        assert_eq!((below.strip(2), above.strip(2)), ((below.edge() - 2, 2), (above.edge(), 2)));
        assert_eq!((below.clip(0, h), above.clip(0, h)), ((0, below.edge()), (above.edge(), h)));
    }

    #[test]
    fn a_side_aligned_capsule_keeps_that_side_while_its_width_changes() {
        let geo = Geometry { room: 900, ..Geometry::new(1.0, 3, &Config::default()).leading(180.0) };
        let wider = Geometry { extra: 40, ..geo };
        let left = |g: Geometry| Geometry { align: Align::Left, ..g };
        let right = |g: Geometry| Geometry { align: Align::Right, ..g };
        assert_eq!(left(geo).origin().0, geo.reach + geo.before());
        assert_eq!(left(geo).origin(), left(wider).origin());
        assert_eq!(right(geo).origin().0 + geo.width(), 900 - geo.reach);
        assert_eq!(right(wider).origin().0 + wider.width(), 900 - geo.reach);
    }

    #[test]
    fn default_settings_keep_the_sizes() {
        let geo = Geometry::new(1.35, 13, &Config::default());
        assert_eq!((geo.height, geo.slot, geo.icon, geo.radius, geo.gap, geo.peak), (54, 57, 35, 16, 11, 1.5));
        assert_eq!(geo.icon_at(0).1 - geo.origin().1, 8);
        let mut bigger = Config::default();
        bigger.set(Key::BarSize, 150.0);
        assert!(fitted(LAPTOP, 13, &bigger) > 2.0);
    }

    #[test]
    fn an_empty_bar_keeps_one_slot() {
        let geo = Geometry::new(1.0, 0, &Config::default()).pinned(0);
        assert_eq!(geo.width(), geo.pad * 2 + geo.slot);
        assert_eq!(geo.slot_at(f64::from(geo.origin().0 + 10), f64::from(geo.origin().1 + 1)), None);
    }

    #[test]
    fn a_separator_sets_the_unpinned_entries_apart() {
        let config = Config::default();
        let plain = Geometry::new(1.0, 5, &config);
        let geo = plain.pinned(3);
        assert_eq!(geo.width(), plain.width() + geo.sep);
        assert_eq!(Geometry::new(1.0, 3, &config).pinned(3).width(), plain.width() - 2 * plain.slot, "none without unpinned");
        let (ox, oy) = geo.origin();
        let slot = |x: i32| geo.slot_at(f64::from(x), f64::from(oy + 1));
        let edge = ox + geo.pad + geo.slot * 3;
        assert_eq!(slot(edge - 1), Some(2));
        assert_eq!(slot(edge + 1), None, "the gap");
        assert_eq!(slot(edge + geo.sep + 1), Some(3));
        assert_eq!(geo.icon_center(3) - geo.icon_center(2), (geo.slot + geo.sep) as f32);
        // Room to grow keeps the capsule centred.
        let wide = Geometry { room: 1000, ..geo };
        assert_eq!(wide.surface_size().0, 1000);
        assert_eq!(wide.origin().0, (1000 - wide.width()) / 2);
    }

    #[test]
    fn the_time_pill_and_the_bar_are_centred_together() {
        let geo = Geometry::new(1.0, 3, &Config::default()).leading(180.0);
        let [x, y, w, h] = geo.rect(CLOCK);
        let (ox, oy) = geo.origin();
        assert_eq!((w, h, y, ox - x - w), (144, geo.height, oy, 8));
        assert_eq!(x, geo.surface_size().0 - (ox + geo.width()), "same room either side");
        assert_eq!(geo.slot_at(f64::from(x + 1), f64::from(y + 1)), None);
    }

    /// The system's look at `hue`.
    fn look(hue: f32, opacity: f32) -> Look {
        let [top, bottom] = crate::paint::theme::tints(hue, &Config::default());
        Look { top, bottom, opacity, border: 1.0, shadow: 1.0, gloss: 1.0, blur: true }
    }

    #[test]
    fn the_shortcuts_paint_what_painting_every_pixel_would() {
        let look = look(250.0, 0.6);
        // The strongest the settings go: the shortcuts must hold there too.
        let mut config = Config::default();
        for (key, value) in [(Key::BackgroundCustom, 1.0), (Key::BackgroundHue, 60.0), (Key::BackgroundSaturation, 100.0), (Key::BackgroundBrightness, 40.0)] {
            config.set(key, value);
        }
        let [top, bottom] = crate::paint::theme::tints(0.0, &config);
        let strong = Look { top, bottom, opacity: 0.95, shadow: 1.5, gloss: 2.0, ..look };
        for (look, (w, h, radius, zoom, scale)) in [(212.0, 48.0, 12.0, 1.0, 1), (330.0, 90.5, 15.5, 1.15, 2), (440.0, 300.0, 22.0, 1.15, 1), (506.0, 712.25, 25.3, 1.15, 1)].into_iter().flat_map(|size| [(look, size), (strong, size), (Look { gloss: 1.0, ..strong }, size)]) {
            let panel = Panel { size: (w as i32 + 70, h as i32 + 70), rect: [34.0, 28.25, w, h], radius, reach: 34.0, drop: 6.0, zoom };
            let fast = panel.paint(&look, scale).unwrap();
            let mut exact = vec![0; fast.data().len()];
            panel.rows(&look, scale, &mut exact, (fast.width() as i32, fast.height() as i32), (0, 0), false, true);
            let worst = fast.data().iter().zip(&exact).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            assert!(worst <= 2, "{w}x{h}: {worst}");
        }
    }

    #[test]
    fn bands_reach_every_row_once() {
        for (rows, area) in [(1, 0), (5, 200_000), (16, 200_000), (333, 200_000)] {
            let mut pixels = vec![0_u8; rows * 8];
            super::in_bands(&mut pixels, 8, area, |first, band| {
                for (row, bytes) in (first..).zip(band.chunks_mut(8)) {
                    bytes.iter_mut().for_each(|b| *b += 1 + (row % 100) as u8);
                }
            });
            assert!(pixels.chunks(8).enumerate().all(|(row, b)| b == [1 + (row % 100) as u8; 8]), "{rows}");
        }
    }

    #[test]
    fn painting_into_a_larger_buffer_clips_and_swaps() {
        let look = look(30.0, 0.6);
        let panel = Panel { size: (100, 120), rect: [20.0, 16.0, 60.0, 90.0], radius: 12.0, reach: 14.0, drop: 4.0, zoom: 1.0 };
        let whole = panel.paint(&look, 1).unwrap();
        for (x, y) in [(5, 7), (-30, -40), (70, 90), (200, 0)] {
            let mut dst = vec![9_u8; 140 * 150 * 4];
            panel.paint_into(&look, 1, &mut dst, (140, 150), (x, y), true);
            for (i, p) in dst.as_chunks::<4>().0.iter().enumerate() {
                let (px, py) = ((i % 140) as i32 - x, (i / 140) as i32 - y);
                if (0..100).contains(&px) && (0..120).contains(&py) {
                    let [r, g, b, a] = whole.data()[((py * 100 + px) * 4) as usize..][..4] else { unreachable!() };
                    // A row copied from the one above may start elsewhere when clipped.
                    let close = |a: u8, b: u8| a.abs_diff(b) <= 2;
                    assert!(close(p[0], b) && close(p[1], g) && close(p[2], r) && close(p[3], a), "{px},{py} at {x},{y}");
                } else {
                    assert_eq!(*p, [9; 4], "outside the piece at {x},{y}");
                }
            }
        }
    }

    #[test]
    fn the_flat_middle_is_painted_as_the_pixels_around_it() {
        let look = look(250.0, 0.5);
        let panel = Panel { size: (300, 200), rect: [20.0, 20.0, 260.0, 160.0], radius: 22.0, reach: 20.0, drop: 4.0, zoom: 1.0 };
        let out = panel.paint(&look, 1).unwrap();
        // The edge of the filled span against the pixel before it, which is painted on its own.
        // The copied rows stay within a step of their own colour.
        for y in 70..150 {
            let (a, b) = (out.pixel(150, y).unwrap(), out.pixel(150, y + 1).unwrap());
            assert!(a.alpha().abs_diff(b.alpha()) <= 2 && a.green().abs_diff(b.green()) <= 2, "{y}");
        }
        // Rows in the shadow, the lit edge and the middle; the first filled column is 43.
        for y in [10, 25, 50, 100, 176, 190] {
            assert_eq!(out.pixel(43, y), out.pixel(42, y), "{y}");
            assert_eq!(out.pixel(257, y), out.pixel(150, y), "{y}");
        }
    }

    #[test]
    fn narrowing_keeps_both_ends() {
        let from: Vec<u8> = (0..10).flat_map(|i| [i; 4]).collect();
        let mut to = vec![0; 40];
        narrow(&from, &mut to, (1, 8), (2, 6));
        assert_eq!(to.iter().step_by(4).copied().collect::<Vec<_>>(), [0, 0, 1, 2, 3, 6, 7, 8, 0, 0]);
    }
}

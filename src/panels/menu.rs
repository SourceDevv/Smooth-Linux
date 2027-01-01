//! The right-click menu: a popup beside a pill with a row per entry.
use crate::{paint::draw, paint::text::Font, paint::ui};
use resvg::tiny_skia::{FillRule, LineCap, Paint, PathBuilder, Pixmap, Stroke, Transform};
use smithay_client_toolkit::shell::xdg::popup::Popup;
use wayland_protocols::ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Pin,
    Unpin,
    Settings,
    /// Every window of the app.
    Close,
}

impl Action {
    fn label(self) -> &'static str {
        match self {
            Action::Pin => "Pin to taskbar",
            Action::Unpin => "Unpin from taskbar",
            Action::Settings => "Settings",
            Action::Close => "Close app",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Entry {
    pub action: Action,
    pub enabled: bool,
}

/// The rows for a right click on an app, given as `(pinned, can be pinned, has windows)`, or on
/// the bar itself.
pub fn entries(app: Option<(bool, bool, bool)>) -> Vec<Entry> {
    let enabled = |action| Entry { action, enabled: true };
    let pin = app.map(|(pinned, pinnable, _)| Entry { action: if pinned { Action::Unpin } else { Action::Pin }, enabled: pinned || pinnable });
    let close = app.is_some_and(|app| app.2).then(|| enabled(Action::Close));
    pin.into_iter().chain([enabled(Action::Settings)]).chain(close).collect()
}

/// The card and its shadow, in logical pixels.
#[derive(Clone, Copy)]
pub struct Layout {
    pub width: i32,
    pub height: i32,
    /// Room around the card for its shadow.
    pub margin: i32,
    pub zoom: f32,
    rows: usize,
    /// The row a line is drawn above.
    separator: Option<usize>,
}

impl Layout {
    fn new(label: i32, entries: &[Entry], zoom: f32) -> Layout {
        let px = |v: f32| (v * zoom).round() as i32;
        let separator = entries.iter().position(|e| e.action == Action::Close);
        let rows = entries.len();
        let line = if separator.is_some() { px(ui::MENU_SEPARATOR) } else { 0 };
        let height = px(ui::MENU_PAD) * 2 + px(ui::MENU_ROW) * rows as i32 + line;
        // The icon column, the label and as much room after it as before the icon.
        let width = (px(ui::MENU_PAD) * 2 + px(LABEL) + label + px(14.0)).max(px(128.0));
        Layout { width, height, margin: px(12.0), zoom, rows, separator }
    }

    pub fn size(&self) -> (i32, i32) {
        (self.width + self.margin * 2, self.height + self.margin * 2)
    }

    /// Row `i` as `[x, y, w, h]` in the surface.
    pub fn row(&self, i: usize) -> [i32; 4] {
        let px = |v: f32| (v * self.zoom).round() as i32;
        let (pad, height) = (px(ui::MENU_PAD), px(ui::MENU_ROW));
        let below = if self.separator.is_some_and(|s| i >= s) { px(ui::MENU_SEPARATOR) } else { 0 };
        [self.margin + pad, self.margin + pad + height * i as i32 + below, self.width - pad * 2, height]
    }

    pub fn row_at(&self, x: f64, y: f64) -> Option<usize> {
        (0..self.rows).find(|&i| {
            let [rx, ry, rw, rh] = self.row(i).map(f64::from);
            (rx..rx + rw).contains(&x) && (ry..ry + rh).contains(&y)
        })
    }
}

/// Where the icons and the labels of the rows are, from their left.
const ICON: f32 = 13.0;
const LABEL: f32 = 26.0;

/// Size the menu for its labels and draw the icons and the text. The font is only needed here.
pub fn content(font: Option<&Font>, zoom: f32, scale: u32, entries: &[Entry]) -> Option<(Layout, Pixmap)> {
    let size = ui::MENU_TEXT * zoom;
    let widest = entries.iter().map(|e| font.map_or(0.0, |f| f.width(e.action.label(), size))).fold(0.0, f32::max);
    let layout = Layout::new(widest.ceil() as i32, entries, zoom);
    let (w, h) = layout.size();
    let mut out = Pixmap::new(w as u32 * scale, h as u32 * scale)?;
    let s = scale as f32;
    for (i, entry) in entries.iter().enumerate() {
        let [x, y, _, height] = layout.row(i);
        let middle = (y as f32 + height as f32 / 2.0) * s;
        let alpha = if entry.enabled { 0.92 } else { 0.35 };
        icon(&mut out, entry.action, (x as f32 + ICON * zoom) * s, middle, 0.85 * zoom * s, alpha);
        if let Some(font) = font {
            font.draw(&mut out.as_mut(), entry.action.label(), (x as f32 + LABEL * zoom) * s, middle, size * s, [1.0, 1.0, 1.0, alpha]);
        }
    }
    Some((layout, out))
}

/// About 12 logical pixels across, centred on `(x, y)`; `z` is physical pixels per unit.
fn icon(out: &mut Pixmap, action: Action, x: f32, y: f32, z: f32, alpha: f32) {
    let mut paint = Paint::default();
    paint.set_color_rgba8(255, 255, 255, (alpha * 255.0) as u8);
    paint.anti_alias = true;
    let mut path = PathBuilder::new();
    if action == Action::Settings {
        // A gear with eight teeth and a hole.
        let radius = 6.0 * z;
        for tooth in 0..8 {
            let at = tooth as f32 * std::f32::consts::FRAC_PI_4;
            for (i, (turn, r)) in [(-0.28, 0.74), (-0.17, 1.0), (0.17, 1.0), (0.28, 0.74)].into_iter().enumerate() {
                let (sin, cos) = (at + turn).sin_cos();
                let (px, py) = (x + cos * radius * r, y + sin * radius * r);
                if tooth == 0 && i == 0 { path.move_to(px, py) } else { path.line_to(px, py) }
            }
        }
        path.close();
        path.push_circle(x, y, radius * 0.34);
        if let Some(path) = path.finish() {
            out.fill_path(&path, &paint, FillRule::EvenOdd, Transform::identity(), None);
        }
        return;
    }
    if action == Action::Close {
        for (from, to) in [((-4.5, -4.5), (4.5, 4.5)), ((4.5, -4.5), (-4.5, 4.5))] {
            path.move_to(x + from.0 * z, y + from.1 * z);
            path.line_to(x + to.0 * z, y + to.1 * z);
        }
        if let Some(path) = path.finish() {
            let stroke = Stroke { width: 1.3 * z, line_cap: LineCap::Round, ..Default::default() };
            out.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
        }
        return;
    }
    // A push pin: the head, its collar and the needle.
    let mut line = |points: &[(f32, f32)]| {
        for (i, &(dx, dy)) in points.iter().enumerate() {
            if i == 0 { path.move_to(x + dx * z, y + dy * z) } else { path.line_to(x + dx * z, y + dy * z) }
        }
    };
    line(&[(-3.5, -5.5), (3.5, -5.5)]);
    line(&[(-2.5, -5.5), (-2.5, -1.0), (-4.5, 1.5), (4.5, 1.5), (2.5, -1.0), (2.5, -5.5)]);
    line(&[(0.0, 1.5), (0.0, 6.0)]);
    if action == Action::Unpin {
        line(&[(-5.5, -5.5), (5.5, 5.5)]);
    }
    if let Some(path) = path.finish() {
        let stroke = Stroke { width: 1.3 * z, line_cap: LineCap::Round, ..Default::default() };
        out.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

/// The whole menu, in RGBA.
pub fn render(layout: Layout, content: &Pixmap, look: &draw::Look, scale: u32, hover: Option<usize>) -> Option<Pixmap> {
    let m = layout.margin as f32;
    let panel = draw::Panel {
        size: layout.size(),
        rect: [m, m, layout.width as f32, layout.height as f32],
        radius: ui::MENU_RADIUS * layout.zoom,
        reach: m,
        drop: 3.0 * layout.zoom,
        zoom: layout.zoom,
    };
    // Denser than the pill, so the text stays readable over anything.
    let look = draw::Look { opacity: look.opacity.max(0.62), ..*look };
    let mut out = panel.paint(&look, scale)?;
    let s = scale as f32;
    draw::ring(&mut out.as_mut(), panel.rect.map(|v| v * s), panel.radius * s, s, [1.0, 1.0, 1.0, 0.12]);
    if let Some(i) = hover {
        let rect = layout.row(i).map(|v| v as f32 * s);
        draw::fill(&mut out.as_mut(), rect, ui::MENU_HOVER_RADIUS * layout.zoom * s, [1.0, 1.0, 1.0, 0.11]);
    }
    if let Some(i) = layout.separator {
        let [_, y, ..] = layout.row(i);
        let line = y as f32 - (ui::MENU_SEPARATOR * layout.zoom / 2.0).round();
        draw::fill(&mut out.as_mut(), [m * s, line * s, layout.width as f32 * s, s], 0.0, [1.0, 1.0, 1.0, 0.12]);
    }
    out.draw_pixmap(0, 0, content.as_ref(), &Default::default(), Transform::identity(), None);
    Some(out)
}

pub struct Menu {
    pub popup: Popup,
    pub effect: Option<ExtBackgroundEffectSurfaceV1>,
    pub layout: Layout,
    pub content: Pixmap,
    pub entries: Vec<Entry>,
    /// The app it was opened on.
    pub key: Option<String>,
    pub scale: u32,
    pub hover: Option<usize>,
    /// The row the button went down on.
    pub pressed: Option<usize>,
    pub configured: bool,
    /// The pill whose own surface it hangs from, when not the bar's.
    pub side: Option<usize>,
}

impl Drop for Menu {
    fn drop(&mut self) {
        // Before the popup takes its surface with it.
        if let Some(effect) = self.effect.take() {
            effect.destroy();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_follow_the_app_under_the_click() {
        let actions = |app| entries(app).iter().map(|e| (e.action, e.enabled)).collect::<Vec<_>>();
        let (pin, unpin, settings, close) = ((Action::Pin, true), (Action::Unpin, true), (Action::Settings, true), (Action::Close, true));
        assert_eq!(actions(None), [settings]);
        assert_eq!(actions(Some((true, true, false))), [unpin, settings]);
        assert_eq!(actions(Some((false, true, false))), [pin, settings]);
        assert_eq!(actions(Some((false, false, false))), [(Action::Pin, false), settings]);
        assert_eq!(actions(Some((true, true, true))), [unpin, settings, close], "only with windows, and last");
        assert_eq!(actions(Some((false, false, true))), [(Action::Pin, false), settings, close]);
        let plain = Layout::new(60, &entries(Some((true, true, false))), 1.0);
        let [x, y, w, h] = plain.row(1);
        assert_eq!((plain.height, h), (56, 24));
        assert_eq!(plain.row_at(f64::from(x + w / 2), f64::from(y + 1)), Some(1));
        assert_eq!(plain.row_at(f64::from(x), f64::from(y - 1)), Some(0));
        let layout = Layout::new(60, &entries(Some((true, true, true))), 1.0);
        let [_, last, ..] = layout.row(2);
        assert_eq!((layout.height, last), (87, y + h + 7), "a line above Close app");
        assert_eq!(layout.row_at(f64::from(x), f64::from(last - 1)), None);
        assert_eq!(layout.row_at(f64::from(x), f64::from(last)), Some(2));
        assert_eq!(layout.row_at(0.0, 0.0), None);
    }
}

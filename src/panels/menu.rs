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
}

impl Action {
    fn label(self) -> &'static str {
        match self {
            Action::Pin => "Pin to taskbar",
            Action::Unpin => "Unpin from taskbar",
            Action::Settings => "Settings",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Entry {
    pub action: Action,
    pub enabled: bool,
}

/// The rows for a right click on an app, given as `(pinned, can be pinned)`, or on the bar itself.
pub fn entries(app: Option<(bool, bool)>) -> Vec<Entry> {
    let pin = app.map(|(pinned, pinnable)| Entry { action: if pinned { Action::Unpin } else { Action::Pin }, enabled: pinned || pinnable });
    pin.into_iter().chain([Entry { action: Action::Settings, enabled: true }]).collect()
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
}

impl Layout {
    fn new(label: i32, rows: usize, zoom: f32) -> Layout {
        let px = |v: f32| (v * zoom).round() as i32;
        Layout { width: px(42.0) + label, height: px(4.0) * 2 + px(24.0) * rows as i32, margin: px(12.0), zoom, rows }
    }

    pub fn size(&self) -> (i32, i32) {
        (self.width + self.margin * 2, self.height + self.margin * 2)
    }

    /// Row `i` as `[x, y, w, h]` in the surface.
    pub fn row(&self, i: usize) -> [i32; 4] {
        let pad = (4.0 * self.zoom).round() as i32;
        let height = (24.0 * self.zoom).round() as i32;
        [self.margin + pad, self.margin + pad + height * i as i32, self.width - pad * 2, height]
    }

    pub fn row_at(&self, x: f64, y: f64) -> Option<usize> {
        (0..self.rows).find(|&i| {
            let [rx, ry, rw, rh] = self.row(i).map(f64::from);
            (rx..rx + rw).contains(&x) && (ry..ry + rh).contains(&y)
        })
    }
}

/// Size the menu for its labels and draw the icons and the text. The font is only needed here.
pub fn content(font: Option<&Font>, zoom: f32, scale: u32, entries: &[Entry]) -> Option<(Layout, Pixmap)> {
    let size = ui::TEXT * zoom;
    let widest = entries.iter().map(|e| font.map_or(0.0, |f| f.width(e.action.label(), size))).fold(0.0, f32::max);
    let layout = Layout::new(widest.ceil() as i32, entries.len(), zoom);
    let (w, h) = layout.size();
    let mut out = Pixmap::new(w as u32 * scale, h as u32 * scale)?;
    let s = scale as f32;
    for (i, entry) in entries.iter().enumerate() {
        let [x, y, _, height] = layout.row(i);
        let middle = (y as f32 + height as f32 / 2.0) * s;
        let alpha = if entry.enabled { 0.92 } else { 0.35 };
        icon(&mut out, entry.action, (x as f32 + 12.0 * zoom) * s, middle, zoom * s, alpha);
        if let Some(font) = font {
            font.draw(&mut out.as_mut(), entry.action.label(), (x as f32 + 24.0 * zoom) * s, middle, size * s, [1.0, 1.0, 1.0, alpha]);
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
        radius: 9.0 * layout.zoom,
        reach: m,
        drop: 3.0 * layout.zoom,
        zoom: layout.zoom,
    };
    // Denser than the pill, so the text stays readable over anything.
    let look = draw::Look { opacity: look.opacity.max(0.62), ..*look };
    let mut out = panel.paint(&look, scale)?;
    if let Some(i) = hover {
        let rect = layout.row(i).map(|v| v as f32 * scale as f32);
        draw::fill(&mut out.as_mut(), rect, 6.0 * layout.zoom * scale as f32, [1.0, 1.0, 1.0, 0.13]);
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
        assert_eq!(actions(None), [(Action::Settings, true)]);
        assert_eq!(actions(Some((true, true))), [(Action::Unpin, true), (Action::Settings, true)]);
        assert_eq!(actions(Some((false, true))), [(Action::Pin, true), (Action::Settings, true)]);
        assert_eq!(actions(Some((false, false))), [(Action::Pin, false), (Action::Settings, true)]);
        let layout = Layout::new(60, 2, 1.0);
        let [x, y, w, h] = layout.row(1);
        assert_eq!((layout.height, h), (56, 24));
        assert_eq!(layout.row_at(f64::from(x + w / 2), f64::from(y + 1)), Some(1));
        assert_eq!(layout.row_at(f64::from(x), f64::from(y - 1)), Some(0));
        assert_eq!(layout.row_at(0.0, 0.0), None);
    }
}

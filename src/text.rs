//! Text from a single font file, found with `fc-match`; no font database is loaded.
use ab_glyph::{Font as _, FontRef, Glyph, PxScale, ScaleFont as _, point};
use resvg::tiny_skia::PixmapMut;
use std::process::Command;

pub struct Font {
    data: Vec<u8>,
    index: u32,
}

impl Font {
    pub fn load(family: &str) -> Option<Font> {
        let (file, index) = Font::locate(family)?;
        Font::open(&file, index)
    }

    /// The file and face `fc-match` picks, to load again without asking it.
    pub fn locate(family: &str) -> Option<(String, u32)> {
        let out = Command::new("fc-match").args(["-f", "%{file}\n%{index}", "--", family]).output().ok()?;
        let out = String::from_utf8(out.stdout).ok()?;
        let (file, index) = out.split_once('\n')?;
        // The upper bits pick an instance of a variable font; the lower ones the face.
        let index = index.trim().parse::<u32>().unwrap_or(0) & 0xffff;
        Some((file.to_string(), index))
    }

    pub fn open(file: &str, index: u32) -> Option<Font> {
        Some(Font { data: std::fs::read(file).ok()?, index })
    }

    /// Lay the text out at `size` logical pixels per em; returns the width.
    fn layout(&self, text: &str, size: f32, mut each: impl FnMut(&FontRef, Glyph)) -> f32 {
        let Ok(font) = FontRef::try_from_slice_and_index(&self.data, self.index) else {
            return 0.0;
        };
        let scale = PxScale::from(size * font.height_unscaled() / font.units_per_em().unwrap_or(1000.0));
        let scaled = font.as_scaled(scale);
        let (mut x, mut last) = (0.0, None);
        for c in text.chars() {
            let id = font.glyph_id(c);
            x += last.map_or(0.0, |l| scaled.kern(l, id));
            each(&font, id.with_scale_and_position(scale, point(x, 0.0)));
            x += scaled.h_advance(id);
            last = Some(id);
        }
        x
    }

    pub fn width(&self, text: &str, size: f32) -> f32 {
        self.layout(text, size, |_, _| {})
    }

    /// Draw with the left edge at `x` and capitals centred on `middle`, in physical pixels.
    pub fn draw(&self, target: &mut PixmapMut, text: &str, x: f32, middle: f32, size: f32, [r, g, b, a]: [f32; 4]) {
        let (w, h) = (target.width() as i32, target.height() as i32);
        let baseline = (middle + size * 0.36).round();
        let data = target.data_mut();
        self.layout(text, size, |font, mut glyph| {
            glyph.position.x += x;
            glyph.position.y = baseline;
            let Some(outline) = font.outline_glyph(glyph) else {
                return;
            };
            let bounds = outline.px_bounds();
            outline.draw(|gx, gy, cover| {
                let (px, py) = (bounds.min.x as i32 + gx as i32, bounds.min.y as i32 + gy as i32);
                if px < 0 || py < 0 || px >= w || py >= h {
                    return;
                }
                let alpha = a * cover.clamp(0.0, 1.0);
                for (channel, source) in data[(py * w + px) as usize * 4..][..4].iter_mut().zip([r, g, b, 1.0]) {
                    *channel = (source * alpha * 255.0 + f32::from(*channel) * (1.0 - alpha)).round() as u8;
                }
            });
        });
    }
}

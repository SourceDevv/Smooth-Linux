//! Text from a font file found with `fc-match`, and from the system's others for the characters it
//! lacks, emoji in color. No shaping and no right-to-left.
use ab_glyph::{Font as _, FontRef, Glyph, GlyphImageFormat, PxScale, ScaleFont as _, point, v2};
use resvg::tiny_skia::{Pixmap, PixmapMut};
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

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

    /// Lay the text out at `size` logical pixels per em; returns the width. `each` gets every glyph,
    /// with its font and whether that font's glyphs are color pictures.
    fn layout(&self, text: &str, size: f32, mut each: impl FnMut(&FontRef, Glyph, bool)) -> f32 {
        let Some(font) = self.parse() else {
            return 0.0;
        };
        let (mut x, mut last) = (0.0, None);
        // Whether the last character drawn was an emoji, and whether a joiner followed it.
        let (mut emoji, mut joined) = (false, false);
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                // Zero-width non-joiner, variation selectors, the keycap and tags.
                '\u{200c}' | '\u{20e3}' | '\u{fe00}'..='\u{fe0f}' | '\u{e0000}'..='\u{e0fff}' => continue,
                '\u{200d}' => {
                    joined = emoji;
                    continue;
                }
                // Skin tones.
                '\u{1f3fb}'..='\u{1f3ff}' if emoji => continue,
                // Without shaping, a joined sequence is its first emoji.
                _ if std::mem::take(&mut joined) => continue,
                _ => {}
            }
            let id = font.glyph_id(c);
            let asked = !c.is_ascii() && chars.peek() == Some(&'\u{fe0f}');
            emoji = asked || is_emoji(c);
            let missing = id.0 == 0;
            if missing && is_invisible(c) {
                continue;
            }
            let other = (missing || asked)
                .then(|| fallback(c, emoji))
                .flatten()
                .filter(|(_, color)| missing || *color)
                .and_then(|(other, color)| Some((other.parse()?, color)));
            let (face, id, color) = match &other {
                Some((other, color)) => (other, other.glyph_id(c), *color),
                None => (&font, id, false),
            };
            let scale = PxScale::from(size * face.height_unscaled() / face.units_per_em().unwrap_or(1000.0));
            let scaled = face.as_scaled(scale);
            // Kerning is between glyphs of the main font only.
            if other.is_none() {
                x += last.map_or(0.0, |l| scaled.kern(l, id));
            }
            each(face, id.with_scale_and_position(scale, point(x, 0.0)), color);
            x += scaled.h_advance(id);
            last = other.is_none().then_some(id);
        }
        x
    }

    fn parse(&self) -> Option<FontRef<'_>> {
        FontRef::try_from_slice_and_index(&self.data, self.index).ok()
    }

    pub fn width(&self, text: &str, size: f32) -> f32 {
        self.layout(text, size, |_, _, _| {})
    }

    /// Draw with the left edge at `x` and capitals centred on `middle`, in physical pixels. Color
    /// emoji keep their colors and take only the alpha of `color`.
    pub fn draw(&self, target: &mut PixmapMut, text: &str, x: f32, middle: f32, size: f32, [r, g, b, a]: [f32; 4]) {
        let (w, h) = (target.width() as i32, target.height() as i32);
        let baseline = (middle + size * 0.36).round();
        let data = target.data_mut();
        self.layout(text, size, |font, mut glyph, color| {
            glyph.position.x += x;
            glyph.position.y = baseline;
            if color {
                if let Some(image) = font.glyph_raster_image2(glyph.id, u16::MAX) {
                    // `size` is per em, as the picture's own size is.
                    draw_picture(data, (w, h), &image, (glyph.position.x, baseline), size / f32::from(image.pixels_per_em), a);
                }
                return;
            }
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

/// Draw an emoji's PNG scaled by `k`, averaging the pixels each one covers.
// shortcut: decoded again at every draw; keep the scaled ones if a surface full of emoji animates slowly.
fn draw_picture(data: &mut [u8], (w, h): (i32, i32), image: &v2::GlyphImage, (x, baseline): (f32, f32), k: f32, alpha: f32) {
    if !matches!(image.format, GlyphImageFormat::Png) {
        return;
    }
    let Ok(picture) = Pixmap::decode_png(image.data) else {
        return;
    };
    let (from_w, from_h) = (picture.width() as usize, picture.height() as usize);
    let (to_w, to_h) = ((from_w as f32 * k).round() as usize, (from_h as f32 * k).round() as usize);
    // The picture's origin is its bottom left corner, from the baseline up.
    let (left, top) = ((x + image.origin.x * k).round() as i32, (baseline - (image.origin.y + f32::from(image.height)) * k).round() as i32);
    let span = |i: usize, from: usize, to: usize| i * from / to..((i + 1) * from / to).max(i * from / to + 1);
    for ty in 0..to_h {
        for tx in 0..to_w {
            let (px, py) = (left + tx as i32, top + ty as i32);
            if px < 0 || py < 0 || px >= w || py >= h {
                continue;
            }
            let mut sum = [0_u32; 4];
            let (columns, rows) = (span(tx, from_w, to_w), span(ty, from_h, to_h));
            let count = (columns.len() * rows.len()) as f32;
            for sy in rows {
                for sx in columns.clone() {
                    for (total, v) in sum.iter_mut().zip(&picture.data()[(sy * from_w + sx) * 4..][..4]) {
                        *total += u32::from(*v);
                    }
                }
            }
            // Both are premultiplied.
            let source = sum.map(|v| v as f32 / count * alpha);
            for (channel, v) in data[(py * w + px) as usize * 4..][..4].iter_mut().zip(source) {
                *channel = (v + f32::from(*channel) * (1.0 - source[3] / 255.0)).round() as u8;
            }
        }
    }
}

/// Characters drawn as color emoji without being asked to: the pictographs and the symbols that
/// Unicode gives an emoji presentation.
fn is_emoji(c: char) -> bool {
    matches!(u32::from(c),
        0x1f000..=0x1faff | 0x231a..=0x231b | 0x23e9..=0x23ec | 0x23f0 | 0x23f3 | 0x25fd..=0x25fe | 0x2614..=0x2615
        | 0x2648..=0x2653 | 0x267f | 0x2693 | 0x26a1 | 0x26aa..=0x26ab | 0x26bd..=0x26be | 0x26c4..=0x26c5 | 0x26ce
        | 0x26d4 | 0x26ea | 0x26f2..=0x26f3 | 0x26f5 | 0x26fa | 0x26fd | 0x2705 | 0x270a..=0x270b | 0x2728 | 0x274c
        | 0x274e | 0x2753..=0x2755 | 0x2757 | 0x2795..=0x2797 | 0x27b0 | 0x27bf | 0x2b1b..=0x2b1c | 0x2b50 | 0x2b55)
}

/// Control and format characters: nothing to show when no font is asked for them.
fn is_invisible(c: char) -> bool {
    c.is_control() || matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
}

/// Past this many, characters only unopened fonts have are boxes, so hostile text cannot make the
/// shell hold every font there is.
const MOST_FALLBACKS: usize = 12;

/// One of the system's fonts, read the first time one of its characters is needed.
struct Fallback {
    file: String,
    index: u32,
    color: bool,
    /// The code points it has, as sorted inclusive ranges.
    has: Vec<(u32, u32)>,
    font: OnceLock<Option<Font>>,
}

/// Every font that adds characters to the ones before it, best first. `fc-match` is asked once, the
/// first time a character is missing; after that hits and misses are answered from memory.
fn fallbacks() -> &'static [Fallback] {
    static ALL: OnceLock<Vec<Fallback>> = OnceLock::new();
    ALL.get_or_init(|| {
        let format = "%{file}\t%{index}\t%{color}\t%{charset}\n";
        let out = Command::new("fc-match").args(["-s", "-f", format, "sans"]).output();
        out.map_or_else(|_| Vec::new(), |out| String::from_utf8_lossy(&out.stdout).lines().filter_map(listed).collect())
    })
}

fn listed(line: &str) -> Option<Fallback> {
    let mut fields = line.split('\t');
    let file = fields.next()?.to_string();
    let index = fields.next()?.parse::<u32>().ok()? & 0xffff;
    let color = fields.next()? == "True";
    let hex = |s| u32::from_str_radix(s, 16).ok();
    let has = fields.next()?.split_whitespace().filter_map(|range| {
        let (first, last) = range.split_once('-').unwrap_or((range, range));
        Some((hex(first)?, hex(last)?))
    });
    Some(Fallback { file, index, color, has: has.collect(), font: OnceLock::new() })
}

/// The font to draw `c` with, and whether it draws in color; emoji look for a color one first.
fn fallback(c: char, emoji: bool) -> Option<(&'static Font, bool)> {
    static OPENED: AtomicUsize = AtomicUsize::new(0);
    let code = u32::from(c);
    let has = |f: &&Fallback| f.has.get(f.has.partition_point(|r| r.1 < code)).is_some_and(|r| r.0 <= code);
    let preferred = fallbacks().iter().filter(|f| emoji && f.color);
    preferred.chain(fallbacks().iter().filter(|f| !(emoji && f.color))).filter(has).find_map(|f| {
        if f.font.get().is_none() && OPENED.load(Ordering::Relaxed) >= MOST_FALLBACKS {
            return None;
        }
        let font = f.font.get_or_init(|| {
            OPENED.fetch_add(1, Ordering::Relaxed);
            Font::open(&f.file, f.index)
        });
        let font = font.as_ref()?;
        let face = font.parse()?;
        let id = face.glyph_id(c);
        // A color font without pictures (COLR or SVG) cannot be drawn here.
        (id.0 != 0 && (!f.color || face.glyph_raster_image2(id, u16::MAX).is_some())).then_some((font, f.color))
    })
}

/// One wrapped line: its pieces, each with whether it is bold and where it starts from the left.
pub type Line = Vec<(String, bool, f32)>;

/// Past this a line is cut however narrow it is, as for one of characters that take no room.
const LONGEST_LINE: usize = 200;

/// Break `runs` of text into at most `max` lines of `width`, at spaces and `\n`, and inside a word
/// only when it is wider than a line. The last line ends in `…` when more follows. Empty lines are
/// left out, and only the text of the lines returned is measured. `measure` takes a piece and
/// whether it is bold.
pub fn wrap(runs: &[(String, bool)], width: f32, max: usize, measure: impl Fn(&str, bool) -> f32) -> Vec<Line> {
    let pieces = |line: &[(char, bool)]| {
        let mut x = 0.0;
        line.chunk_by(|a, b| a.1 == b.1)
            .map(|chunk| {
                let (text, bold): (String, bool) = (chunk.iter().map(|c| c.0).collect(), chunk[0].1);
                let at = x;
                x += measure(&text, bold);
                (text, bold, at)
            })
            .collect::<Line>()
    };
    let wide = |line: &[(char, bool)]| pieces(line).last().map_or(0.0, |(text, bold, x)| x + measure(text, *bold));
    // The last line allowed, when there is more to say than it holds.
    let cut = |mut line: Vec<(char, bool)>| {
        let bold = line.last().is_some_and(|c| c.1);
        line.push(('…', bold));
        while line.len() > 1 && wide(&line) > width {
            line.remove(line.len() - 2);
        }
        line
    };

    let mut chars = runs.iter().flat_map(|(text, bold)| text.chars().map(move |c| (c, *bold)));
    let mut lines = Vec::new();
    let mut line: Vec<(char, bool)> = Vec::new();
    // Where the word being read starts in the line, and the space owed before the next one.
    let (mut word, mut space) = (0, None);
    if max == 0 {
        return lines;
    }
    while let Some((c, bold)) = chars.next() {
        match c {
            ' ' => space = space.or(Some(bold)),
            '\n' => {
                if !line.is_empty() {
                    if lines.len() + 1 == max && chars.clone().any(|(c, _)| c != ' ' && c != '\n') {
                        line = cut(line);
                        break;
                    }
                    lines.push(pieces(&line));
                    line.clear();
                }
                (word, space) = (0, None);
            }
            _ => {
                if let Some(bold) = space.take()
                    && !line.is_empty()
                {
                    line.push((' ', bold));
                    word = line.len();
                }
                line.push((c, bold));
                while line.len() > 1 && (line.len() > LONGEST_LINE || wide(&line) > width) {
                    // The word moves down whole, unless the line holds nothing else.
                    let rest = line.split_off(if word > 0 { word } else { line.len() - 1 });
                    if word > 0 {
                        line.pop();
                    }
                    if lines.len() + 1 == max {
                        lines.push(pieces(&cut(line)));
                        return lines;
                    }
                    lines.push(pieces(&line));
                    (line, word) = (rest, 0);
                }
            }
        }
    }
    if !line.is_empty() {
        lines.push(pieces(&line));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use resvg::tiny_skia::{Color, Paint, Rect, Transform};

    /// Lines of ten characters, bold ones twice as wide.
    fn wrapped(runs: &[(&str, bool)], max: usize) -> Vec<String> {
        let runs: Vec<_> = runs.iter().map(|&(t, b)| (t.to_string(), b)).collect();
        let lines = wrap(&runs, 10.0, max, |t, bold| t.chars().count() as f32 * if bold { 2.0 } else { 1.0 });
        lines.iter().map(|line| line.iter().map(|p| p.0.as_str()).collect()).collect()
    }

    #[test]
    fn wraps_at_words_and_newlines_and_says_when_more_follows() {
        let plain = |text| wrapped(&[(text, false)], 2);
        assert!(plain("").is_empty());
        assert!(plain(" \n\n ").is_empty());
        assert_eq!(plain("hello there you"), ["hello", "there you"]);
        assert_eq!(plain("one\n\ntwo"), ["one", "two"]);
        assert_eq!(plain("one\ntwo\n"), ["one", "two"]);
        assert_eq!(plain("one\ntwo\nthree"), ["one", "two…"]);
        assert_eq!(plain("hello there you all"), ["hello", "there you…"]);
        assert_eq!(plain("abcdefghijklmnopqrstuvwxyz"), ["abcdefghij", "klmnopqrs…"]);
        assert_eq!(plain("hi abcdefghijklm"), ["hi", "abcdefghi…"]);
        assert_eq!(wrapped(&[("abcdefghijklm", false)], 3), ["abcdefghij", "klm"]);
        assert_eq!(plain("🙂🙂🙂🙂🙂🙂🙂🙂🙂🙂🙂🙂"), ["🙂🙂🙂🙂🙂🙂🙂🙂🙂🙂", "🙂🙂"]);
        assert_eq!(plain(&"word ".repeat(400)), ["word word", "word word…"]);
        assert_eq!(wrapped(&[("\u{200b}", false); 2000], 1).len(), 1);
    }

    #[test]
    fn pieces_keep_their_weight_and_place() {
        let runs = [("ab ".to_string(), false), ("cd".to_string(), true), ("e".to_string(), false)];
        let lines = wrap(&runs, 10.0, 2, |t, bold| t.len() as f32 * if bold { 2.0 } else { 1.0 });
        assert_eq!(lines, [vec![("ab ".into(), false, 0.0), ("cd".into(), true, 3.0), ("e".into(), false, 7.0)]]);
    }

    #[test]
    fn plain_text_is_as_wide_as_its_glyphs_and_joiners_add_nothing() {
        let Some(font) = Font::load("sans") else { return };
        let face = font.parse().unwrap();
        let scaled = face.as_scaled(PxScale::from(14.0 * face.height_unscaled() / face.units_per_em().unwrap()));
        let ids: Vec<_> = "AVa to.".chars().map(|c| face.glyph_id(c)).collect();
        let kerns: f32 = ids.windows(2).map(|p| scaled.kern(p[0], p[1])).sum();
        let expected = ids.iter().map(|&id| scaled.h_advance(id)).sum::<f32>() + kerns;
        assert!((font.width("AVa to.", 14.0) - expected).abs() < 0.01);
        for extra in ["\u{200d}", "\u{fe0f}", "\u{200c}", "\u{e0067}", "\n", "\u{202e}"] {
            assert_eq!(font.width(&format!("ab{extra}"), 14.0), font.width("ab", 14.0), "{extra:?}");
        }
        assert_eq!(font.width("1\u{fe0f}\u{20e3}", 14.0), font.width("1", 14.0));
    }

    #[test]
    fn emoji_are_drawn_in_color_as_wide_as_measured() {
        let Some(font) = Font::load("sans") else { return };
        if !fallback('👍', true).is_some_and(|f| f.1) {
            return;
        }
        let width = font.width("👍", 28.0);
        assert!(width > 14.0);
        assert_eq!(font.width("👍🏽", 28.0), width);
        assert_eq!(font.width("👨\u{200d}👩\u{200d}👧", 28.0), font.width("👨", 28.0));
        let mut out = Pixmap::new(100, 60).unwrap();
        font.draw(&mut out.as_mut(), "👍", 10.0, 30.0, 28.0, [1.0, 1.0, 1.0, 0.5]);
        let inked: Vec<_> = out.pixels().iter().enumerate().filter(|p| p.1.alpha() > 0).collect();
        assert!(inked.iter().any(|(_, p)| p.red() != p.blue()), "in color");
        assert!(inked.iter().all(|(_, p)| p.alpha() <= 128), "as faint as the text");
        assert!(inked.iter().all(|(i, _)| (10.0..=10.0 + width.ceil()).contains(&((i % 100) as f32))));
        let rows: Vec<_> = inked.iter().map(|(i, _)| i / 100).collect();
        let centre = (rows.iter().min().unwrap() + rows.iter().max().unwrap()) / 2;
        assert!(centre.abs_diff(30) <= 3, "centred on the line, not {centre}");
    }

    #[test]
    fn a_miss_is_answered_from_the_same_list() {
        let list = fallbacks().as_ptr();
        assert!(fallback('\u{10fffd}', false).is_none_or(|f| !f.1));
        assert!(fallback('\u{378}', false).is_none());
        assert!(fallback('\u{378}', false).is_none());
        assert_eq!(fallbacks().as_ptr(), list);
        assert!(listed("a.ttf\t0\tFalse\t20-7e a0").is_some_and(|f| f.has == [(0x20, 0x7e), (0xa0, 0xa0)]));
    }

    #[test]
    #[ignore = "writes a sheet of text to look at; run with SHEET=path"]
    fn sheet() {
        let Ok(path) = std::env::var("SHEET") else { return };
        let started = std::time::Instant::now();
        fallbacks();
        eprintln!("list of {} fonts: {:?}", fallbacks().len(), started.elapsed());
        let text = "Lunch? 👍🏽 👨\u{200d}👩\u{200d}👧 ❤️ 🇪🇸 ✅ 日本語 한국어 العربية → ★ \u{378}";
        let mut out = Pixmap::new(1000, 220).unwrap();
        out.fill(Color::from_rgba8(30, 28, 50, 255));
        let mut y = 25.0;
        for family in ["sans", "sans:bold"] {
            let font = Font::load(family).unwrap();
            for size in [14.0, 28.0] {
                for pass in ["first", "again"] {
                    let started = std::time::Instant::now();
                    font.draw(&mut out.as_mut(), text, 12.0, y, size, [1.0, 1.0, 1.0, 0.95]);
                    eprintln!("{family} {size} {pass}: {:?}", started.elapsed());
                }
                // A rule as long as the measured width.
                draw_rule(&mut out, 12.0, y + size * 0.75, font.width(text, size));
                y += size * 2.0;
            }
        }
        out.save_png(path).unwrap();
    }

    fn draw_rule(out: &mut Pixmap, x: f32, y: f32, width: f32) {
        let mut paint = Paint::default();
        paint.set_color_rgba8(255, 200, 0, 160);
        let rect = Rect::from_xywh(x, y.round(), width, 1.0).unwrap();
        out.fill_rect(rect, &paint, Transform::identity(), None);
    }
}

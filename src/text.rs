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
}

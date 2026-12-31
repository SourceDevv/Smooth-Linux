//! Icon theme lookup and rasterising.
use resvg::{tiny_skia, usvg};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use tiny_skia::{Pixmap, PixmapPaint, Transform};

struct Theme {
    name: String,
    index: String,
}

fn value<'a>(index: &'a str, group: &str, key: &str) -> Option<&'a str> {
    index
        .lines()
        .skip_while(|l| l.strip_prefix('[').and_then(|l| l.strip_suffix(']')) != Some(group))
        .skip(1)
        .take_while(|l| !l.starts_with('['))
        .filter_map(|l| l.split_once('='))
        .find(|(k, _)| k.trim() == key)
        .map(|(_, v)| v.trim())
}

/// The theme and everything it inherits, breadth first, with hicolor last.
fn chain(theme: &str, bases: &[PathBuf]) -> Vec<Theme> {
    let load = |name: &str| {
        let index = bases.iter().find_map(|b| std::fs::read_to_string(b.join(name).join("index.theme")).ok())?;
        Some(Theme { name: name.to_string(), index })
    };
    let mut names = vec![theme.to_string()];
    let mut themes = Vec::new();
    let mut next = 0;
    while next < names.len() {
        if let Some(t) = load(&names[next]) {
            for parent in value(&t.index, "Icon Theme", "Inherits").unwrap_or("").split(',') {
                let parent = parent.trim();
                if !parent.is_empty() && parent != "hicolor" && !names.iter().any(|n| n == parent) {
                    names.push(parent.to_string());
                }
            }
            themes.push(t);
        }
        next += 1;
    }
    themes.retain(|t| t.name != "hicolor");
    themes.extend(load("hicolor"));
    themes
}

/// The best file for `name` in one theme: large enough beats too small, then SVG, then the closest size.
fn in_theme(theme: &Theme, name: &str, bases: &[PathBuf], need: u32) -> Option<PathBuf> {
    let dirs = value(&theme.index, "Icon Theme", "Directories").unwrap_or("");
    let mut best: Option<((bool, bool, i64), PathBuf)> = None;
    for dir in dirs.split(',').map(str::trim).filter(|d| !d.is_empty()) {
        // Read only for a directory that has the file: each look goes through the whole index.
        let measure = std::cell::OnceCell::new();
        for base in bases {
            for ext in ["svg", "png"] {
                let path = base.join(&theme.name).join(dir).join(format!("{name}.{ext}"));
                if !path.is_file() {
                    continue;
                }
                let &(size, scalable) = measure.get_or_init(|| {
                    let number = |key| value(&theme.index, dir, key).and_then(|v| v.parse::<u32>().ok());
                    (number("Size").unwrap_or(0) * number("Scale").unwrap_or(1), value(&theme.index, dir, "Type") == Some("Scalable"))
                });
                let enough = scalable || size >= need;
                let closeness = if enough { -i64::from(size) } else { i64::from(size) };
                let score = (enough, ext == "svg", closeness);
                if best.as_ref().is_none_or(|(s, _)| score > *s) {
                    best = Some((score, path));
                }
            }
        }
    }
    best.map(|(_, path)| path)
}

/// Resolve an `Icon=` value: an absolute path, or a name looked up in the theme chain and pixmaps.
pub fn find(name: &str, theme: &str, bases: &[PathBuf], pixmaps: &[PathBuf], need: u32) -> Option<PathBuf> {
    let path = Path::new(name);
    if path.is_absolute() {
        return path.is_file().then(|| path.to_path_buf());
    }
    let name = name.strip_suffix(".png").or_else(|| name.strip_suffix(".svg")).unwrap_or(name);
    chain(theme, bases)
        .iter()
        .find_map(|t| in_theme(t, name, bases, need))
        .or_else(|| {
            pixmaps
                .iter()
                .chain(bases)
                .flat_map(|d| ["svg", "png"].map(|ext| d.join(format!("{name}.{ext}"))))
                .find(|p| p.is_file())
        })
}

/// The largest picture file read, and the widest or tallest PNG decoded: a tray item can name any
/// file, and it is read on the event loop.
const FILE_LIMIT: u64 = 8 << 20;
const SIDE_LIMIT: u32 = 4096;

/// The bytes of a regular file of at most `limit`.
pub fn read_regular(path: &Path, limit: u64) -> Option<Vec<u8>> {
    // Asked of the open file, which nobody can swap. A pipe does not block the opening like this.
    let flags = rustix::fs::OFlags::NONBLOCK.bits() as i32;
    let file = std::fs::OpenOptions::new().read(true).custom_flags(flags).open(path).ok()?;
    file.metadata().ok().filter(|m| m.is_file() && m.len() <= limit)?;
    let mut data = Vec::new();
    file.take(limit + 1).read_to_end(&mut data).ok()?;
    (data.len() as u64 <= limit).then_some(data)
}

/// The bytes of a picture file that is safe to decode.
fn read(path: &Path) -> Option<Vec<u8>> {
    let data = read_regular(path, FILE_LIMIT)?;
    // Compressed SVG can unpack to anything.
    if data.starts_with(&[0x1f, 0x8b]) {
        return None;
    }
    if data.starts_with(b"\x89PNG") {
        // Width and height, at the start of the header chunk.
        let side = |at: usize| data.get(at..at + 4).and_then(|b| b.try_into().ok()).map(u32::from_be_bytes);
        if side(16)? > SIDE_LIMIT || side(20)? > SIDE_LIMIT {
            return None;
        }
    }
    Some(data)
}

/// Rasterise an SVG or PNG to fit a `size` x `size` square.
pub fn load(path: &Path, size: u32) -> Option<Pixmap> {
    let data = read(path)?;
    let mut out = Pixmap::new(size, size)?;
    let fit = |w: f32, h: f32| {
        let k = (size as f32 / w).min(size as f32 / h);
        Transform::from_row(k, 0.0, 0.0, k, (size as f32 - w * k) / 2.0, (size as f32 - h * k) / 2.0)
    };
    if data.starts_with(b"\x89PNG") {
        let mut image = Pixmap::decode_png(&data).ok()?;
        // Bilinear alone aliases on large reductions, so halve first.
        while image.width() >= size * 2 && image.height() >= size * 2 {
            image = halve(&image)?;
        }
        let paint = PixmapPaint { quality: tiny_skia::FilterQuality::Bilinear, ..Default::default() };
        out.draw_pixmap(0, 0, image.as_ref(), &paint, fit(image.width() as f32, image.height() as f32), None);
    } else {
        let options = usvg::Options { resources_dir: path.parent().map(Path::to_path_buf), ..Default::default() };
        let tree = usvg::Tree::from_data(&data, &options, &Default::default()).ok()?;
        resvg::render(&tree, fit(tree.size().width(), tree.size().height()), &mut out.as_mut());
    }
    Some(out)
}

fn halve(image: &Pixmap) -> Option<Pixmap> {
    let mut out = Pixmap::new(image.width() / 2, image.height() / 2)?;
    let (from, row) = (image.data(), image.width() as usize * 4);
    let width = out.width() as usize;
    for (i, byte) in out.data_mut().iter_mut().enumerate() {
        let (x, y, c) = (i / 4 % width, i / 4 / width, i % 4);
        let at = y * 2 * row + x * 8 + c;
        let sum: u16 = [at, at + 4, at + row, at + row + 4].iter().map(|&j| u16::from(from[j])).sum();
        *byte = ((sum + 2) / 4) as u8;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::launcher::pins::scratch;

    #[test]
    fn absurd_picture_files_are_not_decoded() {
        let root = scratch("bounds");
        std::fs::create_dir_all(&root).unwrap();
        let png = Pixmap::new(2, 2).unwrap().encode_png().unwrap();
        let mut wide = png.clone();
        wide[16..20].copy_from_slice(&100_000_u32.to_be_bytes());
        let big = vec![b' '; FILE_LIMIT as usize + 1];
        for (name, data, fine) in [("ok.png", png, true), ("wide.png", wide, false), ("big.svg", big, false), ("packed.svg", vec![0x1f, 0x8b, 8], false)] {
            std::fs::write(root.join(name), data).unwrap();
            assert_eq!(read(&root.join(name)).is_some(), fine, "{name}");
        }
        assert_eq!(read(Path::new("/dev/zero")), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn follows_inheritance_and_prefers_a_large_enough_file() {
        let root = scratch("icons");
        let write = |p: &str, s: &str| {
            let p = root.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, s).unwrap();
        };
        write("icons/mine/index.theme", "[Icon Theme]\nInherits=gone,parent\nDirectories=a/16,a/48\n[a/16]\nSize=16\n[a/48]\nSize=48\n");
        write("icons/parent/index.theme", "[Icon Theme]\nInherits=grand\nDirectories=s\n[s]\nSize=64\nType=Scalable\n");
        write("icons/grand/index.theme", "[Icon Theme]\nDirectories=x\n[x]\nSize=64\n");
        write("icons/hicolor/index.theme", "[Icon Theme]\nDirectories=h\n[h]\nSize=48\n");
        write("icons/mine/a/16/app.svg", "");
        write("icons/mine/a/48/app.png", "");
        write("icons/parent/s/par.svg", "");
        write("icons/grand/x/deep.png", "");
        write("icons/hicolor/h/hi.png", "");
        write("pixmaps/pix.png", "");
        let bases = [root.join("icons")];
        let pix = [root.join("pixmaps")];
        let look = |n: &str| find(n, "mine", &bases, &pix, 26).map(|p| p.strip_prefix(&root).unwrap().display().to_string());

        assert_eq!(look("app").as_deref(), Some("icons/mine/a/48/app.png"));
        assert_eq!(look("par").as_deref(), Some("icons/parent/s/par.svg"));
        assert_eq!(look("deep").as_deref(), Some("icons/grand/x/deep.png"));
        assert_eq!(look("hi").as_deref(), Some("icons/hicolor/h/hi.png"));
        assert_eq!(look("pix.png").as_deref(), Some("pixmaps/pix.png"));
        assert_eq!(look("nothing"), None);
        let abs = root.join("pixmaps/pix.png");
        assert_eq!(find(abs.to_str().unwrap(), "mine", &bases, &pix, 26), Some(abs));
        std::fs::remove_dir_all(root).unwrap();
    }
}

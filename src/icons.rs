//! Icon theme lookup and rasterising.
use resvg::{tiny_skia, usvg};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::rc::Rc;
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

/// The file for the first of `names` that a theme of the chain has, so that one theme's style is
/// kept before a better name of another. Of its files, a status one of 22 px is taken, or the
/// closest in size.
fn find_status(names: &[String], theme: &str, bases: &[PathBuf]) -> Option<PathBuf> {
    chain(theme, bases).iter().find_map(|t| {
        let mut dirs: Vec<(bool, i64, &str)> = value(&t.index, "Icon Theme", "Directories")
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(|dir| {
                let number = |key| value(&t.index, dir, key).and_then(|v| v.parse::<i64>().ok());
                let size = number("Size").unwrap_or(0) * number("Scale").unwrap_or(1);
                (value(&t.index, dir, "Context") != Some("Status"), (size - 22).abs(), dir)
            })
            .collect();
        dirs.sort_by_key(|d| (d.0, d.1));
        names.iter().find_map(|name| {
            dirs.iter().find_map(|(.., dir)| {
                bases.iter().flat_map(|b| ["svg", "png"].map(|ext| b.join(&t.name).join(dir).join(format!("{name}.{ext}")))).find(|p| p.is_file())
            })
        })
    })
}

/// More pictures than the panels draw at once, so nothing is read twice in a frame.
const KEPT: usize = 256;

#[derive(Default)]
struct Status {
    theme: String,
    bases: Vec<PathBuf>,
    /// By first name and size; `None` for what no theme has.
    pictures: HashMap<(String, u32), Option<Rc<Pixmap>>>,
}

thread_local! {
    static STATUS: RefCell<Status> = RefCell::default();
}

/// Take the status icons from `theme`, found under `bases`, from now on.
pub fn use_theme(theme: &str, bases: &[PathBuf]) {
    STATUS.set(Status { theme: theme.to_string(), bases: bases.to_vec(), pictures: HashMap::new() });
}

/// The themed picture of a status icon, `px` pixels square, made ready for [`tint`]. The disk is
/// only read the first time; `None` without a theme or a file.
pub fn status(names: &[String], px: u32) -> Option<Rc<Pixmap>> {
    STATUS.with_borrow_mut(|status| {
        if status.theme.is_empty() {
            return None;
        }
        let key = (names.first()?.clone(), px);
        if let Some(known) = status.pictures.get(&key) {
            return known.clone();
        }
        let picture = find_status(names, &status.theme, &status.bases).and_then(|path| load(&path, px)).map(|mut p| {
            shape(p.data_mut());
            Rc::new(p)
        });
        if status.pictures.len() >= KEPT {
            status.pictures.clear();
        }
        status.pictures.insert(key, picture.clone());
        picture
    })
}

/// A real colour, such as the red of a low battery, rather than black, white or grey.
fn coloured([r, g, b, _]: [u8; 4]) -> bool {
    r.max(g).max(b) - r.min(g).min(b) > 40
}

/// Turn premultiplied pixels into a white shape that keeps weaker parts weaker: themes paint in
/// white or in near black, with grey or half transparency for what is weaker. The tone furthest
/// from mid grey is the strong one. Coloured pixels are left as they are.
fn shape(data: &mut [u8]) {
    let light = |p: [u8; 4]| (f32::from(p[0]) + f32::from(p[1]) + f32::from(p[2])) * 85.0 / f32::from(p[3]);
    let pixels = data.as_chunks_mut::<4>().0;
    let tones = pixels.iter().filter(|p| p[3] >= 48 && !coloured(**p)).map(|&p| light(p));
    let Some(strong) = tones.max_by(|a, b| (a - 128.0).abs().total_cmp(&(b - 128.0).abs())) else { return };
    for p in pixels.iter_mut().filter(|p| p[3] > 0 && !coloured(**p)) {
        let strength = (1.0 - (light(*p) - strong).abs() / 180.0).clamp(0.35, 1.0);
        *p = [(f32::from(p[3]) * strength).round() as u8; 4];
    }
}

/// A [`status`] picture painted in `color`, premultiplied; with `keep`, its coloured parts keep
/// theirs.
pub fn tint(picture: &Pixmap, [r, g, b, a]: [f32; 4], keep: bool) -> Pixmap {
    let mut out = picture.clone();
    for p in out.data_mut().as_chunks_mut::<4>().0 {
        let ink = if keep && coloured(*p) { p.map(f32::from) } else { [r, g, b, 1.0].map(|c| c * f32::from(p[3])) };
        *p = ink.map(|v| (v * a).round() as u8);
    }
    out
}

/// The largest picture file read, and the widest or tallest PNG decoded: a tray item can name any
/// file, and it is read on the event loop.
const FILE_LIMIT: u64 = 8 << 20;
const SIDE_LIMIT: u32 = 4096;

/// The bytes of a picture file that is safe to decode.
fn read(path: &Path) -> Option<Vec<u8>> {
    // Asked before opening: a pipe would block, and a device never ends.
    let meta = std::fs::metadata(path).ok().filter(|m| m.is_file() && m.len() <= FILE_LIMIT)?;
    let mut data = Vec::with_capacity(meta.len() as usize);
    std::fs::File::open(path).ok()?.take(FILE_LIMIT + 1).read_to_end(&mut data).ok()?;
    // Compressed SVG can unpack to anything.
    if data.len() as u64 > FILE_LIMIT || data.starts_with(&[0x1f, 0x8b]) {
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
    use crate::pins::scratch;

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
    fn status_icons_keep_to_the_theme_and_remember_what_is_missing() {
        let root = scratch("status");
        let write = |p: &str, s: &str| {
            let p = root.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, s).unwrap();
        };
        let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="22" height="22"><rect width="22" height="22" fill="#202020"/></svg>"##;
        write("icons/mine/index.theme", "[Icon Theme]\nInherits=parent\nDirectories=actions/22,status/16,status/22\n[actions/22]\nSize=22\nContext=Actions\n[status/16]\nSize=16\nContext=Status\n[status/22]\nSize=22\nContext=Status\n");
        write("icons/parent/index.theme", "[Icon Theme]\nDirectories=s\n[s]\nSize=22\n");
        for file in ["mine/status/22/battery-080", "mine/actions/22/lock", "mine/status/16/lock", "mine/status/22/lock", "parent/s/battery-070", "parent/s/only"] {
            write(&format!("icons/{file}.svg"), svg);
        }
        let bases = [root.join("icons")];
        let named = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let look = |names: &[&str]| find_status(&named(names), "mine", &bases).map(|p| p.strip_prefix(&root).unwrap().display().to_string());
        assert_eq!(look(&["battery-070", "battery-060", "battery-080"]).as_deref(), Some("icons/mine/status/22/battery-080.svg"), "its own step before the parent's");
        assert_eq!(look(&["lock"]).as_deref(), Some("icons/mine/status/22/lock.svg"));
        assert_eq!(look(&["gone", "only"]).as_deref(), Some("icons/parent/s/only.svg"));
        assert_eq!(look(&["gone"]), None);

        use_theme("mine", &bases);
        assert!(status(&named(&["late"]), 16).is_none());
        write("icons/mine/status/22/late.svg", svg);
        assert!(status(&named(&["late"]), 16).is_none(), "missing is remembered");
        let held = status(&named(&["lock"]), 16).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        assert!(Rc::ptr_eq(&held, &status(&named(&["lock"]), 16).unwrap()), "no disk the second time");
        use_theme("mine", &bases);
        assert!(status(&named(&["lock"]), 16).is_none(), "a reload empties the cache");
        use_theme("", &[]);
    }

    #[test]
    fn a_tint_keeps_weaker_parts_weaker_and_real_colours() {
        for (strong, weak) in [(32, 132), (255, 150)] {
            // Strong, a grey, the strong tone half transparent, and a red.
            let mut picture = Pixmap::new(4, 1).unwrap();
            picture.data_mut().copy_from_slice(&[strong, strong, strong, 255, weak, weak, weak, 255, strong / 2, strong / 2, strong / 2, 128, 218, 40, 40, 255]);
            shape(picture.data_mut());
            let tinted = tint(&picture, [0.0, 0.5, 1.0, 1.0], true);
            let [full, grey, half, red] = [0, 1, 2, 3].map(|i| tinted.pixels()[i]);
            assert_eq!((full.red(), full.green(), full.blue(), full.alpha()), (0, 128, 255, 255));
            assert!((80..200).contains(&grey.alpha()), "{}", grey.alpha());
            assert!((126..=128).contains(&half.alpha()), "{}", half.alpha());
            assert_eq!((red.red(), red.green(), red.alpha()), (218, 40, 255));
            assert_eq!(tint(&picture, [1.0; 4], false).pixels()[3].green(), 255, "or painted like the rest");
        }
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

//! The clipboard's history, in memory only, and the list its panel shows. No Wayland.
//! What is in it is private and another app's word: none of it is logged, and all of it is bounded.
use crate::paint::ease::{NOTCH, Stage};
use crate::panels::home::Key;
use crate::panels::panel::MENU_ZOOM;
use crate::launcher::pins::percent_decode;
use crate::panels::quick::{Layout, text};
use crate::paint::text::{Font, wrap};
use crate::paint::ui::{self, Align, Brush, El, Icon, label, white};
use resvg::tiny_skia::{Pixmap, Transform};
use resvg::usvg;
use std::sync::Arc;

/// How many copies are kept, and how large one and all of them may be.
const MOST: usize = 25;
const TEXT_LIMIT: usize = 1 << 20;
const PICTURE_LIMIT: usize = 16 << 20;
const TOTAL: usize = 64 << 20;

/// The names text goes by; it is kept under the first.
const TEXTS: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
const OTHERS: [&str; 4] = ["text/html", "text/uri-list", "application/x-kde-cutselection", "x-special/gnome-copied-files"];
const PNG: &str = "image/png";
/// What password managers put on a secret.
const SECRET: &str = "x-kde-passwordManagerHint";
/// On everything the shell offers, so it knows it as its own.
const MARKER: &str = "application/x-smooth-linux-clipboard";

/// What is kept of one copy: each type and its bytes.
pub type Parts = Vec<(&'static str, Arc<[u8]>)>;

/// The types of an offer that matter; the rest are not even remembered.
#[derive(Default)]
pub struct Offered {
    types: Vec<&'static str>,
    secret: bool,
    marked: bool,
}

impl Offered {
    pub fn add(&mut self, mime: &str) {
        self.secret |= mime == SECRET;
        self.marked |= mime == MARKER;
        if let Some(&known) = TEXTS.iter().chain(&OTHERS).chain([&PNG]).find(|&&k| k == mime)
            && !self.types.contains(&known)
        {
            self.types.push(known);
        }
    }

    pub fn own(&self) -> bool {
        self.marked && !self.secret
    }

    /// The types to ask the app for: none of a secret or of our own.
    pub fn wanted(&self) -> Vec<&'static str> {
        if self.secret || self.own() {
            return Vec::new();
        }
        let has = |mime: &&str| self.types.contains(mime);
        let text = TEXTS.into_iter().find(has);
        let mut wanted: Vec<_> = text.into_iter().chain(OTHERS.into_iter().filter(has)).collect();
        // A picture only when there is no text.
        if text.is_none() && has(&PNG) {
            wanted.push(PNG);
        }
        wanted
    }
}

pub fn limit(mime: &str) -> usize {
    if mime == PNG { PICTURE_LIMIT } else { TEXT_LIMIT }
}

/// The names to offer a kept type under.
pub fn names(mime: &'static str) -> Vec<&'static str> {
    if mime == TEXTS[0] { TEXTS.to_vec() } else { vec![mime] }
}

/// What to offer besides the parts.
pub fn marker() -> &'static str {
    MARKER
}

/// The bytes to hand an app that asks for `mime`.
pub fn data<'a>(parts: &'a Parts, mime: &str) -> Option<&'a Arc<[u8]>> {
    let mime = if TEXTS.contains(&mime) { TEXTS[0] } else { mime };
    parts.iter().find(|p| p.0 == mime).map(|p| &p.1)
}

/// What a row shows, worked out once when the copy is kept.
enum Row {
    Files { name: String, more: usize },
    Text(String),
    Picture { thumbnail: Option<Arc<Pixmap>>, size: (u32, u32) },
}

/// The start of `text` without control characters but line breaks, as much as a row could show.
fn clean(text: &str) -> String {
    let kept = text.trim_start().chars().filter_map(|c| match c {
        '\n' => Some('\n'),
        '\t' => Some(' '),
        c => (!c.is_control()).then_some(c),
    });
    kept.take(400).collect()
}

/// Width and height, from the header chunk every PNG starts with.
fn dimensions(png: &[u8]) -> Option<(u32, u32)> {
    let header = png.starts_with(b"\x89PNG\r\n\x1a\n") && png.get(12..16) == Some(b"IHDR");
    let side = |at: usize| png.get(at..at + 4).and_then(|b| b.try_into().ok()).map(u32::from_be_bytes);
    Some((side(16)?, side(20)?)).filter(|&(w, h)| header && w > 0 && h > 0)
}

/// A small picture of a PNG, as `notifier::decode` draws one; one too large is not decoded.
fn thumbnail(png: &[u8], (width, height): (u32, u32)) -> Option<Pixmap> {
    // No more memory than a 4096 square takes, and still two 4K screens side by side.
    if width > 16_384 || height > 16_384 || u64::from(width) * u64::from(height) > 4096 * 4096 {
        return None;
    }
    let kind = usvg::ImageKind::PNG(Arc::new(png.to_vec()));
    let mut resolvers = usvg::Resolvers::default();
    resolvers.image_href.resolve_string = Box::new(move |_, _, _| Some(kind.clone()));
    let svg = format!("<svg xmlns='http://www.w3.org/2000/svg' width='{width}' height='{height}'><image width='{width}' height='{height}' href='it'/></svg>");
    let tree = usvg::Tree::from_data(svg.as_bytes(), &Default::default(), &resolvers).ok()?;
    let scale = (192.0 / width as f32).min(96.0 / height as f32).min(1.0);
    let side = |n: u32| ((n as f32 * scale).round() as u32).max(1);
    let mut out = Pixmap::new(side(width), side(height))?;
    resvg::render(&tree, Transform::from_scale(out.width() as f32 / width as f32, out.height() as f32 / height as f32), &mut out.as_mut());
    Some(out)
}

fn row(parts: &Parts) -> Option<Row> {
    let get = |mime: &str| data(parts, mime).map(|d| String::from_utf8_lossy(d));
    // The first line of the other says copy or cut.
    let files = [get(OTHERS[1]), get(OTHERS[3]).map(|s| s.split_once('\n').map_or("", |s| s.1).to_string().into())];
    for list in files.iter().flatten() {
        let mut paths = list.lines().filter_map(|l| l.trim().strip_prefix("file://"));
        if let Some(first) = paths.next() {
            let name = first.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
            let name = clean(&percent_decode(name)).replace('\n', " ");
            return Some(Row::Files { name: if name.is_empty() { "/".into() } else { name }, more: paths.count() });
        }
    }
    if let Some(words) = get(TEXTS[0]) {
        return Some(Row::Text(clean(&words)));
    }
    if let Some(png) = data(parts, PNG) {
        let size = dimensions(png)?;
        return Some(Row::Picture { thumbnail: thumbnail(png, size).map(Arc::new), size });
    }
    if let Some(links) = get(OTHERS[1]) {
        return Some(Row::Text(clean(&links)));
    }
    get(OTHERS[0]).map(|_| Row::Text("Formatted text".into()))
}

pub struct Entry {
    /// The order it was copied in, and what it is known by.
    pub seq: u64,
    pub parts: Parts,
    row: Row,
}

impl Entry {
    fn bytes(&self) -> usize {
        self.parts.iter().map(|p| p.1.len()).sum()
    }
}

/// What was copied, newest first.
#[derive(Default)]
pub struct History {
    pub entries: Vec<Entry>,
    /// The number of the last thing copied, kept or not.
    latest: u64,
}

impl History {
    /// Something was copied: its number, taken before it is read, so the order is that of copying.
    pub fn copied(&mut self) -> u64 {
        self.latest += 1;
        self.latest
    }

    /// Keep what was read of copy `seq`, unless it is too large or blank.
    pub fn keep(&mut self, seq: u64, mut parts: Parts) {
        if parts.iter().any(|p| p.1.len() > limit(p.0)) || data(&parts, TEXTS[0]).is_some_and(|d| String::from_utf8_lossy(d).trim().is_empty()) {
            return;
        }
        parts.retain(|p| !p.1.is_empty());
        let same = |e: &Entry| match (data(&e.parts, TEXTS[0]), data(&parts, TEXTS[0])) {
            (Some(a), Some(b)) => a == b,
            _ => e.parts == parts,
        };
        let row = match self.entries.iter().position(same) {
            // Copied again since this one, which was slow to arrive.
            Some(i) if self.entries[i].seq > seq => return,
            Some(i) => self.entries.remove(i).row,
            None => match row(&parts) {
                Some(row) => row,
                None => return,
            },
        };
        let at = self.entries.partition_point(|e| e.seq > seq);
        self.entries.insert(at, Entry { seq, parts, row });
        self.entries.truncate(MOST);
        while self.entries.iter().map(Entry::bytes).sum::<usize>() >= TOTAL {
            self.entries.pop();
        }
    }

    /// Move an entry to the top, as copied anew; what to offer and its new number.
    pub fn pick(&mut self, seq: u64) -> Option<(u64, Parts)> {
        let at = self.entries.iter().position(|e| e.seq == seq)?;
        let mut entry = self.entries.remove(at);
        entry.seq = self.copied();
        let out = (entry.seq, entry.parts.clone());
        self.entries.insert(0, entry);
        Some(out)
    }

    pub fn remove(&mut self, seq: u64) {
        self.entries.retain(|e| e.seq != seq);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// What to offer when the clipboard is left empty: the last thing copied, if it is here: not
    /// if it was secret, not kept, removed or still being read.
    pub fn reoffer(&self) -> Option<(u64, Parts)> {
        self.entries.first().filter(|e| e.seq == self.latest).map(|e| (e.seq, e.parts.clone()))
    }
}

// In units of the panel at zoom 1, as the list of notifications.
const WIDTH: f32 = 398.0;
const PAD: f32 = 14.0;
/// Where the rows start to scroll, under the head.
const HEAD: f32 = 50.0;
const ROW: f32 = 60.0;
const GAP: f32 = 10.0;
/// The tallest the panel gets.
pub const TALLEST: f32 = 560.0;
const TITLE: f32 = ui::HEAD / MENU_ZOOM;
const TEXT: f32 = ui::TEXT / MENU_ZOOM;
const SMALL: f32 = ui::SMALL / MENU_ZOOM;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Id {
    Clear,
    Row(u64),
    Close(u64),
}

/// What the panel asks for.
#[derive(Debug, PartialEq)]
pub enum Ask {
    Pick(u64),
    Remove(u64),
    Clear,
    Close,
}

pub struct List {
    /// One design unit in logical pixels.
    unit: f32,
    /// The tallest it may be, in units.
    most: f32,
    hover: Option<Id>,
    pressed: Option<Id>,
    focus: Option<Id>,
    /// In design units.
    scroll: f32,
    /// The rows as last built.
    order: Vec<u64>,
    built: bool,
    pub layout: Layout<Id>,
    pub stage: Stage<Id>,
}

impl List {
    pub fn new(unit: f32, most: f32) -> List {
        // Never less than a row: a surface with no height is a protocol error.
        List { unit, most: most.clamp(HEAD + ROW + PAD, TALLEST), hover: None, pressed: None, focus: None, scroll: 0.0, order: Vec::new(), built: false, layout: Layout::default(), stage: Stage::new() }
    }

    /// Its size in logical pixels.
    pub fn size(&self) -> (i32, i32) {
        (self.layout.size.0.round() as i32, self.layout.size.1.round() as i32)
    }

    pub fn build(&mut self, entries: &[Entry], font: &Font) {
        // A focused row that went leaves the focus where it was in the list.
        let mut moved = false;
        if let Some(Id::Row(seq)) = self.focus
            && !entries.iter().any(|e| e.seq == seq)
        {
            let at = self.order.iter().position(|&s| s == seq).unwrap_or(0);
            self.focus = entries.get(at.min(entries.len().saturating_sub(1))).map(|e| Id::Row(e.seq));
            moved = true;
        }
        if !std::mem::replace(&mut self.built, true) {
            self.focus = entries.first().map(|e| Id::Row(e.seq));
        }
        self.order = entries.iter().map(|e| e.seq).collect();

        let tall = if entries.is_empty() { 0.0 } else { entries.len() as f32 * (ROW + GAP) - GAP + PAD + 4.0 };
        let height = (HEAD + if entries.is_empty() { 90.0 } else { tall + 1.0 }).min(self.most);
        let mut layout = Layout::default();
        layout.fixed.push(text([18.0, 16.0, WIDTH - 130.0, 34.0], "Clipboard", TITLE, true, Align::Left, white(0.97)));
        if entries.is_empty() {
            layout.fixed.push(text([0.0, HEAD, WIDTH, height - HEAD - PAD], "Nothing copied yet", TEXT, false, Align::Centre, white(0.65)));
        } else {
            layout.fixed.push(El { rect: [WIDTH - 100.0, 12.0, 84.0, 32.0], radius: 10.0, fill: Some(white(0.13)), label: label("Clear all", TEXT, true, Align::Centre, white(0.95)), id: Some(Id::Clear), ..Default::default() });
        }
        layout.foot = layout.fixed.len();

        let inner = WIDTH - 2.0 * PAD;
        // Clear of the close button.
        let (left, wide) = (PAD + 12.0, inner - 52.0);
        let list = &mut layout.list;
        for (i, entry) in entries.iter().enumerate() {
            let y = 4.0 + i as f32 * (ROW + GAP);
            list.push(El { rect: [PAD, y, inner, ROW], radius: 14.0, fill: Some(white(0.09)), id: Some(Id::Row(entry.seq)), ..Default::default() });
            match &entry.row {
                Row::Text(words) => {
                    let lines = wrap(&[(words.clone(), false)], wide, 2, |s, _| font.width(s, TEXT));
                    let top = y + if lines.len() < 2 { 20.0 } else { 10.0 };
                    for (n, line) in lines.iter().enumerate() {
                        let line: String = line.iter().map(|piece| piece.0.as_str()).collect();
                        list.push(text([left, top + n as f32 * 20.0, wide, 20.0], line, TEXT, false, Align::Left, white(0.95)));
                    }
                }
                Row::Files { name, more } => {
                    list.push(El { rect: [left, y + 18.0, 24.0, 24.0], icon: Some((Icon::File, 20.0, white(0.95))), ..Default::default() });
                    let top = y + if *more == 0 { 20.0 } else { 10.0 };
                    list.push(text([left + 34.0, top, wide - 34.0, 20.0], name.clone(), TEXT, true, Align::Left, white(0.95)));
                    if *more > 0 {
                        list.push(text([left + 34.0, y + 32.0, wide - 34.0, 18.0], format!("+{more} more"), SMALL, false, Align::Left, white(0.62)));
                    }
                }
                Row::Picture { thumbnail, size: (w, h) } => {
                    let mut x = left;
                    if let Some(picture) = thumbnail {
                        let scale = (96.0 / picture.width() as f32).min(48.0 / picture.height() as f32);
                        let (pw, ph) = (picture.width() as f32 * scale, picture.height() as f32 * scale);
                        list.push(El { rect: [left, y + (ROW - ph) / 2.0, pw, ph], radius: 6.0, image: Some(picture.clone()), ..Default::default() });
                        x += pw + 12.0;
                    }
                    list.push(text([x, y + 20.0, left + wide - x, 20.0], format!("{w} × {h}"), SMALL, false, Align::Left, white(0.62)));
                }
            }
            if matches!(self.hover, Some(Id::Row(s) | Id::Close(s)) if s == entry.seq) {
                list.push(El { rect: [PAD + inner - 34.0, y + 7.0, 26.0, 26.0], radius: 13.0, fill: Some(white(0.13)), icon: Some((Icon::Cross, 11.0, white(0.95))), id: Some(Id::Close(entry.seq)), skip: true, ..Default::default() });
            }
        }
        layout.view = [0.0, HEAD, WIDTH, (height - HEAD - 1.0).max(0.0)];
        layout.size = (WIDTH, height);
        layout.finish(self.unit, &mut self.scroll, tall);
        self.layout = layout;
        if moved {
            self.reveal();
        }
    }

    /// Scroll the focused row into view.
    fn reveal(&mut self) {
        if let Some(focus) = self.focus {
            self.scroll += self.layout.reveal(focus) / self.unit;
            self.layout.scroll = self.scroll * self.unit;
        }
    }

    fn act(&self, id: Id) -> Ask {
        match id {
            Id::Clear => Ask::Clear,
            Id::Row(seq) => Ask::Pick(seq),
            Id::Close(seq) => Ask::Remove(seq),
        }
    }

    pub fn key(&mut self, key: Key, shift: bool) -> Option<Ask> {
        match key {
            Key::Escape => return Some(Ask::Close),
            Key::Enter | Key::Text(" ") => return self.focus.map(|f| self.act(f)),
            Key::Delete => {
                return match self.focus {
                    Some(Id::Row(seq)) => Some(Ask::Remove(seq)),
                    _ => None,
                };
            }
            Key::Tab => self.focus = self.layout.next(self.focus, if shift { -1 } else { 1 }),
            Key::Up | Key::Down => {
                let step = if key == Key::Up { -1 } else { 1 };
                let at = self.order.iter().position(|&s| self.focus == Some(Id::Row(s)));
                let n = self.order.len() as isize;
                let to = at.map_or(if step > 0 { 0 } else { n - 1 }, |at| (at as isize + step).rem_euclid(n.max(1)));
                self.focus = self.order.get(to.max(0) as usize).map(|&s| Id::Row(s));
            }
            _ => return None,
        }
        self.reveal();
        None
    }

    /// The pointer is at `at` in the panel, or gone; whether what it is over changed.
    pub fn motion(&mut self, at: Option<(f32, f32)>) -> bool {
        let under = at.and_then(|(x, y)| self.layout.hit(x, y)).map(|h| h.0);
        std::mem::replace(&mut self.hover, under) != under
    }

    pub fn over(&self) -> bool {
        self.hover.is_some()
    }

    pub fn press(&mut self) {
        self.pressed = self.hover;
    }

    pub fn release(&mut self) -> Option<Ask> {
        let id = self.pressed.take().filter(|&p| Some(p) == self.hover)?;
        Some(self.act(id))
    }

    /// Scroll the rows; whether they moved.
    pub fn wheel(&mut self, travel: f32) -> bool {
        let before = self.scroll;
        self.scroll = (self.scroll + travel * 2.0).clamp(0.0, (self.layout.tall - self.layout.view[3]).max(0.0) / self.unit);
        self.layout.scroll = self.scroll * self.unit;
        if travel.abs() < NOTCH {
            self.stage.follow();
        }
        self.scroll != before
    }

    pub fn paint(&mut self, fonts: (&Font, &Font), accent: [f32; 3], scale: u32) -> Option<Pixmap> {
        let brush: Brush<Id> = Brush { regular: fonts.0, bold: fonts.1, accent, zoom: self.unit, scale, hover: self.hover, focus: self.focus };
        self.stage.compose(&self.layout.scene((0, 0)), &brush, self.hover, self.pressed, self.focus)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UTF8: &str = TEXTS[0];

    fn part(mime: &'static str, bytes: &[u8]) -> (&'static str, Arc<[u8]>) {
        (mime, bytes.into())
    }

    fn copy(history: &mut History, parts: Parts) -> u64 {
        let seq = history.copied();
        history.keep(seq, parts);
        seq
    }

    fn say(history: &mut History, words: &str) -> u64 {
        copy(history, vec![part(UTF8, words.as_bytes())])
    }

    fn kept(history: &History) -> Vec<String> {
        history.entries.iter().map(|e| data(&e.parts, UTF8).map_or_else(String::new, |d| String::from_utf8_lossy(d).into_owned())).collect()
    }

    fn offered(types: &[&str]) -> Offered {
        let mut offer = Offered::default();
        types.iter().for_each(|t| offer.add(t));
        offer
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut out = Pixmap::new(width, height).unwrap();
        out.fill(resvg::tiny_skia::Color::from_rgba8(200, 0, 0, 255));
        out.encode_png().unwrap()
    }

    #[test]
    fn a_secret_is_never_asked_for() {
        assert_eq!(offered(&[UTF8, SECRET, "text/html"]).wanted(), Vec::<&str>::new());
        assert_eq!(offered(&[SECRET, UTF8, MARKER]).wanted(), Vec::<&str>::new());
        let mut history = History::default();
        say(&mut history, "before");
        history.copied();
        assert!(history.reoffer().is_none(), "nor is the one before offered in its place");
        assert_eq!(kept(&history), ["before"]);
    }

    #[test]
    fn one_text_the_known_types_and_a_picture_only_without_text() {
        assert_eq!(offered(&["TARGETS", "text/plain", "text/html", PNG, UTF8]).wanted(), [UTF8, "text/html"]);
        assert_eq!(offered(&["text/plain", "UTF8_STRING"]).wanted(), ["UTF8_STRING"]);
        assert_eq!(offered(&[PNG, "text/html", "image/jpeg"]).wanted(), ["text/html", PNG]);
        assert_eq!(offered(&[UTF8, MARKER]).wanted(), Vec::<&str>::new(), "our own");
        assert_eq!((names(UTF8), names("text/html")), (TEXTS.to_vec(), vec!["text/html"]));
        assert_eq!(data(&vec![part(UTF8, b"a")], "UTF8_STRING").map(|d| &d[..]), Some(&b"a"[..]));
    }

    #[test]
    fn what_is_too_large_or_blank_is_not_kept_and_the_oldest_go_first() {
        let mut history = History::default();
        say(&mut history, " \n\t ");
        copy(&mut history, vec![part(UTF8, &vec![b'a'; TEXT_LIMIT + 1])]);
        copy(&mut history, vec![part(UTF8, b"a"), part("text/html", &vec![b'a'; TEXT_LIMIT + 1])]);
        copy(&mut history, vec![part(PNG, &vec![0; PICTURE_LIMIT + 1])]);
        copy(&mut history, vec![part("text/html", b"")]);
        assert!(history.entries.is_empty() && history.reoffer().is_none());
        for i in 0..30 {
            say(&mut history, &i.to_string());
        }
        assert_eq!((history.entries.len(), kept(&history)[0].as_str(), kept(&history)[MOST - 1].as_str()), (MOST, "29", "5"));
        for i in 0..6 {
            let mut picture = png(2, 2);
            picture.resize(PICTURE_LIMIT, i);
            copy(&mut history, vec![part(PNG, &picture)]);
        }
        assert!(history.entries.iter().map(Entry::bytes).sum::<usize>() < TOTAL);
        assert_eq!(history.entries.len(), 3, "three pictures of 16 MiB leave no room for a fourth with them");
    }

    #[test]
    fn the_same_again_moves_to_the_top_and_order_is_that_of_copying() {
        let mut history = History::default();
        say(&mut history, "a");
        say(&mut history, "b");
        say(&mut history, "a");
        assert_eq!(kept(&history), ["a", "b"]);
        let (slow, quick) = (history.copied(), history.copied());
        history.keep(quick, vec![part(UTF8, b"new")]);
        history.keep(slow, vec![part(UTF8, b"old")]);
        assert_eq!(kept(&history), ["new", "old", "a", "b"]);
        let slow = history.copied();
        say(&mut history, "b");
        history.keep(slow, vec![part(UTF8, b"b")]);
        assert_eq!(kept(&history), ["b", "new", "old", "a"], "an older copy of it does not move it down");
    }

    #[test]
    fn only_the_last_thing_copied_is_offered_again() {
        let mut history = History::default();
        assert!(history.reoffer().is_none());
        let a = say(&mut history, "a");
        assert_eq!(history.reoffer().map(|r| r.0), Some(a));
        let b = history.copied();
        assert!(history.reoffer().is_none(), "still being read, or never kept");
        history.keep(b, vec![part(UTF8, b"b")]);
        assert_eq!(history.reoffer().map(|r| r.0), Some(b));
        history.remove(b);
        assert!(history.reoffer().is_none(), "removed");
        let (seq, parts) = history.pick(a).unwrap();
        assert_eq!((history.reoffer().map(|r| r.0), parts.len()), (Some(seq), 1));
        history.clear();
        assert!(history.reoffer().is_none() && history.pick(seq).is_none());
    }

    #[test]
    fn a_row_says_the_text_the_files_or_the_picture() {
        let of = |parts: Parts| row(&parts).unwrap();
        let Row::Text(words) = of(vec![part(UTF8, b"\n one\ttwo\x07\x1b\r\nthree")]) else { panic!() };
        assert_eq!(words, "one two\nthree");
        let Row::Text(words) = of(vec![part(UTF8, &vec![b'a'; TEXT_LIMIT])]) else { panic!() };
        assert_eq!(words.len(), 400);
        let uris = b"# a comment\r\nfile:///home/me/My%20file%0A.txt\r\nfile:///tmp/b\r\n";
        let Row::Files { name, more } = of(vec![part(UTF8, b"/home/me/My file.txt"), part("text/uri-list", uris)]) else { panic!() };
        assert_eq!((name.as_str(), more), ("My file .txt", 1));
        let Row::Files { name, more } = of(vec![part("x-special/gnome-copied-files", b"cut\nfile:///tmp/dir/")]) else { panic!() };
        assert_eq!((name.as_str(), more), ("dir", 0));
        let Row::Picture { thumbnail, size } = of(vec![part(PNG, &png(400, 100))]) else { panic!() };
        let thumbnail = thumbnail.unwrap();
        assert_eq!((size, thumbnail.width(), thumbnail.height(), thumbnail.data()[0]), ((400, 100), 192, 48, 200));
        assert!(row(&vec![part(PNG, b"not a picture")]).is_none());
        // A header alone, claiming too much, is never decoded.
        let mut huge = png(2, 2);
        huge[16..24].copy_from_slice(&[0, 0, 0x27, 0x10, 0, 0, 0x27, 0x10]);
        let Row::Picture { thumbnail, size } = of(vec![part(PNG, &huge)]) else { panic!() };
        assert!(thumbnail.is_none() && size == (10_000, 10_000));
    }

    fn built(history: &History, font: &Font) -> List {
        let mut list = List::new(1.0, TALLEST);
        list.build(&history.entries, font);
        list
    }

    fn many(n: usize) -> History {
        let mut history = History::default();
        for i in 0..n {
            say(&mut history, &i.to_string());
        }
        history
    }

    #[test]
    fn the_keyboard_moves_and_keeps_the_focus_in_view() {
        let font = Font::load("sans").unwrap();
        let history = many(20);
        let mut list = built(&history, &font);
        let seqs: Vec<u64> = history.entries.iter().map(|e| e.seq).collect();
        assert_eq!(list.focus, Some(Id::Row(seqs[0])), "the last copy, ready to paste");
        assert_eq!(list.key(Key::Enter, false), Some(Ask::Pick(seqs[0])));
        list.key(Key::Up, false);
        assert_eq!((list.focus, list.scroll > 0.0), (Some(Id::Row(seqs[19])), true), "round to the last");
        let [_, y, _, h] = list.layout.rect(Id::Row(seqs[19])).unwrap();
        assert!(y >= HEAD && y + h <= TALLEST);
        list.key(Key::Down, false);
        assert_eq!(list.focus, Some(Id::Row(seqs[0])));
        assert!(list.layout.rect(Id::Row(seqs[0])).unwrap()[1] >= HEAD);
        assert_eq!(list.key(Key::Delete, false), Some(Ask::Remove(seqs[0])));
        assert_eq!(list.key(Key::Escape, false), Some(Ask::Close));
        assert!(list.wheel(100.0) && list.wheel(-10_000.0) && list.scroll == 0.0);
    }

    #[test]
    fn a_removed_row_leaves_the_focus_in_its_place() {
        let font = Font::load("sans").unwrap();
        let mut history = many(3);
        let mut list = built(&history, &font);
        list.key(Key::Down, false);
        let (second, third) = (history.entries[1].seq, history.entries[2].seq);
        history.remove(second);
        list.build(&history.entries, &font);
        assert_eq!(list.focus, Some(Id::Row(third)));
        history.clear();
        list.build(&history.entries, &font);
        assert_eq!(list.focus, None);
        assert!(list.layout.fixed.iter().any(|el| el.label.as_ref().is_some_and(|l| l.text == "Nothing copied yet")));
        assert!(list.layout.rect(Id::Clear).is_none() && list.key(Key::Enter, false).is_none());
    }

    #[test]
    fn the_pointer_shows_the_close_button_and_clicks() {
        let font = Font::load("sans").unwrap();
        let history = many(2);
        let mut list = built(&history, &font);
        let seq = history.entries[1].seq;
        let click = |list: &mut List, id| {
            let [x, y, w, h] = list.layout.rect(id).unwrap();
            list.motion(Some((x + w / 2.0, y + h / 2.0)));
            list.build(&history.entries, &font);
            list.press();
            list.release()
        };
        assert!(list.layout.rect(Id::Close(seq)).is_none());
        assert_eq!(click(&mut list, Id::Row(seq)), Some(Ask::Pick(seq)));
        assert_eq!(click(&mut list, Id::Close(seq)), Some(Ask::Remove(seq)));
        assert_eq!(click(&mut list, Id::Clear), Some(Ask::Clear));
    }
}

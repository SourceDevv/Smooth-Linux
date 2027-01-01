//! The Start menu and its search, after Smooth's (crates/shell/src/views/start.rs, by fursonek,
//! GPL-3.0): its sizes, its texts and the way typing turns the one into the other. The model, `Start`,
//! is free of Wayland; `StartPanel` adds what runs beside the loop and `Pill` opens it.
//!
//! Everything is laid out in units, the sizes at zoom 1, and scaled once at the end.
use crate::launcher::apps::Catalog;
use crate::paint::ease::{Move, NOTCH, SWITCH, Scene, Stage};
use crate::panels::edit::Field;
use crate::panels::finder::{self, Act, Chosen, Entry, Hit, Kind, Recent, Search, Sources};
use crate::panels::home::{Effect, Key};
use crate::panels::panel::MENU_ZOOM;
use crate::pills::place::Place;
use crate::services::system::Session;
use crate::paint::text::Font;
use crate::paint::ui::{self, Align, Brush, Icon, TextBox, label, white};
use crate::{Pill, paint::icons, panels::panel, launcher::pinfile};
use resvg::tiny_skia::Pixmap;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};

const PAD: f32 = 18.0;
const FIELD: f32 = 48.0;
/// Width at rest and while searching.
const REST: f32 = 640.0;
const SEARCH: f32 = 800.0;
/// Where the part under the field begins.
const TITLE: f32 = ui::HEAD / MENU_ZOOM;
const TEXT: f32 = ui::TEXT / MENU_ZOOM;
const SMALL: f32 = ui::SMALL / MENU_ZOOM;
// The small menus, but for the letters.
const MENU_TEXT: f32 = ui::MENU_TEXT / MENU_ZOOM;
const MENU_ROW: f32 = ui::MENU_ROW / MENU_ZOOM;
const MENU_PAD: f32 = ui::MENU_PAD / MENU_ZOOM;
const MENU_LINE: f32 = ui::MENU_SEPARATOR / MENU_ZOOM;
const BODY: f32 = PAD + FIELD + 12.0;
const FOOT: f32 = 40.0;
const TILE: f32 = 92.0;
const COLUMN: f32 = 604.0 / 6.0;
const COLUMNS: usize = 6;
const ICON: f32 = 40.0;
/// The card's icon.
const LARGE: f32 = 58.0;
const HEADER: f32 = 30.0;
const HEADING: f32 = 34.0;
const FILE: f32 = 48.0;
const ROW: f32 = 50.0;
const ROWS: usize = 7;
/// The card without its further actions, and one of those.
const CARD: f32 = 198.0;
const LINE: f32 = 34.0;
/// What the key hints and the room around them take below the results.
const HINTS: f32 = 12.0 + 20.0 + PAD;
const RECENT: usize = 6;
/// The most of the screen's height the menu takes at rest.
const MOST: f32 = 0.62;
/// The tallest a search gets without long lists of actions, which the panel's zoom is fitted to.
pub const TALL: f32 = BODY + ROWS as f32 * ROW + HINTS;

/// What can be clicked or focused.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Id {
    Field,
    /// Indices into what the section shows.
    Pin(usize),
    Recent(usize),
    App(usize),
    Letters,
    Me,
    Settings,
    Lock,
    Power,
    /// A search result, the card's button and its further actions.
    Result(usize),
    Open,
    More(usize),
    /// A line of the small menu.
    Choice(usize),
}

/// What a line of the small menu does.
#[derive(Clone, PartialEq, Debug)]
enum Choice {
    Session(Session),
    /// Scroll the apps to here.
    Letter(f32),
    Pin { path: PathBuf, start: bool, pin: bool },
    Run(Act),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Popup {
    Power,
    Letters,
    /// The menu of the app at `entry`, at a point of the content.
    App { entry: usize, at: (f32, f32) },
}

type El = ui::El<Id>;

/// An icon as the worker hands it over: the file it came from and its picture.
type Made = (String, Option<PathBuf>, Option<Pixmap>);
/// What to load: the key it is kept under and the names to try.
type Wanted = (String, Vec<String>);

/// The pictures of the icons, kept from one opening to the next.
#[derive(Default)]
pub struct Icons {
    /// Side of the pictures in pixels; another size starts over.
    size: u32,
    made: HashMap<String, (Option<PathBuf>, Option<Arc<Pixmap>>)>,
    /// The one large icon the card shows.
    large: Option<(String, Arc<Pixmap>)>,
    /// The recent files and the user's picture as last read, shown until they are read again.
    recent: Vec<Recent>,
    face: Option<Arc<Pixmap>>,
}

impl Icons {
    /// Keep what `wanted` names at `size`, and give back what is still to load.
    fn keep(&mut self, size: u32, wanted: Vec<Wanted>) -> Vec<Wanted> {
        if size != self.size {
            *self = Icons { size, recent: std::mem::take(&mut self.recent), face: self.face.take(), ..Default::default() };
        }
        let names: HashSet<&String> = wanted.iter().map(|w| &w.0).collect();
        self.made.retain(|key, _| names.contains(key));
        let mut seen = HashSet::new();
        wanted.into_iter().filter(|w| !self.made.contains_key(&w.0) && seen.insert(w.0.clone())).collect()
    }

    fn add(&mut self, (key, path, picture): Made) {
        self.made.insert(key, (path, picture.map(Arc::new)));
    }

    fn get(&self, key: &str) -> Option<Arc<Pixmap>> {
        self.made.get(key)?.1.clone()
    }

    /// The icon of `key` at `size`, loaded at once: the card shows one at a time.
    fn large(&mut self, key: &str, size: u32) -> Option<Arc<Pixmap>> {
        if self.large.as_ref().is_none_or(|(k, p)| k != key || p.width() != size) {
            let picture = icons::load(self.made.get(key)?.0.as_deref()?, size)?;
            self.large = Some((key.to_string(), Arc::new(picture)));
        }
        self.large.as_ref().map(|l| l.1.clone())
    }
}

/// The name an icon is kept under.
fn key_of(names: &[String]) -> String {
    names.join("\n")
}

/// What the threads hand over.
enum Arrived {
    Icon(Made),
    Recent(Vec<Recent>),
    Face(Option<Pixmap>),
}

/// The threads that look icons up and draw them, and read the files, so that the loop does not.
struct Loader {
    answers: Receiver<Arrived>,
    wake: Arc<OwnedFd>,
    _woken: Arc<OwnedFd>,
}

/// A read of the recent files is under way; a mount that hangs must not gather threads.
static READING: AtomicBool = AtomicBool::new(false);

fn tell(send: &Sender<Arrived>, woken: &OwnedFd, arrived: Arrived) -> bool {
    let sent = send.send(arrived).is_ok();
    let _ = rustix::io::write(woken, &[1]);
    sent
}

fn made(catalog: &Catalog, (key, names): &Wanted, size: u32) -> Arrived {
    let path = names.iter().find_map(|n| catalog.icon(n));
    let picture = path.as_deref().and_then(|p| icons::load(p, size));
    Arrived::Icon((key.clone(), path, picture))
}

/// The user's picture and the recent files with their icons. Any of these may hang.
fn read_files(catalog: &Catalog, size: u32, face: u32, send: &Sender<Arrived>, woken: &OwnedFd) {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let path = home.and_then(|home| finder::face(&home, &std::env::var("USER").unwrap_or_default()));
    tell(send, woken, Arrived::Face(path.and_then(|p| icons::load(&p, face))));
    let bytes = finder::recent_file().and_then(|p| std::fs::read(p).ok());
    let recent = bytes.map(|b| finder::recent(&String::from_utf8_lossy(&b), 40)).unwrap_or_default();
    // Those in view come with their pictures.
    let mut seen = HashSet::new();
    let mut wanted = recent.iter().map(|r| (key_of(&r.icon), r.icon.clone())).filter(|w| seen.insert(w.0.clone()));
    for w in wanted.by_ref().take(RECENT) {
        tell(send, woken, made(catalog, &w, size));
    }
    let rest: Vec<Wanted> = wanted.collect();
    tell(send, woken, Arrived::Recent(recent));
    for w in &rest {
        tell(send, woken, made(catalog, w, size));
    }
}

impl Loader {
    /// Load in about the order given; the threads end with their work, or with this.
    fn new(catalog: Catalog, wanted: Vec<Wanted>, size: u32, face: u32) -> std::io::Result<Loader> {
        let (wake, woken) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC | rustix::pipe::PipeFlags::NONBLOCK)?;
        let (wake, woken) = (Arc::new(wake), Arc::new(woken));
        let (send, answers) = mpsc::channel();
        if !READING.swap(true, Ordering::Relaxed) {
            let (catalog, send, woken) = (catalog.clone(), send.clone(), woken.clone());
            std::thread::Builder::new().name("recent".to_string()).spawn(move || {
                read_files(&catalog, size, face, &send, &woken);
                READING.store(false, Ordering::Relaxed);
            })?;
        }
        let shared = Arc::new((catalog, wanted, AtomicUsize::new(0)));
        // A lookup takes a few milliseconds; a few at once fill the screen in a moment.
        for _ in 0..std::thread::available_parallelism().map_or(1, |n| n.get().min(4)) {
            let (shared, send, woken) = (shared.clone(), send.clone(), woken.clone());
            std::thread::Builder::new().name("icons".to_string()).spawn(move || {
                let (catalog, wanted, next) = &*shared;
                while let Some(w) = wanted.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if !tell(&send, &woken, made(catalog, w, size)) {
                        return;
                    }
                }
            })?;
        }
        // Kept here too, so that the pipe does not close under the loop when the threads are done.
        Ok(Loader { answers, wake, _woken: woken })
    }

    /// Take what has arrived: the icons into `icons`, the rest into what is returned, with the
    /// keys that came, and whether there is more to come.
    fn take(&self, icons: &mut Icons) -> (Vec<String>, Vec<Arrived>, bool) {
        let mut bytes = [0_u8; 256];
        while rustix::io::read(&*self.wake, &mut bytes).is_ok_and(|n| n > 0) {}
        let (mut came, mut other) = (Vec::new(), Vec::new());
        loop {
            match self.answers.try_recv() {
                Ok(Arrived::Icon(made)) => {
                    came.push(made.0.clone());
                    icons.add(made);
                }
                Ok(arrived) => other.push(arrived),
                Err(TryRecvError::Empty) => return (came, other, true),
                Err(TryRecvError::Disconnected) => return (came, other, false),
            }
        }
    }
}

/// What Start is opened with.
pub struct Data {
    pub entries: Vec<Entry>,
    pub recent: Vec<Recent>,
    /// The .desktop files pinned to Start and to the taskbar.
    pub pinned: Vec<PathBuf>,
    pub taskbar: Vec<PathBuf>,
    pub chosen: Chosen,
    /// Where `chosen` is saved.
    pub chosen_file: Option<PathBuf>,
    /// The web search, by its place in `finder::ENGINES`.
    pub engine: usize,
    /// Whether files are searched by an index; without it the recent ones are.
    pub index: bool,
    pub name: String,
    pub face: Option<Arc<Pixmap>>,
}

pub struct Start {
    data: Data,
    /// The entries that are apps, not settings pages, and those pinned among them.
    apps: Vec<usize>,
    pins: Vec<usize>,
    /// What the file index answered for the query.
    files: Vec<PathBuf>,
    field: Field,
    hits: Vec<Hit>,
    selected: usize,
    pub focus: Option<Id>,
    pub hover: Option<Id>,
    popup: Option<Popup>,
    /// How far the part under the field is scrolled, in units.
    scroll: f32,
    zoom: f32,
    scale: u32,
    /// The tallest the panel may be, in units.
    room: f32,
    icons: Rc<RefCell<Icons>>,
    /// Laid out by `build`, in logical pixels: what stays, what scrolls (from the top of its area)
    /// and the small menu over both.
    fixed: Vec<El>,
    body: Vec<El>,
    menu: Vec<El>,
    /// What the lines of the menu do.
    choices: Vec<Choice>,
    /// Where the scrolled part is and how tall its content is, in units.
    area: [f32; 4],
    content: f32,
    height: f32,
    /// The tallest it is at rest, in units.
    rest: f32,
    /// What the pointer is held down on.
    pub pressed: Option<Id>,
    /// The point the small menu grows from, in units.
    anchor: (f32, f32),
    pub stage: Stage<Id>,
}

fn rows(count: usize) -> f32 {
    count.div_ceil(COLUMNS) as f32 * TILE
}

fn zoomed(mut el: El, z: f32) -> El {
    el.rect = el.rect.map(|v| v * z);
    el.radius *= z;
    if let Some(l) = &mut el.label {
        l.size *= z;
    }
    if let Some(i) = &mut el.icon {
        i.1 *= z;
    }
    if let Some(f) = &mut el.field {
        f.size *= z;
    }
    el
}

fn text(rect: [f32; 4], s: impl Into<String>, size: f32, bold: bool, align: Align, ink: f32) -> El {
    El { rect, label: label(s, size, bold, align, white(ink)), ..Default::default() }
}

impl Start {
    pub fn new(data: Data, icons: Rc<RefCell<Icons>>, zoom: f32, scale: u32, room: f32) -> Start {
        let mut start = Start {
            apps: (0..data.entries.len()).filter(|&i| !data.entries[i].settings_page).collect(),
            pins: Vec::new(),
            data,
            files: Vec::new(),
            field: Field::default(),
            hits: Vec::new(),
            selected: 0,
            focus: None,
            hover: None,
            popup: None,
            scroll: 0.0,
            zoom,
            scale,
            room: room / zoom,
            icons,
            fixed: Vec::new(),
            body: Vec::new(),
            menu: Vec::new(),
            choices: Vec::new(),
            area: [0.0; 4],
            content: 0.0,
            height: 0.0,
            rest: room / zoom,
            pressed: None,
            anchor: (0.0, 0.0),
            stage: Stage::new(),
        };
        start.pins = start.entries_of(&start.data.pinned);
        start
    }

    fn entries_of(&self, paths: &[PathBuf]) -> Vec<usize> {
        paths.iter().filter_map(|p| self.apps.iter().copied().find(|&i| self.data.entries[i].path == *p)).collect()
    }

    /// The recent files and the user's picture, read anew: whether they differ from those shown.
    pub fn set_files(&mut self, recent: Option<Vec<Recent>>, face: Option<Option<Arc<Pixmap>>>) -> bool {
        let mut changed = false;
        if let Some(face) = face {
            changed = face.as_ref().map(|f| f.data()) != self.data.face.as_ref().map(|f| f.data());
            self.data.face = face;
        }
        if let Some(recent) = recent
            && !recent.iter().map(|r| (&r.path, &r.name)).eq(self.data.recent.iter().map(|r| (&r.path, &r.name)))
        {
            self.data.recent = recent;
            if matches!(self.focus, Some(Id::Recent(_))) {
                self.focus = None;
            }
            if self.searching() {
                self.look();
            }
            changed = true;
        }
        changed
    }

    /// The pins changed.
    pub fn set_pins(&mut self, pinned: Vec<PathBuf>, taskbar: Vec<PathBuf>) {
        (self.data.pinned, self.data.taskbar) = (pinned, taskbar);
        self.pins = self.entries_of(&self.data.pinned);
        self.focus = None;
    }

    pub fn searching(&self) -> bool {
        !self.field.text.trim().is_empty()
    }

    pub fn query(&self) -> &str {
        self.field.text.trim()
    }

    pub fn width(&self) -> f32 {
        if self.searching() { SEARCH * self.zoom } else { REST * self.zoom }
    }

    pub fn height(&self) -> f32 {
        self.height * self.zoom
    }

    pub fn max_width(&self) -> f32 {
        SEARCH * self.zoom
    }

    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    /// Every icon there may be, those in view first.
    fn wanted(&self) -> Vec<Wanted> {
        let named = |names: &[String]| (key_of(names), names.to_vec());
        let entry = |&i: &usize| named(&self.data.entries[i].icon.iter().cloned().collect::<Vec<_>>());
        let recent = self.data.recent.iter().take(RECENT).map(|r| named(&r.icon));
        // What the results use besides.
        let results = ["text-x-generic", "accessories-calculator", "internet-web-browser"].map(|n| named(&[n.to_string()]));
        let pages = (0..self.data.entries.len()).filter(|&i| self.data.entries[i].settings_page);
        self.pins
            .iter()
            .map(entry)
            .chain(recent)
            .chain(self.apps.iter().map(entry))
            .chain(results)
            .chain(self.data.recent.iter().skip(RECENT).map(|r| named(&r.icon)))
            .chain(pages.map(|i| entry(&i)))
            .collect()
    }

    /// The keys of the icons that are on screen.
    fn in_view(&self) -> Vec<String> {
        let z = self.zoom;
        let (top, bottom) = (self.scroll * z, (self.scroll + self.area[3]) * z);
        let entry = |i: usize| key_of(&self.data.entries[i].icon.iter().cloned().collect::<Vec<_>>());
        if self.searching() {
            return self.hits.iter().take(ROWS).map(|h| key_of(&h.icon)).collect();
        }
        let shown = self.body.iter().filter(|e| e.rect[1] < bottom && e.rect[1] + e.rect[3] > top);
        shown
            .filter_map(|e| match e.id? {
                Id::Pin(i) => Some(entry(self.pins[i])),
                Id::App(i) => Some(entry(self.apps[i])),
                Id::Recent(i) => Some(key_of(&self.data.recent[i].icon)),
                _ => None,
            })
            .collect()
    }

    /// An app's or a file's icon at `rect`; a neutral tile with the initial while there is none.
    fn picture(&self, out: &mut Vec<El>, rect: [f32; 4], key: &str, name: &str) {
        match self.icons.borrow().get(key) {
            Some(image) => out.push(El { rect, image: Some(image), ..Default::default() }),
            None => {
                let initial: String = name.chars().next().into_iter().flat_map(char::to_uppercase).collect();
                out.push(El { radius: rect[2] * 0.26, fill: Some(white(0.09)), ..text(rect, initial, rect[2] * 0.42, true, Align::Centre, 0.6) });
            }
        }
    }

    fn entry_key(&self, i: usize) -> String {
        key_of(&self.data.entries[i].icon.iter().cloned().collect::<Vec<_>>())
    }

    /// A tile of the grid whose cell starts at `(x, y)`.
    fn tile(&self, out: &mut Vec<El>, (x, y): (f32, f32), id: Id, entry: usize) {
        let name = &self.data.entries[entry].name;
        out.push(El { rect: [x + 4.0, y + 3.0, COLUMN - 8.0, TILE - 6.0], radius: 16.0, id: Some(id), ..Default::default() });
        self.picture(out, [x + (COLUMN - ICON) / 2.0, y + 15.0, ICON, ICON], &self.entry_key(entry), name);
        out.push(text([x + 5.0, y + TILE - 31.0, COLUMN - 10.0, 20.0], name, SMALL, false, Align::Centre, 0.95));
    }

    /// The part under the field at rest, from its own top, and its height.
    fn scrolled_part(&self) -> (Vec<El>, f32) {
        let mut out = Vec::new();
        let inner = REST - PAD * 2.0;
        let heading = |out: &mut Vec<El>, y: f32, h: f32, s: &str| out.push(text([6.0, y, inner - 12.0, h], s, SMALL, true, Align::Left, 0.62));
        let cell = |i: usize, y: f32| ((i % COLUMNS) as f32 * COLUMN, y + (i / COLUMNS) as f32 * TILE);
        heading(&mut out, 0.0, HEADER, "Pinned");
        let mut y = HEADER;
        if self.pins.is_empty() {
            out.push(text([6.0, y, inner, TILE], "Right-click an app to pin it here", TEXT, false, Align::Left, 0.4));
        }
        for (i, &entry) in self.pins.iter().enumerate() {
            self.tile(&mut out, cell(i, y), Id::Pin(i), entry);
        }
        y += rows(self.pins.len()).max(TILE);
        let files = self.data.recent.len().min(RECENT);
        if files > 0 {
            heading(&mut out, y, HEADING, "Recent");
            y += HEADING;
            let wide = (inner - 6.0) / 2.0;
            for (i, file) in self.data.recent.iter().take(files).enumerate() {
                let (x, top) = ((i % 2) as f32 * (wide + 6.0), y + (i / 2) as f32 * FILE);
                out.push(El { rect: [x + 2.0, top + 2.0, wide - 4.0, FILE - 4.0], radius: 12.0, id: Some(Id::Recent(i)), ..Default::default() });
                self.picture(&mut out, [x + 11.0, top + (FILE - 26.0) / 2.0, 26.0, 26.0], &key_of(&file.icon), &file.name);
                out.push(text([x + 48.0, top, wide - 56.0, FILE], &file.name, TEXT, false, Align::Left, 0.95));
            }
            y += files.div_ceil(2) as f32 * FILE;
        }
        if !self.apps.is_empty() {
            heading(&mut out, y, HEADING, "All apps");
            out.push(El { radius: 9.0, id: Some(Id::Letters), ..text([inner - 50.0, y + 5.0, 44.0, 24.0], "A–Z", SMALL, true, Align::Centre, 0.62) });
            y += HEADING;
            for (i, &entry) in self.apps.iter().enumerate() {
                self.tile(&mut out, cell(i, y), Id::App(i), entry);
            }
            y += rows(self.apps.len());
        }
        (out, y)
    }

    /// The panel's height at rest: the first rows of pins, the recent files and enough of all apps
    /// to see that there is more below.
    fn rest_height(&self) -> f32 {
        let pins = HEADER + rows(self.pins.len()).clamp(TILE, TILE * 3.0);
        let files = match self.data.recent.len().min(RECENT) {
            0 => 0.0,
            n => HEADING + n.div_ceil(2) as f32 * FILE,
        };
        let apps = if self.apps.is_empty() { 0.0 } else { HEADING + 2.4 * TILE };
        (BODY + pins + files + apps + 10.0 + FOOT + PAD).min(self.rest)
    }

    /// The height while searching: enough for the card of any result, so it stays while going
    /// through the list.
    fn search_height(&self) -> f32 {
        let list = self.hits.len().min(ROWS) as f32 * ROW;
        let list = self.hits.iter().take(ROWS).map(|h| CARD + h.more.len() as f32 * LINE).fold(list.max(CARD + 3.0 * LINE), f32::max);
        (BODY + list + HINTS).min(self.room)
    }

    fn footer(&self, out: &mut Vec<El>) {
        let y = self.height - PAD - FOOT;
        out.push(El { rect: [PAD - 4.0, y + 1.0, 260.0, FOOT - 2.0], radius: 16.0, id: Some(Id::Me), ..Default::default() });
        let avatar = [PAD, y + 5.0, 30.0, 30.0];
        match &self.data.face {
            Some(face) => out.push(El { rect: avatar, radius: 15.0, image: Some(face.clone()), ..Default::default() }),
            None => {
                let initial: String = self.data.name.chars().next().into_iter().flat_map(char::to_uppercase).collect();
                // The accent is only known when painting; `paint` fills the circle.
                out.push(El { radius: 15.0, ..text(avatar, initial, 13.5, true, Align::Centre, 1.0) });
            }
        }
        out.push(text([PAD + 40.0, y, 210.0, FOOT], &self.data.name, TEXT, true, Align::Left, 0.95));
        for (n, (id, icon)) in [(Id::Power, Icon::Power), (Id::Lock, Icon::Lock), (Id::Settings, Icon::Settings)].into_iter().enumerate() {
            let x = REST - PAD - 38.0 - 40.0 * n as f32;
            out.push(El { rect: [x, y + 2.0, 36.0, 36.0], radius: 18.0, icon: Some((icon, 15.0, white(0.62))), id: Some(id), ..Default::default() });
        }
    }

    /// How many results are in view and the first of them.
    fn window(&self) -> (usize, usize) {
        let visible = (((self.height - BODY - HINTS) / ROW) as usize).clamp(1, ROWS);
        (visible, (self.selected + 1).saturating_sub(visible))
    }

    fn results(&self, out: &mut Vec<El>) {
        let inner = SEARCH - PAD * 2.0;
        let list = self.height - BODY - HINTS;
        let side = inner * 0.4;
        let wide = inner - side - 14.0;
        let (visible, first) = self.window();
        for (n, (i, hit)) in self.hits.iter().enumerate().skip(first).take(visible).enumerate() {
            let y = BODY + n as f32 * ROW;
            out.push(El { rect: [PAD, y + 1.5, wide, ROW - 3.0], radius: 13.0, fill: Some(white(0.11 * self.stage.eases.toward(Move::Value(Id::Result(i)), f32::from(u8::from(i == self.selected)), SWITCH))), id: Some(Id::Result(i)), ..Default::default() });
            self.picture(out, [PAD + 11.0, y + 11.0, 28.0, 28.0], &key_of(&hit.icon), &hit.title);
            out.push(text([PAD + wide - 90.0, y, 80.0, ROW], hit.kind.label(), SMALL, false, Align::Right, 0.4));
            let (x, w) = (PAD + 52.0, wide - 52.0 - 96.0);
            if hit.subtitle.is_empty() {
                out.push(text([x, y, w, ROW], &hit.title, TEXT, true, Align::Left, 0.95));
            } else {
                out.push(text([x, y + 6.5, w, 20.0], &hit.title, TEXT, true, Align::Left, 0.95));
                out.push(text([x, y + 26.0, w, 17.0], &hit.subtitle, SMALL, false, Align::Left, 0.62));
            }
        }
        let mut x = PAD;
        let y = self.height - PAD - 20.0;
        let copies = self.hits.get(self.selected).is_some_and(|h| matches!(h.act, Act::Copy(_)));
        let open = if copies { "Copy" } else { "Open" };
        for (key, key_width, what, width) in [("Enter", 32.0, open, 31.0), ("", 23.0, "Choose", 45.0), ("Esc", 20.0, "Close", 34.0)] {
            out.push(El { radius: 6.0, fill: Some(white(0.09)), ..text([x, y, key_width + 12.0, 20.0], key, SMALL, true, Align::Centre, 0.62) });
            // Up and Down are drawn: not every font has the arrows.
            if key.is_empty() {
                for (dx, icon) in [(7.0, Icon::Up), (19.0, Icon::Down)] {
                    out.push(El { rect: [x + dx, y, 10.0, 20.0], icon: Some((icon, 8.0, white(0.62))), ..Default::default() });
                }
            }
            x += key_width + 19.0;
            out.push(text([x, y, width + 4.0, 20.0], what, SMALL, false, Align::Left, 0.4));
            x += width + 18.0;
        }
        let Some(hit) = self.hits.get(self.selected) else { return };
        let left = PAD + wide + 14.0;
        out.push(El { rect: [left, BODY, side, list], radius: 16.0, fill: Some(white(0.07)), ..Default::default() });
        let (x, w) = (left + 14.0, side - 28.0);
        let mut y = BODY + 16.0;
        let at = [x + (w - LARGE) / 2.0, y + 2.0, LARGE, LARGE];
        let key = key_of(&hit.icon);
        let pixels = (LARGE * self.zoom * self.scale as f32).round() as u32;
        let large = self.icons.borrow_mut().large(&key, pixels);
        match large {
            Some(image) => out.push(El { rect: at, image: Some(image), ..Default::default() }),
            None => self.picture(out, at, &key, &hit.title),
        }
        y += 72.0;
        out.push(text([x, y, w, 24.0], &hit.title, TITLE, true, Align::Centre, 0.95));
        let under = if hit.subtitle.is_empty() { hit.kind.label() } else { &hit.subtitle };
        out.push(text([x, y + 24.0, w, 20.0], under, SMALL, false, Align::Centre, 0.62));
        y += 56.0;
        // Its fill is the accent, which `paint` knows.
        out.push(El { radius: 14.0, id: Some(Id::Open), ..text([x, y, w, 36.0], open, TEXT, true, Align::Centre, 1.0) });
        y += 36.0;
        for (i, (name, act)) in hit.more.iter().enumerate() {
            if y + LINE > BODY + list - 6.0 {
                break;
            }
            let icon = match (hit.kind, act) {
                (_, Act::Copy(_)) => Icon::Pin,
                (Kind::File, _) => Icon::File,
                _ => Icon::Plus,
            };
            out.push(El { rect: [x, y + 2.0, w, 32.0], radius: 10.0, id: Some(Id::More(i)), ..Default::default() });
            out.push(El { rect: [x + 10.0, y + 2.0, 18.0, 32.0], icon: Some((icon, 12.0, white(0.62))), ..Default::default() });
            out.push(text([x + 38.0, y + 2.0, w - 46.0, 32.0], name, TEXT, false, Align::Left, 0.95));
            y += LINE;
        }
    }

    /// The lines of the small menu that is open, but for the letters.
    fn lines(&self) -> Vec<(String, Icon, Choice)> {
        match self.popup {
            Some(Popup::Power) => [("Sleep", Icon::Sleep, Session::Sleep), ("Restart", Icon::Restart, Session::Restart), ("Shut down", Icon::Power, Session::Shutdown), ("Log out", Icon::Logout, Session::Logout)]
                .map(|(name, icon, session)| (name.to_string(), icon, Choice::Session(session)))
                .into(),
            Some(Popup::App { entry, .. }) => {
                let app = &self.data.entries[entry];
                let pin = |start: bool, list: &[PathBuf]| {
                    let pin = !list.contains(&app.path);
                    let place = if start { "Start" } else { "taskbar" };
                    let name = if pin { format!("Pin to {place}") } else { format!("Unpin from {place}") };
                    (name, Icon::Pin, Choice::Pin { path: app.path.clone(), start, pin })
                };
                let actions = app.actions.iter().map(|a| (a.name.clone(), Icon::Plus, Choice::Run(a.run.clone())));
                // Settings pages are not pinned.
                let pins = (!app.settings_page).then(|| [pin(true, &self.data.pinned), pin(false, &self.data.taskbar)]);
                pins.into_iter().flatten().chain(actions).collect()
            }
            _ => Vec::new(),
        }
    }

    /// Where each letter's apps begin, in the scrolled part.
    fn letters(&self) -> Vec<(char, f32)> {
        let Some(first) = self.body.iter().find(|e| e.id == Some(Id::App(0))) else { return Vec::new() };
        let top = first.rect[1] / self.zoom - 3.0;
        let names = self.apps.iter().map(|&i| self.data.entries[i].name.as_str());
        finder::letters(names).into_iter().map(|(letter, i)| (letter, top + (i / COLUMNS) as f32 * TILE)).collect()
    }

    fn popup_part(&mut self, width: f32) -> Vec<El> {
        self.choices.clear();
        let Some(popup) = self.popup else { return Vec::new() };
        let mut out = Vec::new();
        let plate = |rect: [f32; 4]| El { rect, radius: 14.0, fill: Some([0.11, 0.12, 0.16, 1.0]), ring: Some(white(0.14)), ..Default::default() };
        if popup == Popup::Letters {
            let letters = self.letters();
            let columns = letters.len().clamp(1, 7);
            let size = [columns as f32 * 44.0 + 16.0, letters.len().div_ceil(columns) as f32 * 44.0 + 16.0];
            let [x, y] = [(width - size[0]) / 2.0, BODY + ((self.area[3] - size[1]) / 2.0).max(0.0)];
            // From the button, wherever the list is scrolled to.
            let button = self.body.iter().find(|e| e.id == Some(Id::Letters)).map(|e| e.rect.map(|v| v / self.zoom));
            self.anchor = button.map_or((x, y), |[bx, by, bw, bh]| (self.area[0] + bx + bw / 2.0, self.area[1] + by - self.scroll + bh / 2.0));
            out.push(plate([x, y, size[0], size[1]]));
            for (i, (letter, to)) in letters.into_iter().enumerate() {
                let at = [x + 10.0 + (i % columns) as f32 * 44.0, y + 10.0 + (i / columns) as f32 * 44.0, 40.0, 40.0];
                out.push(El { radius: 10.0, id: Some(Id::Choice(i)), ..text(at, letter, 15.0, true, Align::Centre, 0.95) });
                self.choices.push(Choice::Letter(to));
            }
            return out;
        }
        let lines = self.lines();
        let longest = lines.iter().map(|l| l.0.chars().count()).max().unwrap_or(0);
        // shortcut: a width from the count of letters, as `build` has no font; long names are cut.
        let w = (56.0 + longest as f32 * 6.6).clamp(160.0, 280.0);
        // A line between the pins and what the app itself offers.
        let separator = lines.iter().position(|l| matches!(l.2, Choice::Run(_))).filter(|&i| i > 0);
        let h = lines.len() as f32 * MENU_ROW + MENU_PAD * 2.0 + separator.map_or(0.0, |_| MENU_LINE);
        let (x, y) = match popup {
            Popup::App { at: (px, py), .. } => (px.min(width - w - 8.0), if py + h > self.height - 8.0 { py - h } else { py }),
            _ => (width - PAD - w, self.height - PAD - FOOT - 6.0 - h),
        };
        let (x, y) = (x.max(8.0), y.max(8.0));
        self.anchor = match popup {
            Popup::App { at, .. } => at,
            _ => (width - PAD - 19.0, self.height - PAD - FOOT / 2.0),
        };
        out.push(El { radius: ui::MENU_RADIUS / MENU_ZOOM, ..plate([x, y, w, h]) });
        let mut top = y + MENU_PAD;
        for (i, (name, icon, choice)) in lines.into_iter().enumerate() {
            if separator == Some(i) {
                out.push(El { rect: [x, top + (MENU_LINE / 2.0).floor(), w, 1.0], fill: Some(white(0.10)), ..Default::default() });
                top += MENU_LINE;
            }
            out.push(El { rect: [x + MENU_PAD, top, w - MENU_PAD * 2.0, MENU_ROW], radius: ui::MENU_HOVER_RADIUS / MENU_ZOOM, id: Some(Id::Choice(i)), ..Default::default() });
            out.push(El { rect: [x + 12.0, top, 16.0, MENU_ROW], icon: Some((icon, 11.0, white(0.7))), ..Default::default() });
            out.push(text([x + 38.0, top, w - 48.0, MENU_ROW], name, MENU_TEXT, false, Align::Left, 0.95));
            self.choices.push(choice);
            top += MENU_ROW;
        }
        out
    }

    /// Lay everything out for the state as it is.
    pub fn build(&mut self) {
        let z = self.zoom;
        let width = if self.searching() { SEARCH } else { REST };
        let mut fixed = vec![El {
            rect: [PAD, PAD, width - PAD * 2.0, FIELD],
            radius: 14.0,
            fill: Some(white(0.07)),
            id: Some(Id::Field),
            // It has the keyboard by itself, outside the Tab order.
            skip: true,
            field: Some(TextBox { value: self.field.clone(), placeholder: "Search apps, files and the web".into(), icon: Some(Icon::Search), size: TEXT, mask: false }),
            ..Default::default()
        }];
        let mut body = Vec::new();
        if self.searching() {
            self.height = self.search_height();
            (self.area, self.content) = ([0.0; 4], 0.0);
            self.results(&mut fixed);
        } else {
            self.height = self.rest_height();
            (body, self.content) = self.scrolled_part();
            self.area = [PAD, BODY, REST - PAD * 2.0, (self.height - BODY - 10.0 - FOOT - PAD).max(0.0)];
            self.scroll = self.scroll.clamp(0.0, (self.content - self.area[3]).max(0.0));
            self.footer(&mut fixed);
        }
        self.fixed = fixed.into_iter().map(|e| zoomed(e, z)).collect();
        self.body = body.into_iter().map(|e| zoomed(e, z)).collect();
        self.menu = self.popup_part(width).into_iter().map(|e| zoomed(e, z)).collect();
    }

    /// Paint what was built last, in RGBA.
    pub fn paint(&mut self, regular: &Font, bold: &Font, accent: [f32; 3], scale: u32) -> Option<Pixmap> {
        let z = self.zoom;
        let fill = [accent[0], accent[1], accent[2], 1.0];
        // The focus ring is for the keyboard among the tiles; else the field has the caret.
        let footer = self.focus.filter(|f| matches!(f, Id::Me | Id::Settings | Id::Lock | Id::Power));
        let brush = Brush { regular, bold, accent, zoom: z, scale, hover: self.hover, focus: footer.or(Some(Id::Field)) };
        let mut fixed = self.fixed.clone();
        for el in &mut fixed {
            let avatar = el.id.is_none() && el.label.is_some() && el.rect[2] == el.rect[3] && el.radius == 15.0 * z;
            if el.id == Some(Id::Open) || avatar {
                el.fill = Some(fill);
            }
        }
        let results = if self.searching() {
            let mut hash = std::hash::DefaultHasher::new();
            for hit in &self.hits {
                (&hit.title, &hit.subtitle).hash(&mut hash);
            }
            hash.finish()
        } else {
            0
        };
        let page = usize::from(self.searching());
        let scene = Scene {
            size: (self.width(), self.height()),
            fixed: &fixed,
            list: &self.body,
            tall: self.content * z,
            view: self.area.map(|v| v * z),
            scroll: self.scroll * z,
            over: &self.menu,
            anchor: (self.anchor.0 * z, self.anchor.1 * z),
            page: (page as u64, page),
            results,
            below: (PAD + FIELD) * z,
        };
        self.stage.compose(&scene, &brush, self.hover.filter(|&id| id != Id::Field), self.pressed, self.focus)
    }

    /// What is under a point of the content, and where it is there.
    pub fn hit(&self, x: f32, y: f32) -> Option<(Id, [f32; 4])> {
        if let Some(found) = ui::hit(&self.menu, x, y) {
            return Some(found);
        }
        // The small menu covers what is under it.
        if self.menu.first().is_some_and(|p| (p.rect[0]..p.rect[0] + p.rect[2]).contains(&x) && (p.rect[1]..p.rect[1] + p.rect[3]).contains(&y)) {
            return None;
        }
        let z = self.zoom;
        let [ax, ay, w, h] = self.area.map(|v| v * z);
        if (ax..ax + w).contains(&x) && (ay..ay + h).contains(&y) {
            let top = self.scroll * z;
            return ui::hit(&self.body, x - ax, y - ay + top).map(|(id, [rx, ry, rw, rh])| (id, [rx + ax, ry + ay - top, rw, rh]));
        }
        ui::hit(&self.fixed, x, y)
    }

    /// Wheel travel: whether anything moved.
    pub fn wheel(&mut self, travel: f32) -> bool {
        if self.searching() {
            return false;
        }
        let scroll = (self.scroll + travel * 2.0 / self.zoom).clamp(0.0, (self.content - self.area[3]).max(0.0));
        let moved = scroll != self.scroll;
        if moved {
            if travel.abs() < NOTCH {
                self.stage.follow();
            }
            self.scroll = scroll;
            self.popup = None;
        }
        moved
    }

    /// Search again for what the field holds.
    fn look(&mut self) {
        let sources = Sources { entries: &self.data.entries, recent: &self.data.recent, files: self.data.index.then_some(&self.files[..]), chosen: &self.data.chosen, engine: self.data.engine };
        self.hits = finder::results(&self.field.text, &sources);
        self.selected = self.selected.min(self.hits.len().saturating_sub(1));
    }

    /// The field's text changed, or may have.
    fn typed(&mut self, before: &str) {
        if self.field.text.trim() == before.trim() {
            return;
        }
        (self.selected, self.focus, self.hover, self.popup, self.scroll) = (0, None, None, None, 0.0);
        self.files.clear();
        self.look();
    }

    /// The file index answered.
    pub fn found(&mut self, files: Vec<PathBuf>) {
        self.files = files;
        self.look();
    }

    fn launch(&mut self, act: Act, id: Option<&str>) -> Effect {
        if let Some(id) = id {
            self.data.chosen.add(&self.field.text, id);
            if let Some(path) = &self.data.chosen_file
                && let Err(e) = self.data.chosen.save(path)
            {
                eprintln!("smooth-linux: cannot save {}: {e}", path.display());
            }
        }
        Effect::Run(act)
    }

    fn open_entry(&mut self, entry: usize) -> Effect {
        let app = &self.data.entries[entry];
        let (act, id) = (finder::launch(&app.path), app.id.clone());
        self.launch(act, Some(&id))
    }

    fn open_result(&mut self, i: usize) -> Option<Effect> {
        let hit = self.hits.get(i)?;
        let (act, id) = (hit.act.clone(), hit.entry.as_ref().map(|e| e.1.clone()));
        Some(self.launch(act, id.as_deref()))
    }

    /// The app something stands for.
    fn entry_at(&self, id: Id) -> Option<usize> {
        match id {
            Id::Pin(i) => self.pins.get(i).copied(),
            Id::App(i) => self.apps.get(i).copied(),
            Id::Result(i) => {
                let path = &self.hits.get(i)?.entry.as_ref()?.0;
                self.data.entries.iter().position(|e| e.path == *path)
            }
            _ => None,
        }
    }

    /// A right click on `id` at a point of the content: the app's menu.
    pub fn menu_at(&mut self, id: Option<Id>, (x, y): (f32, f32)) {
        if matches!(id, Some(Id::Choice(_))) {
            return;
        }
        let entry = id.and_then(|id| self.entry_at(id));
        self.popup = entry.map(|entry| Popup::App { entry, at: (x / self.zoom, y / self.zoom) });
        if self.popup.is_some() && self.lines().is_empty() {
            self.popup = None;
        }
        self.focus = None;
    }

    /// A press outside the small menu puts it away, and does nothing else: whether it did.
    pub fn dismiss(&mut self, on: Option<Id>) -> bool {
        let away = self.popup.is_some() && !matches!(on, Some(Id::Choice(_)));
        if away {
            (self.popup, self.focus) = (None, None);
        }
        away
    }

    /// Put the caret where the field was clicked.
    pub fn place_caret(&mut self, x: f32, rect: [f32; 4], font: &Font) {
        let shown = TextBox { value: self.field.clone(), placeholder: "".into(), icon: Some(Icon::Search), size: TEXT * self.zoom, mask: false };
        self.field.place(shown.caret_at(x, rect, font));
    }

    fn choose(&mut self, i: usize) -> Option<Effect> {
        let choice = self.choices.get(i)?.clone();
        (self.popup, self.focus) = (None, None);
        match choice {
            Choice::Session(session) => Some(Effect::Session(session)),
            Choice::Letter(y) => {
                self.scroll = y.min(self.content - self.area[3]).max(0.0);
                None
            }
            Choice::Pin { path, start, pin } => Some(Effect::Pin { path, start, pin }),
            Choice::Run(act) => Some(Effect::Run(act)),
        }
    }

    pub fn click(&mut self, id: Id) -> Option<Effect> {
        let settings = |args: &[&str]| Effect::Run(Act::Run { args: args.iter().map(|a| a.to_string()).collect(), dir: None });
        match id {
            Id::Field => None,
            Id::Pin(_) | Id::App(_) => self.entry_at(id).map(|e| self.open_entry(e)),
            Id::Recent(i) => {
                let path = self.data.recent.get(i)?.path.to_string_lossy().into_owned();
                Some(Effect::Run(Act::Run { args: vec!["xdg-open".to_string(), path], dir: None }))
            }
            Id::Letters => {
                (self.popup, self.focus) = (Some(Popup::Letters), None);
                None
            }
            Id::Me => Some(settings(&["systemsettings", "kcm_users"])),
            Id::Settings => Some(settings(&["systemsettings"])),
            Id::Lock => Some(Effect::Session(Session::Lock)),
            Id::Power => {
                (self.popup, self.focus) = (Some(Popup::Power), None);
                None
            }
            Id::Result(i) => self.open_result(i),
            Id::Open => self.open_result(self.selected),
            Id::More(i) => {
                let act = self.hits.get(self.selected)?.more.get(i)?.1.clone();
                Some(Effect::Run(act))
            }
            Id::Choice(i) => self.choose(i),
        }
    }

    /// What the keyboard can go to among the tiles, with the middle of each.
    fn places(&self) -> Vec<(Id, f32, f32)> {
        let z = self.zoom;
        self.body
            .iter()
            .filter_map(|e| Some((e.id?, (e.rect[0] + e.rect[2] / 2.0) / z, (e.rect[1] + e.rect[3] / 2.0) / z)))
            .filter(|p| p.0 != Id::Letters)
            .collect()
    }

    /// Scroll so that the focused tile is in view.
    fn reveal(&mut self) {
        let Some(el) = self.body.iter().find(|e| e.id.is_some() && e.id == self.focus) else { return };
        let (y, h) = (el.rect[1] / self.zoom, el.rect[3] / self.zoom);
        self.scroll = self.scroll.min(y - 4.0).max(y + h + 4.0 - self.area[3]).clamp(0.0, (self.content - self.area[3]).max(0.0));
    }

    /// An arrow or Tab among the tiles, and with Tab on to the footer.
    fn walk(&mut self, key: Key, shift: bool) {
        let mut places = self.places();
        if key == Key::Tab {
            places.extend([Id::Me, Id::Settings, Id::Lock, Id::Power].map(|id| (id, 0.0, 0.0)));
        }
        if places.is_empty() {
            return;
        }
        let at = self.focus.and_then(|f| places.iter().position(|p| p.0 == f));
        let last = places.len() - 1;
        let next = match (at, key) {
            (None, Key::Tab) if shift => last,
            (None, _) => 0,
            (Some(i), Key::Tab) if shift => (i + last) % places.len(),
            (Some(i), Key::Tab) => (i + 1) % places.len(),
            (Some(i), Key::Left) => i.saturating_sub(1),
            (Some(i), Key::Right) => (i + 1).min(last),
            (Some(i), _) if matches!(places[i].0, Id::Me | Id::Settings | Id::Lock | Id::Power) => i,
            (Some(i), _) => {
                // The row nearest in that direction, and in it the tile nearest across.
                let (_, x, y) = places[i];
                let way = if key == Key::Down { 1.0 } else { -1.0 };
                let ahead = places.iter().enumerate().filter(|(_, p)| (p.2 - y) * way > 1.0);
                let row = ahead.clone().map(|(_, p)| (p.2 - y) * way).fold(f32::MAX, f32::min);
                ahead.filter(|(_, p)| (p.2 - y) * way < row + 1.0).min_by(|a, b| (a.1.1 - x).abs().total_cmp(&(b.1.1 - x).abs())).map_or(i, |p| p.0)
            }
        };
        self.focus = Some(places[next].0);
        self.reveal();
    }

    /// Up, Down or Tab among the lines of the small menu.
    fn step(&mut self, back: bool) {
        let count = self.choices.len();
        if count == 0 {
            return;
        }
        let next = match self.focus {
            Some(Id::Choice(i)) => (i + if back { count - 1 } else { 1 }) % count,
            _ if back => count - 1,
            _ => 0,
        };
        self.focus = Some(Id::Choice(next));
    }

    pub fn key(&mut self, key: Key, shift: bool) -> Option<Effect> {
        if self.popup.is_some() {
            match key {
                Key::Escape => (self.popup, self.focus) = (None, None),
                Key::Up | Key::Left => self.step(true),
                Key::Down | Key::Right => self.step(false),
                Key::Tab => self.step(shift),
                Key::Enter => {
                    if let Some(Id::Choice(i)) = self.focus {
                        return self.choose(i);
                    }
                }
                // Typing goes on to the field.
                Key::Text(_) | Key::Backspace | Key::Paste => {
                    (self.popup, self.focus) = (None, None);
                    return self.key(key, shift);
                }
                _ => {}
            }
            return None;
        }
        let before = self.field.text.clone();
        let searching = self.searching();
        match key {
            Key::Escape if !before.is_empty() => self.field.clear(),
            Key::Escape => return Some(Effect::Close),
            Key::Tab | Key::Down | Key::Up if searching => {
                let count = self.hits.len().max(1);
                let back = key == Key::Up || key == Key::Tab && shift;
                self.selected = (self.selected + if back { count - 1 } else { 1 }) % count;
                self.hover = None;
            }
            Key::Tab | Key::Up | Key::Down | Key::Left | Key::Right if !searching => self.walk(key, shift),
            Key::Enter if searching => return self.open_result(self.selected),
            Key::Enter => return self.focus.and_then(|f| self.click(f)),
            Key::Backspace => self.field.backspace(),
            Key::Delete => self.field.delete(),
            Key::Left => self.field.left(shift),
            Key::Right => self.field.right(shift),
            Key::Home => self.field.home(shift),
            Key::End => self.field.end(shift),
            Key::SelectAll => self.field.select_all(),
            Key::Copy => return self.field.selected().map(|s| Effect::Copy(s.to_string())),
            Key::Cut => {
                let cut = self.field.selected().map(str::to_string);
                self.field.remove_selection();
                self.typed(&before);
                return cut.map(Effect::Copy);
            }
            Key::Paste => return Some(Effect::Paste),
            Key::Text(s) => self.field.insert(s),
            _ => {}
        }
        self.typed(&before);
        None
    }

    pub fn paste(&mut self, text: &str) {
        let before = self.field.text.clone();
        self.field.insert(text.trim_end_matches('\n'));
        self.typed(&before);
    }
}

/// The open menu: the model, the icons on their way and the file search.
pub struct StartPanel {
    pub start: Start,
    loader: Option<Loader>,
    search: Option<Search>,
    asked: String,
    /// What is under the pointer may just have moved by itself.
    pub arrived: bool,
}

impl StartPanel {
    /// Lay it out, and tell the file index when the query changed.
    pub fn build(&mut self) {
        self.start.build();
        if let Some(search) = &mut self.search
            && self.asked != self.start.query()
        {
            self.asked = self.start.query().to_string();
            search.ask(&self.asked);
        }
    }

    pub fn fds(&self) -> [Option<BorrowedFd<'_>>; 2] {
        [self.loader.as_ref().map(|l| l.wake.as_fd()), self.search.as_ref().map(Search::fd)]
    }

    /// Read what arrived; whether what is on screen changed.
    pub fn dispatch(&mut self) -> bool {
        let mut changed = false;
        if let Some(loader) = &self.loader {
            let (came, other, more) = loader.take(&mut self.start.icons.borrow_mut());
            let seen = self.start.in_view();
            changed = came.iter().any(|k| seen.contains(k));
            for arrived in other {
                if self.apply(arrived) {
                    (changed, self.arrived) = (true, true);
                }
            }
            if !more {
                self.loader = None;
            }
        }
        if let Some(files) = self.search.as_mut().and_then(Search::answer) {
            self.start.found(files);
            changed = true;
        }
        changed
    }

    /// Show what a thread read, and keep it for the next opening: whether it is news.
    fn apply(&mut self, arrived: Arrived) -> bool {
        match arrived {
            Arrived::Icon(made) => {
                self.start.icons.borrow_mut().add(made);
                false
            }
            Arrived::Recent(recent) => {
                self.start.icons.borrow_mut().recent = copy(&recent);
                self.start.set_files(Some(recent), None)
            }
            Arrived::Face(face) => {
                let face = face.map(Arc::new);
                self.start.icons.borrow_mut().face = face.clone();
                self.start.set_files(None, Some(face))
            }
        }
    }

    /// Start the threads, and wait a moment for what is in view so the menu opens with it. A
    /// mount that hangs is not waited for.
    fn load(&mut self, catalog: &Catalog, size: u32, face: u32) {
        let wanted = self.start.icons.borrow_mut().keep(size, self.start.wanted());
        let mut waited: HashSet<String> = self.start.in_view().into_iter().collect();
        waited.retain(|k| wanted.iter().any(|w| w.0 == *k));
        let loader = match Loader::new(catalog.clone(), wanted, size, face) {
            Ok(loader) => loader,
            Err(e) => return eprintln!("smooth-linux: no icons: {e}"),
        };
        let until = Instant::now() + Duration::from_millis(25);
        let mut files = false;
        while (!files || !waited.is_empty())
            && let Ok(arrived) = loader.answers.recv_timeout(until.saturating_duration_since(Instant::now()))
        {
            match &arrived {
                Arrived::Icon(made) => {
                    waited.remove(&made.0);
                }
                Arrived::Recent(_) => files = true,
                Arrived::Face(_) => {}
            }
            self.apply(arrived);
        }
        self.start.build();
        self.loader = Some(loader);
    }
}

fn copy(recent: &[Recent]) -> Vec<Recent> {
    recent.iter().map(|r| Recent { name: r.name.clone(), path: r.path.clone(), icon: r.icon.clone() }).collect()
}

impl Pill {
    /// Open the Start menu out of `button`, beyond `beside`, or send it back. Both are
    /// `[x, y, w, h]` on the screen.
    pub(crate) fn start_toggle(&mut self, button: [i32; 4], beside: [i32; 4], place: Place) {
        if !self.panel_flip(panel::Kind::Start)
            && let Err(e) = self.start_open(button, beside, place)
        {
            eprintln!("smooth-linux: cannot open Start: {e}");
        }
    }

    /// The .desktop files pinned to Start and to the taskbar.
    fn start_pinned(&self) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let plasma = self.catalog.plasma().unwrap_or_default();
        let taskbar = pinfile::shown(&self.stored, &plasma);
        let start = finder::start_pins(&finder::start_pin_file(&self.pin_file), &taskbar);
        let resolve = |list: &[String]| list.iter().filter_map(|e| self.catalog.resolve(e)).collect();
        (resolve(&start), resolve(&taskbar))
    }

    fn start_open(&mut self, button: [i32; 4], beside: [i32; 4], place: Place) -> Result<(), Box<dyn std::error::Error>> {
        let geo = self.shown();
        let screen = self.screen().and_then(|i| i.logical_size).unwrap_or((1920, 1080));
        let room = panel::max_height(screen.1, true, beside[3], geo.gap);
        // The menus' zoom, unless the search would not fit on the screen.
        let zoom = (geo.zoom * panel::MENU_ZOOM).min((screen.0 - geo.gap * 2) as f32 / SEARCH).min(room as f32 / TALL);
        let scale = self.scale;
        let chosen_file = finder::chosen_file();
        let (pinned, taskbar) = self.start_pinned();
        let name = panel::user_name();
        let (recent, face) = {
            let icons = self.panel.icons.borrow();
            (copy(&icons.recent), icons.face.clone())
        };
        let search = Search::new();
        let data = Data {
            entries: finder::installed(&self.catalog),
            recent,
            pinned,
            taskbar,
            chosen: chosen_file.as_deref().map(Chosen::load).unwrap_or_default(),
            chosen_file,
            engine: self.config.get(crate::config::Key::SearchEngine).round() as usize,
            index: search.is_some(),
            name,
            face,
        };
        let mut start = Start::new(data, self.panel.icons.clone(), zoom, scale, room as f32);
        // At rest it takes less of the screen, but shows where all apps begin on a small one.
        let least = BODY + HEADER + TILE + HEADING + 2.0 * FILE + HEADING + TILE + 10.0 + FOOT + PAD;
        start.rest = (screen.1 as f32 * MOST / zoom).max(least).min(room as f32 / zoom);
        start.build();
        let mut content = StartPanel { start, loader: None, search, asked: String::new(), arrived: false };
        let px = |size: f32| (size * zoom * scale as f32).round() as u32;
        content.load(&self.catalog, px(ICON), px(30.0));
        self.panel_show(panel::Kind::Start, panel::Content::Start(content), panel::From::Rise { button, beside }, place, false)
    }

    /// Pin the app of the .desktop file `path` to Start or to the taskbar, or take it off.
    pub(crate) fn start_pin(&mut self, path: &Path, start: bool, pin: bool) {
        if start {
            let plasma = self.catalog.plasma().unwrap_or_default();
            let bar = pinfile::shown(&self.stored, &plasma);
            let file = finder::start_pin_file(&self.pin_file);
            if let Err(e) = finder::pin_to_start(&self.catalog, &file, &bar, pin, path) {
                eprintln!("smooth-linux: cannot save {}: {e}", file.display());
            }
        } else {
            self.change_pins(|catalog, stored, plasma| pinfile::change(stored, plasma, pin, &catalog.entry_for(path), path, |e| catalog.resolve(e)));
        }
        let (start, taskbar) = self.start_pinned();
        self.panel_start(|menu| menu.set_pins(start, taskbar));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, settings_page: bool, actions: bool) -> Entry {
        let actions = actions.then(|| finder::Action { name: "New window".into(), run: Act::Run { args: vec!["new".into()], dir: None } });
        Entry {
            id: format!("{name}.desktop"),
            path: format!("/apps/{name}.desktop").into(),
            name: name.into(),
            generic: String::new(),
            keywords: Vec::new(),
            icon: Some(name.to_lowercase()),
            settings_page,
            actions: actions.into_iter().collect(),
        }
    }

    /// Apps `A00`..`A39`, three of them pinned, a settings page and three recent files.
    fn start(room: f32) -> Start {
        let mut entries: Vec<Entry> = (0..40).map(|i| entry(&format!("A{i:02}"), false, i == 0)).collect();
        entries.push(entry("Mouse", true, false));
        let recent = (0..3).map(|i| Recent { name: format!("f{i}"), path: format!("/f{i}").into(), icon: vec!["text-x-generic".into()] });
        let path = |i: usize| PathBuf::from(format!("/apps/A{i:02}.desktop"));
        let data = Data {
            entries,
            recent: recent.collect(),
            pinned: vec![path(0), path(1), path(2), "/apps/gone.desktop".into()],
            taskbar: vec![path(1)],
            chosen: Chosen::default(),
            chosen_file: None,
            engine: 0,
            index: false,
            name: "Ada".into(),
            face: None,
        };
        let mut start = Start::new(data, Default::default(), 1.0, 1, room);
        start.build();
        start
    }

    fn press(start: &mut Start, key: Key) -> Option<Effect> {
        let effect = start.key(key, false);
        start.build();
        effect
    }

    fn launched(effect: Option<Effect>) -> String {
        match effect {
            Some(Effect::Run(Act::Run { args, .. })) => args.join(" "),
            other => format!("{other:?}"),
        }
    }

    /// The middle of what has `id`, on the content.
    fn middle(start: &Start, id: Id) -> (f32, f32) {
        for x in 0..800 {
            for y in (0..900).step_by(4) {
                if let Some((found, [rx, ry, w, h])) = start.hit(x as f32, y as f32)
                    && found == id
                {
                    return (rx + w / 2.0, ry + h / 2.0);
                }
            }
        }
        panic!("{id:?} is not on screen");
    }

    #[test]
    fn typing_turns_it_into_search_and_escape_back_and_out() {
        let mut start = start(2000.0);
        assert_eq!((start.width(), start.searching()), (640.0, false));
        // Pins 30 + 92, files 34 + 2 rows, apps 34 + 2.4 rows, between field and footer.
        assert_eq!(start.height(), BODY + 122.0 + 34.0 + 96.0 + 34.0 + 2.4 * 92.0 + 10.0 + 40.0 + 18.0);
        press(&mut start, Key::Text("a1"));
        assert_eq!((start.width(), start.height()), (800.0, BODY + 7.0 * ROW + HINTS));
        assert_eq!(start.hits.len(), 7, "six apps and the web");
        assert_eq!(launched(press(&mut start, Key::Enter)), "kioclient exec /apps/A10.desktop");
        press(&mut start, Key::Up);
        assert_eq!(start.selected, 6);
        assert!(launched(press(&mut start, Key::Enter)).starts_with("xdg-open https://duckduckgo.com/?q=a1"));
        assert_eq!(press(&mut start, Key::Escape), None);
        assert_eq!((start.width(), start.query()), (640.0, ""));
        assert_eq!(press(&mut start, Key::Escape), Some(Effect::Close));
    }

    #[test]
    fn a_small_screen_scrolls_and_stops_at_both_ends() {
        let mut start = start(560.0);
        assert_eq!(start.height(), 560.0);
        assert!(!start.wheel(-10.0), "at the top");
        assert!(start.wheel(10_000.0));
        assert_eq!(start.scroll, start.content - start.area[3]);
        assert!(!start.wheel(10.0));
        // Scrolled, the top rows are not under the pointer any more.
        assert!((0..560).all(|y| start.hit(60.0, y as f32).is_none_or(|h| h.0 != Id::Pin(0))));
        press(&mut start, Key::Text("z"));
        assert!(start.height() <= 560.0 && !start.wheel(10.0));
    }

    #[test]
    fn arrows_walk_the_tiles_and_enter_opens() {
        let mut start = start(600.0);
        press(&mut start, Key::Down);
        assert_eq!(start.focus, Some(Id::Pin(0)));
        press(&mut start, Key::Right);
        press(&mut start, Key::Down);
        assert_eq!(start.focus, Some(Id::Recent(0)), "the files are next below");
        press(&mut start, Key::Right);
        press(&mut start, Key::Down);
        press(&mut start, Key::Down);
        assert_eq!(start.focus, Some(Id::App(1)), "across from the file above it");
        for _ in 0..3 {
            press(&mut start, Key::Down);
        }
        assert_eq!(start.focus, Some(Id::App(19)));
        assert!(start.scroll > 0.0, "the focus is kept in view");
        assert_eq!(launched(press(&mut start, Key::Enter)), "kioclient exec /apps/A19.desktop");
        // Tab goes on past the last tile to the footer.
        start.focus = Some(Id::App(39));
        press(&mut start, Key::Tab);
        assert_eq!(start.focus, Some(Id::Me));
    }

    #[test]
    fn power_needs_a_second_click_and_goes_away_by_escape_or_a_click_elsewhere() {
        let mut start = start(2000.0);
        assert_eq!(start.click(Id::Power), None);
        start.build();
        let (x, y) = middle(&start, Id::Choice(2));
        assert_eq!(start.hit(x, y).map(|h| h.0), Some(Id::Choice(2)));
        press(&mut start, Key::Escape);
        assert!(start.menu.is_empty());
        start.click(Id::Power);
        start.build();
        assert!(!start.dismiss(Some(Id::Choice(0))));
        assert!(start.dismiss(Some(Id::Pin(0))));
        start.click(Id::Power);
        start.build();
        press(&mut start, Key::Down);
        press(&mut start, Key::Down);
        assert_eq!(press(&mut start, Key::Enter), Some(Effect::Session(Session::Restart)));
    }

    #[test]
    fn a_letter_scrolls_to_its_apps() {
        let mut start = start(600.0);
        start.data.entries[39].name = "Zed".into();
        start.build();
        start.click(Id::Letters);
        start.build();
        assert_eq!(start.choices.len(), 2, "A and Z");
        assert_eq!(start.click(Id::Choice(1)), None);
        start.build();
        assert!(start.scroll > 0.0);
        middle(&start, Id::App(39));
    }

    #[test]
    fn the_menu_of_an_app_pins_what_is_not_pinned() {
        let mut start = start(2000.0);
        let names = |start: &Start| start.lines().into_iter().map(|l| l.0).collect::<Vec<_>>();
        start.menu_at(Some(Id::Pin(0)), (100.0, 150.0));
        assert_eq!(names(&start), ["Unpin from Start", "Pin to taskbar", "New window"]);
        start.build();
        let path = PathBuf::from("/apps/A00.desktop");
        assert_eq!(start.click(Id::Choice(1)), Some(Effect::Pin { path, start: false, pin: true }));
        start.menu_at(Some(Id::App(1)), (100.0, 150.0));
        assert_eq!(names(&start), ["Unpin from Start", "Unpin from taskbar"]);
        start.menu_at(Some(Id::Recent(0)), (100.0, 150.0));
        assert_eq!(start.popup, None);
        // A result that is an app has the same menu; the web has none.
        press(&mut start, Key::Text("a05"));
        start.menu_at(Some(Id::Result(0)), (100.0, 100.0));
        assert_eq!(names(&start)[0], "Pin to Start");
        start.menu_at(Some(Id::Result(start.hits.len() - 1)), (100.0, 100.0));
        assert_eq!(start.popup, None);
    }

    #[test]
    fn files_that_arrive_late_come_in() {
        let mut start = start(2000.0);
        let file = |n: &str| Recent { name: n.into(), path: n.into(), icon: vec!["text-x-generic".into()] };
        let height = start.height();
        assert!(start.set_files(Some(vec![file("a")]), None));
        start.build();
        assert!(start.height() < height, "one row of files where there were two");
        assert!(!start.set_files(Some(vec![file("a")]), Some(None)), "the same is no news");
    }

    #[test]
    fn icons_are_kept_by_size_and_only_for_what_there_is() {
        let mut icons = Icons::default();
        let want = |names: &[&str]| names.iter().map(|n| (n.to_string(), vec![n.to_string()])).collect::<Vec<_>>();
        let left = |icons: &mut Icons, size, names: &[&str]| icons.keep(size, want(names)).into_iter().map(|w| w.0).collect::<Vec<_>>();
        assert_eq!(left(&mut icons, 40, &["a", "b", "a"]), ["a", "b"]);
        icons.add(("a".into(), None, Pixmap::new(40, 40)));
        icons.add(("b".into(), None, None));
        assert_eq!(left(&mut icons, 40, &["b", "c"]), ["c"]);
        assert!(icons.get("a").is_none() && icons.made.len() == 1);
        assert_eq!(left(&mut icons, 60, &["b"]), ["b"]);
    }
}

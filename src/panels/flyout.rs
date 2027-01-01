//! The tray flyout: the icons of the programs in the background in a grid, as Windows and Smooth
//! have them, and in its place the menu of one of them. Grid shape after Smooth (quick.rs, by
//! fursonek, GPL-3.0). No Wayland here.
use crate::paint::ease::{NOTCH, Stage};
use crate::panels::home::{Effect, Key};
use crate::panels::panel::{Env, MENU_ZOOM, Pointer, Reply};
use crate::panels::quick::{Action, INK, Layout, Pictures, glyph, hash, plate, round, text};
use crate::services::tray::{Command, Entry, Item, Menu, Status, Toggle};
use crate::paint::ui::{self, Align, Brush, Icon, white};
use resvg::tiny_skia::Pixmap;
use smithay_client_toolkit::seat::pointer::{BTN_MIDDLE, BTN_RIGHT, CursorIcon};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A cell of the grid and the icon in it, at zoom 1.
const CELL: f32 = 42.0;
const ICON: f32 = 22.0;
const PAD: f32 = 7.0;
/// The grid is at least this wide, for the line under it.
const NARROWEST: f32 = 168.0;
const MENU: f32 = 264.0;
const TEXT: f32 = ui::TEXT / MENU_ZOOM;
const SMALL: f32 = ui::SMALL / MENU_ZOOM;
const MENU_TEXT: f32 = ui::MENU_TEXT / MENU_ZOOM;
const ROW: f32 = ui::MENU_ROW / MENU_ZOOM;
const INSET: f32 = ui::MENU_PAD / MENU_ZOOM;
const LINE: f32 = ui::MENU_SEPARATOR / MENU_ZOOM;
/// The corners while a menu is up.
pub const CORNER: f32 = ui::MENU_RADIUS / MENU_ZOOM;
/// The widest the flyout gets, wider than a grid of six.
pub const WIDEST: f32 = MENU;
/// How long an item has to send its menu.
const ASKED: Duration = Duration::from_secs(2);
/// How long a click waits for a menu, which an item with nothing else sends, before the flyout goes.
const LEAVE: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Id {
    Item(u64),
    Back,
    Entry(i32),
}

/// How many of `n` stand next to each other: one row, or a block that is wider than high with as
/// few gaps as can be. Smooth's.
fn across(n: usize) -> usize {
    if n <= 5 {
        return n.max(1);
    }
    (3..=6usize).filter(|c| (2..*c).contains(&n.div_ceil(*c))).min_by_key(|c| (n.next_multiple_of(*c) - n, n.div_ceil(*c))).unwrap_or(6)
}

fn name(item: &Item) -> String {
    let name = if item.tip.is_empty() { &item.title } else { &item.tip };
    if name.is_empty() { "App in the background".into() } else { name.replace(['\r', '\n'], " ") }
}

type Art = HashMap<(String, u32), (crate::services::tray::Icon, Option<Arc<Pixmap>>)>;

fn draw(art: &mut Art, key: String, icon: &crate::services::tray::Icon, px: u32, pictures: &mut Pictures) -> Option<Arc<Pixmap>> {
    let kept = art.get(&(key.clone(), px)).filter(|kept| kept.0 == *icon);
    if let Some(kept) = kept {
        return kept.1.clone();
    }
    let picture = pictures(icon, px);
    art.insert((key, px), (icon.clone(), picture.clone()));
    picture
}

/// The entries behind the submenus `path`, if they are all still there.
fn level<'a>(mut entries: &'a [Entry], path: &[i32]) -> Option<&'a [Entry]> {
    for id in path {
        entries = &entries.iter().find(|e| e.id == *id && e.submenu)?.children;
    }
    Some(entries)
}

pub struct Flyout {
    items: Vec<(Item, Option<Arc<Pixmap>>)>,
    /// The menu in view, the submenus gone into, and the pictures of its entries.
    menu: Option<Menu>,
    path: Vec<i32>,
    pictures: HashMap<i32, Arc<Pixmap>>,
    /// A menu asked for, and until when it may come.
    asked: Option<(String, Instant)>,
    /// A click was passed on: go at this time, unless its menu comes.
    leaving: Option<(String, Instant)>,
    art: Art,
    hover: Option<Id>,
    focus: Option<Id>,
    pressed: Option<Id>,
    scroll: f32,
    zoom: f32,
    room: f32,
    accent: [f32; 3],
    pub layout: Layout<Id>,
    pub stage: Stage<Id>,
    pub actions: Vec<Action>,
}

impl Flyout {
    pub fn new(zoom: f32, room: f32) -> Flyout {
        Flyout {
            items: Vec::new(),
            menu: None,
            path: Vec::new(),
            pictures: HashMap::new(),
            asked: None,
            leaving: None,
            art: HashMap::new(),
            hover: None,
            focus: None,
            pressed: None,
            scroll: 0.0,
            zoom,
            room,
            accent: [0.6, 0.55, 1.0],
            layout: Layout::default(),
            stage: Stage::new(),
            actions: Vec::new(),
        }
    }

    /// The items, and the menu the tray holds, changed.
    pub fn update(&mut self, items: &[Item], menu: Option<&Menu>, pictures: &mut Pictures, scale: u32) {
        let zoom = self.zoom;
        let px = |size: f32| (size * zoom).round() as u32 * scale;
        let art = &mut self.art;
        self.items = items.iter().map(|item| (item.clone(), draw(art, item.key.clone(), &item.icon, px(ICON), pictures))).collect();
        let wanted = |key: &str| {
            let asked = [&self.asked, &self.leaving].into_iter().any(|a| a.as_ref().is_some_and(|a| a.0 == key));
            asked || self.menu.as_ref().is_some_and(|m| m.key == key)
        };
        match menu {
            Some(menu) if wanted(&menu.key) => {
                if self.menu.as_ref().is_none_or(|m| m.key != menu.key) {
                    self.turn(Vec::new());
                }
                self.pictures.clear();
                let mut all: Vec<&Entry> = menu.entries.iter().collect();
                while let Some(entry) = all.pop() {
                    all.extend(&entry.children);
                    if let Some(picture) = draw(&mut self.art, format!("{}/{}", menu.key, entry.id), &entry.icon, px(16.0), pictures) {
                        self.pictures.insert(entry.id, picture);
                    }
                }
                self.menu = Some(menu.clone());
                (self.asked, self.leaving) = (None, None);
            }
            // The one in view is gone.
            _ if self.menu.as_ref().is_some_and(|m| !items.iter().any(|i| i.key == m.key) || menu.is_none()) => self.grid(),
            _ => {}
        }
        // A submenu that is no longer there is left for the one that held it.
        if let Some(menu) = &self.menu {
            while level(&menu.entries, &self.path).is_none() {
                self.path.pop();
            }
        }
    }

    /// Another page: nothing under the pointer or in focus carries over.
    fn turn(&mut self, path: Vec<i32>) {
        self.path = path;
        self.scroll = 0.0;
        (self.hover, self.focus, self.pressed) = (None, None, None);
    }

    fn grid(&mut self) {
        self.menu = None;
        self.turn(Vec::new());
    }

    /// Out of a submenu, or of the menu.
    fn back(&mut self) {
        let mut path = std::mem::take(&mut self.path);
        if path.pop().is_some() {
            self.turn(path);
        } else {
            self.actions.push(Action::Tray(Command::CloseMenu));
            self.grid();
        }
    }

    pub fn turned(&mut self, open: bool) {
        self.pressed = None;
        if !open {
            (self.asked, self.leaving) = (None, None);
            self.actions.push(Action::Tray(Command::CloseMenu));
        }
    }

    fn item(&self, id: u64) -> Option<&Item> {
        self.items.iter().map(|i| &i.0).find(|i| hash(&i.key) == id)
    }

    fn middle(&self, id: Id) -> (f32, f32) {
        self.layout.rect(id).map_or((0.0, 0.0), |[x, y, w, h]| (x + w / 2.0, y + h / 2.0))
    }

    fn ask_menu(&mut self, item: &Item, at: (f32, f32)) {
        self.actions.push(Action::Menu { key: item.key.clone(), at });
        // Without a menu of its own it shows one itself, and there is nothing to wait for.
        self.asked = item.has_menu.then(|| (item.key.clone(), Instant::now() + ASKED));
        self.leaving = None;
    }

    fn activate(&mut self, id: u64) -> Option<Effect> {
        let item = self.item(id)?.clone();
        let at = self.middle(Id::Item(id));
        if item.item_is_menu {
            self.ask_menu(&item, at);
            return None;
        }
        self.actions.push(Action::Activate { key: item.key.clone(), at });
        if !item.has_menu {
            return Some(Effect::Close);
        }
        self.leaving = Some((item.key, Instant::now() + LEAVE));
        None
    }

    fn act(&mut self, id: Id) -> Option<Effect> {
        match id {
            Id::Item(id) => return self.activate(id),
            Id::Back => self.back(),
            Id::Entry(id) => {
                let menu = self.menu.as_ref()?;
                let entry = level(&menu.entries, &self.path)?.iter().find(|e| e.id == id && e.enabled && !e.separator)?;
                let key = menu.key.clone();
                if entry.submenu {
                    self.actions.push(Action::Tray(Command::AboutToShow { key, id }));
                    let mut path = std::mem::take(&mut self.path);
                    path.push(id);
                    self.turn(path);
                } else {
                    self.actions.push(Action::Tray(Command::Choose { key, id }));
                    self.actions.push(Action::Tray(Command::CloseMenu));
                    return Some(Effect::Close);
                }
            }
        }
        None
    }

    pub fn key(&mut self, key: Key, shift: bool) -> Option<Effect> {
        let across = across(self.items.len()) as isize;
        let grid = self.menu.is_none();
        let step = match key {
            Key::Escape if grid => return Some(Effect::Close),
            Key::Escape => {
                self.back();
                return None;
            }
            Key::Tab => if shift { -1 } else { 1 },
            Key::Left if grid => -1,
            Key::Right if grid => 1,
            Key::Up => if grid { -across } else { -1 },
            Key::Down => if grid { across } else { 1 },
            Key::Left => {
                self.back();
                return None;
            }
            // Shift and Enter is the right click.
            Key::Enter if shift && grid => {
                let Some(Id::Item(id)) = self.focus else { return None };
                let item = self.item(id)?.clone();
                self.ask_menu(&item, self.middle(Id::Item(id)));
                return None;
            }
            Key::Enter | Key::Text(" ") => return self.act(self.focus?),
            Key::Right => {
                let Some(Id::Entry(id)) = self.focus else { return None };
                let sub = self.menu.as_ref().and_then(|m| level(&m.entries, &self.path)).is_some_and(|l| l.iter().any(|e| e.id == id && e.submenu));
                return sub.then(|| self.act(Id::Entry(id))).flatten();
            }
            _ => return None,
        };
        self.focus = self.layout.next(self.focus, step);
        if let Some(focus) = self.focus {
            self.scroll += self.layout.reveal(focus) / self.zoom;
        }
        None
    }

    pub fn pointer(&mut self, event: Pointer, (x, y): (f32, f32), inside: bool) -> Reply {
        let hit = self.layout.hit(x, y).filter(|_| inside && event != Pointer::Leave).map(|h| h.0);
        let mut click = None;
        match event {
            Pointer::Press { blocked } => self.pressed = hit.filter(|_| !blocked),
            Pointer::Release => {
                if let Some(id) = hit.filter(|&h| self.pressed == Some(h)) {
                    self.focus = None;
                    click = Some(self.act(id));
                }
                self.pressed = None;
            }
            Pointer::Button(button) => {
                if let Some(Id::Item(id)) = hit
                    && let Some(item) = self.item(id).cloned()
                {
                    let at = self.middle(Id::Item(id));
                    if button == BTN_RIGHT {
                        self.ask_menu(&item, at);
                        click = Some(None);
                    } else if button == BTN_MIDDLE {
                        self.actions.push(Action::Secondary { key: item.key, at });
                        click = Some(Some(Effect::Close));
                    }
                }
            }
            Pointer::Move | Pointer::Leave => {}
        }
        // A press shows too.
        let dirty = self.hover != hit || matches!(event, Pointer::Press { .. } | Pointer::Release) && hit.is_some();
        self.hover = hit;
        let cursor = if hit.is_some() { CursorIcon::Pointer } else { CursorIcon::Default };
        Reply { click, dirty, cursor }
    }

    /// Over an icon the wheel is the program's; over a long menu it scrolls.
    pub fn wheel(&mut self, x: f32, y: f32, travel: f32) -> Option<bool> {
        if travel == 0.0 {
            return None;
        }
        if let Some((Id::Item(id), _)) = self.layout.hit(x, y) {
            let key = self.item(id)?.key.clone();
            // A notch is 15 here and 120 to the items, upwards positive.
            self.actions.push(Action::Tray(Command::Scroll { key, delta: (-travel * 8.0).round() as i32, horizontal: false }));
            return Some(true);
        }
        let before = self.scroll;
        self.menu.as_ref()?;
        self.scroll = (self.scroll + travel * 2.0).clamp(0.0, (self.layout.tall - self.layout.view[3]).max(0.0) / self.zoom);
        if travel.abs() < NOTCH {
            self.stage.follow();
        }
        Some(self.scroll != before)
    }

    pub fn deadline(&self) -> Option<Instant> {
        [&self.asked, &self.leaving].into_iter().flatten().map(|a| a.1).min()
    }

    /// Whether something ran out.
    pub fn expire(&mut self, now: Instant) -> bool {
        let mut ran_out = false;
        if self.asked.take_if(|a| a.1 <= now).is_some() {
            self.actions.push(Action::Tray(Command::CloseMenu));
            ran_out = true;
        }
        if self.leaving.take_if(|a| a.1 <= now).is_some() {
            self.actions.push(Action::Close);
            ran_out = true;
        }
        ran_out
    }

    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    pub fn menu_up(&self) -> bool {
        self.menu.is_some()
    }

    pub fn width(&self) -> f32 {
        self.layout.size.0
    }

    pub fn height(&self) -> f32 {
        self.layout.size.1
    }

    pub fn build(&mut self, accent: [f32; 3]) {
        self.accent = accent;
        let mut layout = Layout::default();
        let tall = match &self.menu {
            Some(menu) => self.build_menu(&mut layout, menu),
            None => self.build_grid(&mut layout),
        };
        layout.finish(self.zoom, &mut self.scroll, tall);
        self.layout = layout;
    }

    fn build_grid(&self, layout: &mut Layout<Id>) -> f32 {
        let out = &mut layout.fixed;
        if self.items.is_empty() {
            out.push(text([0.0, 0.0, 232.0, 56.0], "No apps in the background", TEXT, false, Align::Centre, white(0.6)));
            layout.size = (232.0, 56.0);
            return 0.0;
        }
        let cols = across(self.items.len());
        let rows = self.items.len().div_ceil(cols);
        let width = (cols as f32 * CELL).max(NARROWEST) + PAD * 2.0;
        let left = (width - cols as f32 * CELL) / 2.0;
        for (i, (item, picture)) in self.items.iter().enumerate() {
            let (x, y) = (left + (i % cols) as f32 * CELL, PAD + (i / cols) as f32 * CELL);
            out.push(ui::El { rect: [x + 2.0, y + 2.0, 38.0, 38.0], radius: 11.0, id: Some(Id::Item(hash(&item.key))), ..Default::default() });
            let spot = [x + (CELL - ICON) / 2.0, y + (CELL - ICON) / 2.0, ICON, ICON];
            match picture {
                Some(picture) => out.push(ui::El { rect: spot, image: Some(picture.clone()), ..Default::default() }),
                // A letter stands for a picture that is not there.
                None => {
                    out.push(plate(spot, 6.0, white(0.14)));
                    let letter: String = item.title.chars().take(1).flat_map(char::to_uppercase).collect();
                    out.push(text(spot, letter, 12.0, true, Align::Centre, white(0.95)));
                }
            }
            if item.status == Status::NeedsAttention {
                let dot = [spot[0] + ICON - 5.0, spot[1] - 3.0, 8.0, 8.0];
                out.push(plate(dot, 4.0, [self.accent[0], self.accent[1], self.accent[2], 1.0]));
            }
        }
        let below = PAD + rows as f32 * CELL;
        let pointed = self.hover.or(self.focus);
        let pointed = self.items.iter().find(|i| pointed == Some(Id::Item(hash(&i.0.key))));
        let (words, ink) = pointed.map_or(("In the background".to_string(), 0.45), |i| (name(&i.0), 0.9));
        out.push(text([10.0, below, width - 20.0, 22.0], words, SMALL, false, Align::Centre, white(ink)));
        layout.size = (width, below + 22.0 + 4.0);
        0.0
    }

    fn build_menu(&self, layout: &mut Layout<Id>, menu: &Menu) -> f32 {
        let item = self.items.iter().find(|i| i.0.key == menu.key);
        let entries = level(&menu.entries, &self.path).unwrap_or_default();
        let parent = self.path.split_last().and_then(|(last, rest)| level(&menu.entries, rest)?.iter().find(|e| e.id == *last));
        let title = match (parent, item) {
            (Some(parent), _) => parent.label.clone(),
            (None, Some((item, _))) if !item.title.is_empty() => item.title.clone(),
            (None, Some((item, _))) => name(item),
            (None, None) => String::new(),
        };
        layout.fixed.push(round([8.0, 8.0, 30.0, 30.0], Id::Back, Icon::Back, 13.0, white(0.68)));
        layout.fixed.push(text([46.0, 8.0, MENU - 58.0, 30.0], title, MENU_TEXT, true, Align::Left, white(0.96)));
        layout.fixed.push(plate([0.0, 43.0, MENU, 1.0], 0.0, white(0.08)));
        layout.foot = layout.fixed.len();
        let pictured = entries.iter().any(|e| self.pictures.contains_key(&e.id));
        let start = if pictured { 60.0 } else { 36.0 };
        let list = &mut layout.list;
        let mut y = 2.0;
        for entry in entries {
            if entry.separator {
                list.push(plate([0.0, y + (LINE / 2.0).floor(), MENU, 1.0], 0.0, white(0.08)));
                y += LINE;
                continue;
            }
            let ink = white(if entry.enabled { 0.95 } else { 0.35 });
            let middle = y + ROW / 2.0;
            list.push(ui::El { rect: [INSET, y, MENU - INSET * 2.0, ROW], radius: ui::MENU_HOVER_RADIUS / MENU_ZOOM, id: entry.enabled.then_some(Id::Entry(entry.id)), ..Default::default() });
            let mark = [14.0, middle - 7.0, 14.0, 14.0];
            let accent = [self.accent[0], self.accent[1], self.accent[2], if entry.enabled { 1.0 } else { 0.4 }];
            match entry.toggle {
                Some(Toggle::Check(true)) => list.push(glyph(mark, Icon::Check, 10.0, accent)),
                Some(Toggle::Radio(on)) => {
                    let circle = [16.0, middle - 5.0, 10.0, 10.0];
                    if on {
                        list.push(plate(circle, 5.0, accent));
                        list.push(plate([19.0, middle - 2.0, 4.0, 4.0], 2.0, INK));
                    } else {
                        list.push(ui::El { rect: circle, radius: 5.0, ring: Some(white(if entry.enabled { 0.45 } else { 0.2 })), ..Default::default() });
                    }
                }
                _ => {}
            }
            if let Some(picture) = self.pictures.get(&entry.id) {
                list.push(ui::El { rect: [36.0, middle - 8.0, 16.0, 16.0], image: Some(picture.clone()), ..Default::default() });
            }
            list.push(text([start, y, MENU - start - 36.0, ROW], entry.label.clone(), MENU_TEXT, false, Align::Left, ink));
            if entry.submenu {
                list.push(glyph([MENU - 32.0, y, 18.0, ROW], Icon::Right, 7.0, ink));
            }
            y += ROW;
        }
        if entries.is_empty() {
            list.push(text([0.0, y, MENU, ROW], "Nothing here", MENU_TEXT, false, Align::Centre, white(0.4)));
            y += ROW;
        }
        let view = y.min(500.0_f32.min(self.room) - 46.0 - 6.0);
        layout.view = [0.0, 46.0, MENU, view];
        layout.size = (MENU, 46.0 + view + 6.0);
        y
    }

    pub fn paint(&mut self, env: &Env) -> Option<Pixmap> {
        let brush = Brush { regular: &env.fonts.0, bold: &env.fonts.1, accent: self.accent, zoom: self.zoom, scale: env.scale, hover: self.hover, focus: self.focus };
        let menu = self.menu.as_ref().map(|m| (hash((&m.key, &self.path)), self.path.len() + 1));
        let scene = self.layout.scene(menu.unwrap_or_default());
        self.stage.compose(&scene, &brush, self.hover, self.pressed, self.focus)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::tray::Icon as TrayIcon;

    fn item(key: &str, has_menu: bool) -> Item {
        Item { key: key.into(), title: key.into(), tip: String::new(), status: Status::Active, icon: TrayIcon::None, item_is_menu: false, has_menu }
    }

    fn entry(id: i32, submenu: bool, children: Vec<Entry>) -> Entry {
        Entry { id, label: id.to_string(), enabled: true, separator: false, toggle: None, submenu, children, icon: TrayIcon::None }
    }

    fn flyout(items: &[Item]) -> Flyout {
        let mut f = Flyout::new(1.0, 800.0);
        f.update(items, None, &mut |_, _| None, 1);
        f.build([0.5; 3]);
        f
    }

    fn press(f: &mut Flyout, id: Id, button: Option<u32>) -> Option<Effect> {
        f.build(f.accent);
        let at = f.middle(id);
        f.pointer(Pointer::Press { blocked: false }, at, true);
        let event = button.map_or(Pointer::Release, Pointer::Button);
        let reply = f.pointer(event, at, true);
        f.build(f.accent);
        reply.click.flatten()
    }

    fn asked(f: &mut Flyout) -> Vec<String> {
        f.actions.drain(..).map(|a| format!("{a:?}")).collect()
    }

    #[test]
    fn icons_take_no_more_room_than_they_need() {
        let shape = |n: usize| (across(n), n.div_ceil(across(n)));
        assert_eq!([0, 1, 5, 6, 7, 11, 16, 20, 40].map(shape), [(1, 0), (1, 1), (5, 1), (3, 2), (4, 2), (6, 2), (6, 3), (5, 4), (6, 7)]);
        assert!((6..25).all(|n| n % across(n) != 1), "none is alone in the last row");
        assert_eq!(flyout(&[]).layout.size, (232.0, 56.0));
        assert_eq!(flyout(&[item("a", false)]).layout.size, (NARROWEST + 14.0, 75.0));
    }

    #[test]
    fn a_click_leaves_unless_a_menu_comes() {
        let mut f = flyout(&[item("plain", false), item("menu", true)]);
        assert_eq!(press(&mut f, Id::Item(hash("plain")), None), Some(Effect::Close));
        assert!(asked(&mut f)[0].starts_with("Activate"));
        assert_eq!(press(&mut f, Id::Item(hash("menu")), None), None);
        asked(&mut f);
        assert!(f.expire(Instant::now() + LEAVE));
        assert_eq!(asked(&mut f), ["Close"]);
        // The menu comes first: it stays and shows it.
        press(&mut f, Id::Item(hash("menu")), None);
        let menu = Menu { key: "menu".into(), entries: vec![entry(1, false, Vec::new())] };
        f.update(&[item("menu", true)], Some(&menu), &mut |_, _| None, 1);
        assert!(f.menu.is_some() && f.deadline().is_none());
    }

    #[test]
    fn a_menu_is_walked_followed_and_given_up() {
        let items = [item("m", true)];
        let mut f = flyout(&items);
        press(&mut f, Id::Item(hash("m")), Some(BTN_RIGHT));
        assert!(asked(&mut f)[0].starts_with("Menu") && f.menu.is_none());
        assert!(f.expire(Instant::now() + ASKED), "none came");
        assert!(asked(&mut f)[0].contains("CloseMenu"));
        press(&mut f, Id::Item(hash("m")), Some(BTN_RIGHT));
        asked(&mut f);
        let mut menu = Menu { key: "m".into(), entries: vec![entry(1, true, vec![entry(11, false, Vec::new())]), entry(2, false, Vec::new())] };
        f.update(&items, Some(&menu), &mut |_, _| None, 1);
        press(&mut f, Id::Entry(1), None);
        assert!(asked(&mut f)[0].contains("AboutToShow") && f.layout.rect(Id::Entry(11)).is_some());
        assert_eq!(f.key(Key::Escape, false), None, "back to the menu");
        f.build(f.accent);
        assert!(f.layout.rect(Id::Entry(2)).is_some());
        press(&mut f, Id::Entry(1), None);
        // The submenu goes away under us.
        menu.entries.remove(0);
        f.update(&items, Some(&menu), &mut |_, _| None, 1);
        assert!(f.path.is_empty());
        asked(&mut f);
        assert_eq!(press(&mut f, Id::Entry(2), None), Some(Effect::Close));
        let sent = asked(&mut f);
        assert!(sent[0].contains("Choose") && sent[1].contains("CloseMenu"), "{sent:?}");
    }
}

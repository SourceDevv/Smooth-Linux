//! The list of notifications beside the time panel: a head with do not disturb and "Clear all",
//! and the cards under the days they came. No Wayland.
use crate::notify::card::{self, Part, Shown};
use crate::pills::clock;
use crate::date::Date;
use crate::paint::ease::{NOTCH, Stage};
use crate::panels::edit::Field;
use crate::panels::home::{Effect, Key};
use crate::notify::notices::{Command, Notice, State};
use crate::panels::panel::{Env, HOME_ZOOM, MENU_ZOOM, Pointer, Reply};
use crate::panels::quick::{INK, Layout, text};
use crate::paint::text::Font;
use crate::paint::ui::{self, Align, Brush, El, Icon, label, white};
use resvg::tiny_skia::Pixmap;
use smithay_client_toolkit::seat::pointer::CursorIcon;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The design's widths of the list and of the time panel beside it, `TIME` wide: only their
/// proportion counts, as the cards are drawn at the popups' size.
const WIDTH: f32 = 398.0;
const TIME: f32 = 407.0;
/// Narrower than this a card holds too little, and the list is left out.
const LEAST: f32 = 260.0;
const PAD: f32 = 14.0;
/// Where the cards start to scroll, under the head.
const HEAD: f32 = 50.0;
const RADIUS: f32 = 14.0;
const TITLE: f32 = ui::HEAD / MENU_ZOOM;
const TEXT: f32 = ui::TEXT / MENU_ZOOM;
const SMALL: f32 = ui::SMALL / MENU_ZOOM;

/// The width of the list, and the least it may be narrowed to, beside a time panel `time` wide.
pub fn widths(time: f32) -> (f32, f32) {
    (time * WIDTH / TIME, time * LEAST / TIME)
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Id {
    Quiet,
    Clear,
    /// A part of the card of the notice with this id.
    Card(u32, Part),
}

/// What the list asks of the pill.
#[derive(Debug, PartialEq)]
pub enum Ask {
    Send(Command),
    /// Both need a token that lets the app come forward.
    Open(u32),
    Press(u32, String),
}

/// The heading over the notices of `day`; none for today's.
fn heading(day: Date, today: Date) -> Option<String> {
    match today.days() - day.days() {
        ..=0 => None,
        1 => Some("Yesterday".into()),
        _ => Some(format!("{}, {} {}", day.weekday_name(), day.month_name(), day.d)),
    }
}

/// Seconds until the time a card shows for `at` changes by itself.
fn ages(at: i64, now: i64) -> Option<u64> {
    let age = now - at;
    (age < 3600).then(|| (60 - age.rem_euclid(60)) as u64)
}

pub struct List {
    /// Newest first.
    notices: Vec<Arc<Notice>>,
    quiet: bool,
    /// One design unit in logical pixels.
    unit: f32,
    /// The time panel's zoom, which rounds the corners of both.
    zoom: f32,
    width: f32,
    /// The time panel's height.
    pub height: f32,
    reply: Option<(u32, Field)>,
    hover: Option<Id>,
    focus: Option<Id>,
    pressed: Option<Id>,
    /// In design units.
    scroll: f32,
    today: Date,
    /// When a shown age changes.
    pub next: Option<Instant>,
    accent: [f32; 3],
    pub layout: Layout<Id>,
    pub stage: Stage<Id>,
    pub asks: Vec<Ask>,
}

impl List {
    /// `width` logical pixels wide beside a time panel of zoom `zoom`, its cards as big as popups.
    pub fn new(width: f32, zoom: f32) -> List {
        List {
            notices: Vec::new(),
            quiet: false,
            unit: zoom * MENU_ZOOM / HOME_ZOOM,
            zoom,
            width,
            height: 0.0,
            reply: None,
            hover: None,
            focus: None,
            pressed: None,
            scroll: 0.0,
            today: clock::local(clock::unix()).date,
            next: None,
            accent: [0.6, 0.55, 1.0],
            layout: Layout::default(),
            stage: Stage::new(),
            asks: Vec::new(),
        }
    }

    pub fn zoom(&self) -> f32 {
        self.zoom
    }

    pub fn width(&self) -> f32 {
        self.width
    }

    /// Take what the board holds now; whether it shows anything new.
    pub fn update(&mut self, state: &State) -> bool {
        let mut notices = state.list.clone();
        notices.sort_by_key(|n| std::cmp::Reverse(n.at));
        let same = self.quiet == state.quiet && self.notices.len() == notices.len() && self.notices.iter().zip(&notices).all(|(a, b)| Arc::ptr_eq(a, b));
        (self.notices, self.quiet) = (notices, state.quiet);
        let here = |id: u32| self.notices.iter().any(|n| n.id == id);
        if self.reply.as_ref().is_some_and(|r| !here(r.0)) {
            self.reply = None;
        }
        if let Some(Id::Card(id, _)) = self.focus
            && !here(id)
        {
            self.focus = None;
        }
        !same
    }

    /// Whether the day has turned since it was built.
    pub fn tick(&self) -> bool {
        clock::local(clock::unix()).date != self.today
    }

    pub fn turned(&mut self, open: bool) {
        self.pressed = None;
        if !open {
            self.reply = None;
        }
    }

    pub fn build(&mut self, fonts: &(Font, Font), accent: [f32; 3], now: i64) {
        self.accent = accent;
        self.today = clock::local(now).date;
        let (width, height) = (self.width / self.unit, self.height / self.unit);
        let fill = [accent[0], accent[1], accent[2], 1.0];
        let mut layout = Layout::default();
        let out = &mut layout.fixed;
        out.push(text([18.0, 16.0, width - 150.0, 34.0], "Notifications", TITLE, true, Align::Left, white(0.97)));
        // A job that still runs stays.
        let clearable = self.notices.iter().any(|n| n.progress.is_none());
        let clear = width - 16.0 - 84.0;
        let moon = if clearable { clear - 8.0 - 34.0 } else { width - 16.0 - 34.0 };
        let (plate, ink) = if self.quiet { (fill, INK) } else { (white(0.13), white(0.95)) };
        out.push(El { rect: [moon, 16.0, 34.0, 34.0], radius: 10.0, fill: Some(plate), icon: Some((Icon::Moon, 17.0, ink)), id: Some(Id::Quiet), ..Default::default() });
        if clearable {
            out.push(El { rect: [clear, 16.0, 84.0, 34.0], radius: 10.0, fill: Some(white(0.13)), label: label("Clear all", TEXT, true, Align::Centre, white(0.95)), id: Some(Id::Clear), ..Default::default() });
        }
        if self.notices.is_empty() {
            out.push(text([0.0, HEAD, width, (height - HEAD).max(20.0)], "You're all caught up", TEXT, false, Align::Centre, white(0.65)));
        }
        layout.foot = layout.fixed.len();

        // Cards and headings, from the top of the part that scrolls.
        let inner = width - 2.0 * PAD;
        let list = &mut layout.list;
        let pointed = [self.hover, self.focus].map(|id| match id {
            Some(Id::Card(id, _)) => Some(id),
            _ => None,
        });
        let mut y = 12.0;
        let mut under = None;
        for notice in &self.notices {
            let day = heading(clock::local(notice.at).date, self.today);
            if day.is_some() && day != under {
                list.push(text([PAD, y - 2.0, inner, 20.0], day.clone().unwrap_or_default(), SMALL, true, Align::Left, white(0.5)));
                y += 26.0;
                under = day;
            }
            let hovered = pointed.contains(&Some(notice.id));
            let reply = self.reply.as_ref().filter(|r| r.0 == notice.id).map(|r| &r.1);
            let shown = Shown { width: inner, zoom: 1.0, now, more: 0, reply, hovered, fonts, accent };
            let (mut card, tall) = card::lay_out(notice, &shown);
            (card[0].fill, card[0].radius) = (Some(white(0.09)), RADIUS);
            if hovered {
                // Its place outside the corner would be cut off here; inside, it takes the time's.
                if let Some(time) = card.iter_mut().find(|el| el.label.as_ref().is_some_and(|l| l.align == Align::Right)) {
                    time.label = None;
                }
                if let Some(close) = card.iter_mut().find(|el| el.id == Some(Part::Close)) {
                    close.rect = [inner - close.rect[2] - 7.0, 7.0, close.rect[2], close.rect[3]];
                }
            }
            list.extend(card.into_iter().map(|el| el.map(|part| Id::Card(notice.id, part)).moved(PAD, y)));
            y += tall + 10.0;
        }
        let tall = if self.notices.is_empty() { 0.0 } else { y - 10.0 + PAD };
        layout.view = [0.0, HEAD, width, (height - HEAD - 1.0).max(0.0)];
        layout.size = (width, height);
        layout.finish(self.unit, &mut self.scroll, tall);
        self.layout = layout;
        self.next = self.notices.iter().filter_map(|n| ages(n.at, now)).min().map(|s| Instant::now() + Duration::from_secs(s));
    }

    fn act(&mut self, id: Id) -> Option<Effect> {
        match id {
            Id::Quiet => self.asks.push(Ask::Send(Command::Quiet(!self.quiet))),
            Id::Clear => self.asks.push(Ask::Send(Command::Clear)),
            Id::Card(id, part) => {
                let notice = self.notices.iter().find(|n| n.id == id)?;
                match part {
                    Part::Card if notice.opens => {
                        self.asks.push(Ask::Open(id));
                        return Some(Effect::Close);
                    }
                    Part::Card => {}
                    Part::Close => self.asks.push(Ask::Send(Command::Close(id))),
                    Part::Reply => {
                        self.reply = Some((id, Field::default()));
                        self.focus = Some(Id::Card(id, Part::Field));
                    }
                    Part::Button(i) => self.asks.push(Ask::Press(id, notice.buttons.get(i)?.0.clone())),
                    Part::Field => self.focus = Some(Id::Card(id, Part::Field)),
                    Part::Send => self.send_reply(),
                    Part::Pause => self.asks.push(Ask::Send(Command::Pause(id, !notice.progress.as_ref()?.paused))),
                    Part::Cancel => self.asks.push(Ask::Send(Command::Cancel(id))),
                }
            }
        }
        None
    }

    fn send_reply(&mut self) {
        if let Some((id, field)) = self.reply.take_if(|r| !r.1.text.trim().is_empty()) {
            self.asks.push(Ask::Send(Command::Reply(id, field.text)));
            self.focus = None;
        }
    }

    pub fn key(&mut self, key: Key, shift: bool) -> Option<Effect> {
        if let Some((id, field)) = &mut self.reply {
            let id = *id;
            let typing = matches!(self.focus, None | Some(Id::Card(_, Part::Field)));
            match key {
                Key::Escape => {
                    self.reply = None;
                    self.focus = Some(Id::Card(id, Part::Reply));
                    return None;
                }
                Key::Enter if typing => {
                    self.send_reply();
                    return None;
                }
                Key::Backspace => field.backspace(),
                Key::Delete => field.delete(),
                Key::Left => field.left(shift),
                Key::Right => field.right(shift),
                Key::Home => field.home(shift),
                Key::End => field.end(shift),
                Key::SelectAll => field.select_all(),
                Key::Copy => return field.selected().map(|s| Effect::Copy(s.to_string())),
                Key::Cut => {
                    let cut = field.selected().map(str::to_string);
                    field.remove_selection();
                    return cut.map(Effect::Copy);
                }
                Key::Paste => return Some(Effect::Paste),
                Key::Text(s) if typing || s != " " => field.insert(s),
                _ => {}
            }
            if !matches!(key, Key::Tab | Key::Up | Key::Down | Key::Enter | Key::Text(" ")) {
                self.focus = Some(Id::Card(id, Part::Field));
                return None;
            }
        }
        let step = match key {
            Key::Escape => return Some(Effect::Close),
            Key::Tab => if shift { -1 } else { 1 },
            Key::Up | Key::Left => -1,
            Key::Down | Key::Right => 1,
            Key::Enter | Key::Text(" ") => return self.act(self.focus?),
            _ => return None,
        };
        self.focus = self.layout.next(self.focus, step);
        if let Some(focus) = self.focus {
            self.scroll += self.layout.reveal(focus) / self.unit;
        }
        None
    }

    pub fn paste(&mut self, pasted: &str) {
        if let Some((_, field)) = &mut self.reply {
            field.insert(pasted.trim_end_matches('\n'));
        }
    }

    pub fn pointer(&mut self, event: Pointer, (x, y): (f32, f32), inside: bool, font: &Font) -> Reply {
        let hit = self.layout.hit(x, y).filter(|_| inside && event != Pointer::Leave);
        let id = hit.map(|h| h.0);
        let mut click = None;
        match event {
            Pointer::Press { blocked } => self.pressed = id.filter(|_| !blocked),
            Pointer::Release => {
                if let Some((id, rect)) = hit.filter(|h| self.pressed == Some(h.0)) {
                    self.focus = None;
                    let typed = self.layout.list.iter().find(|el| el.id == Some(id)).and_then(|el| el.field.as_ref());
                    if let Some((typed, (_, field))) = typed.zip(self.reply.as_mut()) {
                        field.place(typed.caret_at(x, rect, font));
                    }
                    click = Some(self.act(id));
                }
                self.pressed = None;
            }
            _ => {}
        }
        // A press shows too.
        let dirty = self.hover != id || matches!(event, Pointer::Press { .. } | Pointer::Release) && id.is_some();
        self.hover = id;
        let cursor = match id {
            Some(Id::Card(_, Part::Field)) => CursorIcon::Text,
            Some(Id::Card(card, Part::Card)) if !self.notices.iter().any(|n| n.id == card && n.opens) => CursorIcon::Default,
            Some(_) => CursorIcon::Pointer,
            None => CursorIcon::Default,
        };
        Reply { click, dirty, cursor }
    }

    /// Scroll the cards; whether they moved.
    pub fn wheel(&mut self, travel: f32) -> bool {
        let before = self.scroll;
        self.scroll = (self.scroll + travel * 2.0).clamp(0.0, (self.layout.tall - self.layout.view[3]).max(0.0) / self.unit);
        if travel.abs() < NOTCH {
            self.stage.follow();
        }
        self.scroll != before
    }

    pub fn paint(&mut self, env: &Env) -> Option<Pixmap> {
        let brush: Brush<Id> = Brush { regular: &env.fonts.0, bold: &env.fonts.1, accent: self.accent, zoom: self.unit, scale: env.scale, hover: self.hover, focus: self.focus };
        self.stage.compose(&self.layout.scene((0, 0)), &brush, self.hover, self.pressed, self.focus)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::notices::{Leave, Progress, Reply as Replies};

    const NOW: i64 = 1_800_000_000;

    fn notice(id: u32, at: i64) -> Notice {
        Notice {
            id,
            serial: id.into(),
            group: "chat".into(),
            app: "Chat".into(),
            title: format!("n{id}"),
            body: vec![("Hello".into(), false)],
            icon: None,
            picture: None,
            urgent: false,
            buttons: vec![("read".into(), "Mark as read".into())],
            opens: true,
            reply: Some(Replies { label: "Reply".into(), placeholder: "Type".into() }),
            progress: None,
            at,
            leave: Leave::Default,
            transient: false,
            popup: false,
            missed: false,
        }
    }

    fn fonts() -> (Font, Font) {
        (Font::load("sans").unwrap(), Font::load("sans:semibold").unwrap())
    }

    fn list(notices: Vec<Notice>, fonts: &(Font, Font)) -> List {
        let mut list = List::new(WIDTH, 1.0);
        list.height = 558.0;
        list.update(&State { list: notices.into_iter().map(Arc::new).collect(), ..Default::default() });
        list.build(fonts, [0.5; 3], NOW);
        list
    }

    fn words(elements: &[El<Id>]) -> Vec<&str> {
        elements.iter().filter_map(|el| el.label.as_ref()).map(|l| l.text.as_str()).collect()
    }

    fn click(list: &mut List, id: Id, fonts: &(Font, Font)) -> Option<Effect> {
        let [x, y, w, h] = list.layout.rect(id).unwrap();
        let at = (x + w / 2.0, y + h / 2.0);
        list.pointer(Pointer::Press { blocked: false }, at, true, &fonts.0);
        let effect = list.pointer(Pointer::Release, at, true, &fonts.0).click.flatten();
        list.build(fonts, [0.5; 3], NOW);
        effect
    }

    #[test]
    fn days_are_named_and_today_is_not() {
        let today = Date::new(2026, 12, 30);
        assert_eq!(heading(today, today), None);
        assert_eq!(heading(today.add(1), today), None, "a clock set back");
        assert_eq!(heading(today.add(-1), today).as_deref(), Some("Yesterday"));
        assert_eq!(heading(today.add(-2), today).as_deref(), Some("Monday, December 28"));
        assert_eq!((ages(NOW, NOW), ages(NOW - 61, NOW), ages(NOW - 3600, NOW)), (Some(60), Some(59), None));
    }

    #[test]
    fn newest_first_under_one_heading_for_each_day() {
        let fonts = fonts();
        let day = 86_400;
        let l = list(vec![notice(1, NOW - 2 * day), notice(2, NOW), notice(3, NOW - day), notice(4, NOW - day - 1)], &fonts);
        let titles: Vec<&str> = words(&l.layout.list).into_iter().filter(|w| w.starts_with('n') && w.len() == 2 || *w == "Yesterday" || w.contains(", ")).collect();
        assert_eq!(titles.len(), 6, "{titles:?}");
        assert_eq!(titles[..4], ["n2", "Yesterday", "n3", "n4"]);
        assert_eq!(titles[5], "n1");
    }

    #[test]
    fn empty_says_so_and_offers_nothing_to_clear() {
        let fonts = fonts();
        let l = list(Vec::new(), &fonts);
        assert!(words(&l.layout.fixed).contains(&"You're all caught up"));
        assert!(l.layout.rect(Id::Clear).is_none() && l.layout.rect(Id::Quiet).is_some() && l.layout.list.is_empty());
        let mut job = notice(1, NOW);
        job.progress = Some(Progress { percent: Some(5), paused: false, can_pause: true, can_cancel: true });
        assert!(list(vec![job], &fonts).layout.rect(Id::Clear).is_none(), "a running job stays");
        let l = list(vec![notice(1, NOW)], &fonts);
        assert!(l.layout.rect(Id::Clear).is_some() && !words(&l.layout.fixed).contains(&"You're all caught up"));
    }

    #[test]
    fn the_head_and_the_cards_ask_for_what_they_say() {
        let fonts = fonts();
        let mut l = list(vec![notice(7, NOW)], &fonts);
        click(&mut l, Id::Quiet, &fonts);
        click(&mut l, Id::Clear, &fonts);
        assert_eq!(click(&mut l, Id::Card(7, Part::Button(0)), &fonts), None);
        assert_eq!(click(&mut l, Id::Card(7, Part::Card), &fonts), Some(Effect::Close));
        assert_eq!(std::mem::take(&mut l.asks), [Ask::Send(Command::Quiet(true)), Ask::Send(Command::Clear), Ask::Press(7, "read".into()), Ask::Open(7)]);
    }

    #[test]
    fn the_close_button_shows_inside_the_corner() {
        let fonts = fonts();
        let mut l = list(vec![notice(7, NOW)], &fonts);
        assert!(l.layout.rect(Id::Card(7, Part::Close)).is_none());
        let [x, y, w, h] = l.layout.rect(Id::Card(7, Part::Card)).unwrap();
        l.pointer(Pointer::Move, (x + w / 2.0, y + h / 2.0), true, &fonts.0);
        l.build(&fonts, [0.5; 3], NOW);
        let [cx, cy, cw, ch] = l.layout.rect(Id::Card(7, Part::Close)).unwrap();
        assert!(cx >= x && cy >= y && cx + cw <= x + w && cy + ch <= y + h);
        assert!(!words(&l.layout.list).contains(&"now"), "it takes the time's place");
        click(&mut l, Id::Card(7, Part::Close), &fonts);
        assert_eq!(l.asks, [Ask::Send(Command::Close(7))]);
    }

    #[test]
    fn a_reply_is_typed_sent_or_left() {
        let fonts = fonts();
        let mut l = list(vec![notice(7, NOW)], &fonts);
        click(&mut l, Id::Card(7, Part::Reply), &fonts);
        l.key(Key::Text("on"), false);
        l.key(Key::Text(" "), false);
        l.key(Key::Text("my way"), false);
        l.key(Key::Enter, false);
        assert_eq!(std::mem::take(&mut l.asks), [Ask::Send(Command::Reply(7, "on my way".into()))]);
        l.build(&fonts, [0.5; 3], NOW);
        click(&mut l, Id::Card(7, Part::Reply), &fonts);
        assert_eq!(l.key(Key::Escape, false), None, "back to the buttons first");
        assert_eq!(l.key(Key::Escape, false), Some(Effect::Close));
    }

    #[test]
    fn the_keyboard_walks_the_head_and_the_cards_and_scrolls_to_them() {
        let fonts = fonts();
        let mut l = list((1..=9).map(|i| notice(i, NOW - i64::from(i))).collect(), &fonts);
        let mut seen = Vec::new();
        for _ in 0..3 {
            l.key(Key::Tab, false);
            seen.push(l.focus.unwrap());
        }
        assert_eq!(seen, [Id::Quiet, Id::Clear, Id::Card(1, Part::Card)]);
        l.key(Key::Tab, true);
        l.key(Key::Tab, true);
        l.key(Key::Tab, true);
        assert!(matches!(l.focus, Some(Id::Card(9, _))), "round to the last: {:?}", l.focus);
        assert!(l.scroll > 0.0);
        assert!(l.wheel(-10_000.0) && l.scroll == 0.0);
    }
}

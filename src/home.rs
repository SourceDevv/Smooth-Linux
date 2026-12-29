//! What the panel holds, after Smooth's home panel: its layout, painting, clicks and keys. A list
//! of elements is built from the state, and both painting and hit testing walk it. No Wayland.
use crate::clock::Now;
use crate::date::{Date, MONTHS, WEEKDAYS};
use crate::draw;
use crate::edit::Field;
use crate::media::{Command, Player};
use crate::preview::ellipsize;
use crate::store::{Event, Store, Todo, quick_add};
use crate::text::Font;
use crate::timer::{self, Timer};
use resvg::tiny_skia::{FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, PixmapPaint, Stroke, Transform};
use std::time::{Duration, Instant};

/// Width of the panel at zoom 1.
pub const WIDTH: f32 = 440.0;
const PAD: f32 = 18.0;
/// Rows of the selected day in view; the area is this tall however many there are.
const ROWS: usize = 3;
/// How long a delete can be taken back.
const UNDO: Duration = Duration::from_secs(5);

/// What can be clicked or focused.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Id {
    Close,
    Previous,
    PlayPause,
    Next,
    Seek,
    Duration,
    Preset(u64),
    Pause,
    Stop,
    Check(usize),
    DropTodo(usize),
    TodoField,
    Month,
    Back,
    Forward,
    Day(Date),
    DropEvent(usize),
    EventField,
    Undo(u32),
}

impl Id {
    fn is_field(self) -> bool {
        matches!(self, Id::Duration | Id::TodoField | Id::EventField)
    }
}

/// What the panel asks of its owner.
#[derive(Clone, PartialEq, Debug)]
pub enum Effect {
    Close,
    Media(Command),
    Start(u64),
    ToggleTimer,
    StopTimer,
    Copy(String),
    Paste,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Key<'a> {
    Tab,
    Enter,
    Escape,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    SelectAll,
    Copy,
    Cut,
    Paste,
    Text(&'a str),
}

#[derive(Clone)]
enum Removed {
    Todo(Todo),
    Event(Event),
}

/// A deleted item, whose row offers to take that back.
struct Gone {
    serial: u32,
    /// Its row among those of its list, deleted ones included.
    row: usize,
    what: Removed,
    until: Instant,
}

impl Gone {
    /// The list it was in: the to dos, or the entries of a day.
    fn list(&self) -> Option<Date> {
        match &self.what {
            Removed::Todo(_) => None,
            Removed::Event(e) => Some(e.day),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Row {
    /// An index into the data.
    Item(usize),
    Gone(u32),
}

/// Keeps a click from landing on a control that moved under a still pointer.
#[derive(Default)]
pub struct Guard(Option<((f32, f32), Instant)>);

impl Guard {
    /// The layout changed: `before` and `after` are what was and is under the pointer.
    pub fn shifted<T: PartialEq>(&mut self, pointer: (f32, f32), before: Option<T>, after: Option<T>, now: Instant) {
        if after.is_some() && after != before {
            self.0 = Some((pointer, now + Duration::from_millis(400)));
        }
    }

    /// Whether a press at `pointer` is to be ignored.
    pub fn blocks(&mut self, pointer: (f32, f32), now: Instant) -> bool {
        self.0 = self.0.filter(|&((x, y), until)| now < until && (pointer.0 - x).hypot(pointer.1 - y) < 4.0);
        self.0.is_some()
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Icon {
    Check,
    Cross,
    Left,
    Right,
    Down,
    Up,
    Play,
    Pause,
    Previous,
    Next,
    Note,
    Plus,
}

#[derive(Clone, Copy, PartialEq)]
enum Align {
    Left,
    Centre,
    Right,
}

struct Label {
    text: String,
    size: f32,
    bold: bool,
    align: Align,
    color: [f32; 4],
}

#[derive(Default)]
struct El {
    /// Logical pixels of the content.
    rect: [f32; 4],
    radius: f32,
    fill: Option<[f32; 4]>,
    ring: Option<[f32; 4]>,
    label: Option<Label>,
    /// The icon, its size and its colour.
    icon: Option<(Icon, f32, [f32; 4])>,
    art: bool,
    id: Option<Id>,
    /// Shown inside a field, with the placeholder of an empty one.
    field: Option<(Id, &'static str)>,
    /// Left out of the Tab order.
    skip: bool,
}

const fn white(a: f32) -> [f32; 4] {
    [1.0, 1.0, 1.0, a]
}

fn label(text: impl Into<String>, size: f32, bold: bool, align: Align, color: [f32; 4]) -> Option<Label> {
    Some(Label { text: text.into(), size, bold, align, color })
}

/// The things the panel shows that live outside it.
pub struct World<'a> {
    pub now: Now,
    pub player: Option<&'a Player>,
    pub timer: Option<&'a Timer>,
    /// Milliseconds on the timer's clock.
    pub ticks: u64,
    pub accent: [f32; 3],
    /// Width of the header's clock, which the owner draws.
    pub clock_width: f32,
}

pub struct Home {
    pub store: Store,
    pub selected: Date,
    pub expanded: bool,
    name: String,
    /// The weekday the locale's weeks start on, 0 is Monday.
    first_weekday: usize,
    pub duration: Field,
    pub todo: Field,
    pub event: Field,
    pub focus: Option<Id>,
    pub hover: Option<Id>,
    elements: Vec<El>,
    pub height: f32,
    zoom: f32,
    /// Why the last change was not saved.
    problem: Option<String>,
    gone: Vec<Gone>,
    serial: u32,
    /// The day whose entries are scrolled, and the first row in view.
    scrolled: (Date, usize),
    /// Where the day's entries are, and wheel travel not yet a whole row.
    entries: [f32; 4],
    wheel: f32,
}

fn greeting(minutes: u32) -> &'static str {
    match minutes / 60 {
        5..12 => "Good morning",
        12..18 => "Good afternoon",
        _ => "Good evening",
    }
}

impl Home {
    pub fn new(store: Store, today: Date, name: String, first_weekday: usize, zoom: f32) -> Home {
        Home {
            store,
            selected: today,
            expanded: false,
            name,
            first_weekday: first_weekday % 7,
            duration: Field::default(),
            todo: Field::default(),
            event: Field::default(),
            focus: None,
            hover: None,
            elements: Vec::new(),
            height: 0.0,
            zoom,
            problem: None,
            gone: Vec::new(),
            serial: 0,
            scrolled: (today, 0),
            entries: [0.0; 4],
            wheel: 0.0,
        }
    }

    pub fn width(&self) -> f32 {
        WIDTH * self.zoom
    }

    /// Where the header's clock goes: its right edge, its middle and its size.
    pub fn clock_spot(&self) -> (f32, f32, f32) {
        let z = self.zoom;
        (self.width() - PAD * z, 36.0 * z, 28.0 * z)
    }

    fn field(&mut self, id: Id) -> Option<&mut Field> {
        match id {
            Id::Duration => Some(&mut self.duration),
            Id::TodoField => Some(&mut self.todo),
            Id::EventField => Some(&mut self.event),
            _ => None,
        }
    }

    fn shown_field(&self, id: Id) -> &Field {
        match id {
            Id::Duration => &self.duration,
            Id::TodoField => &self.todo,
            _ => &self.event,
        }
    }

    /// Lay everything out for the state as it is.
    pub fn build(&mut self, world: &World) {
        let z = self.zoom;
        let full = self.width();
        let (left, inner) = (PAD * z, full - PAD * 2.0 * z);
        let accent = |a: f32| [world.accent[0], world.accent[1], world.accent[2], a];
        let mut out: Vec<El> = Vec::new();
        let text = |rect: [f32; 4], label: Option<Label>| El { rect, label, ..Default::default() };
        let card = |rect: [f32; 4], radius: f32| El { rect, radius, fill: Some(white(0.07)), ..Default::default() };
        let button = |rect: [f32; 4], id: Id, icon: Icon, size: f32, ink: f32| El { rect, radius: rect[3] / 2.0, icon: Some((icon, size, white(ink))), id: Some(id), ..Default::default() };
        let today = world.now.date;

        // Header; the clock itself is drawn by the owner, so it can slide into place.
        let clock = world.clock_width + 20.0 * z;
        out.push(text([left, 16.0 * z, inner - clock, 24.0 * z], label(format!("{}, {}", greeting(world.now.minutes), self.name), 17.0 * z, true, Align::Left, white(0.97))));
        out.push(text([left, 40.0 * z, inner - clock, 18.0 * z], label(format!("{}, {} {}", today.weekday_name(), today.month_name(), today.d), 12.0 * z, false, Align::Left, white(0.62))));
        out.push(El { rect: [full - left - clock + 10.0 * z, 16.0 * z, clock, 40.0 * z], radius: 10.0 * z, id: Some(Id::Close), ..Default::default() });
        let mut y = 70.0 * z;

        if let Some(player) = world.player {
            out.push(card([left, y, inner, 108.0 * z], 14.0 * z));
            let art = [left + 12.0 * z, y + 12.0 * z, 84.0 * z, 84.0 * z];
            out.push(El { rect: art, radius: 10.0 * z, fill: Some(white(0.09)), icon: Some((Icon::Note, 30.0 * z, white(0.5))), art: true, ..Default::default() });
            let x = left + 108.0 * z;
            let wide = inner - 120.0 * z;
            out.push(text([x, y + 11.0 * z, wide, 18.0 * z], label(&player.title, 13.0 * z, true, Align::Left, white(0.96))));
            out.push(text([x, y + 29.0 * z, wide, 16.0 * z], label(&player.artist, 11.0 * z, false, Align::Left, white(0.62))));
            if player.length > 0 {
                let part = player.position() as f32 / player.length as f32;
                let bar = [x, y + 53.0 * z, wide, 4.0 * z];
                out.push(El { rect: bar, radius: 2.0 * z, fill: Some(white(0.18)), ..Default::default() });
                out.push(El { rect: [x, bar[1], wide * part.clamp(0.0, 1.0), 4.0 * z], radius: 2.0 * z, fill: Some(accent(1.0)), ..Default::default() });
                if player.can_seek {
                    out.push(El { rect: [x, y + 47.0 * z, wide, 16.0 * z], radius: 6.0 * z, id: Some(Id::Seek), ..Default::default() });
                }
                let time = |us: i64| {
                    let s = us / 1_000_000;
                    format!("{}:{:02}", s / 60, s % 60)
                };
                out.push(text([x, y + 76.0 * z, 50.0 * z, 16.0 * z], label(time(player.position()), 10.0 * z, false, Align::Left, white(0.6))));
                out.push(text([x + wide - 50.0 * z, y + 76.0 * z, 50.0 * z, 16.0 * z], label(time(player.length), 10.0 * z, false, Align::Right, white(0.6))));
            }
            let middle = x + wide / 2.0;
            let by = y + 68.0 * z;
            out.push(button([middle - 62.0 * z, by + 2.0 * z, 28.0 * z, 28.0 * z], Id::Previous, Icon::Previous, 13.0 * z, 0.9));
            let play = if player.playing { Icon::Pause } else { Icon::Play };
            out.push(El { fill: Some(white(0.95)), icon: Some((play, 14.0 * z, [0.08, 0.09, 0.12, 1.0])), ..button([middle - 16.0 * z, by, 32.0 * z, 32.0 * z], Id::PlayPause, play, 0.0, 0.0) });
            out.push(button([middle + 34.0 * z, by + 2.0 * z, 28.0 * z, 28.0 * z], Id::Next, Icon::Next, 13.0 * z, 0.9));
            y += 118.0 * z;
        }

        // Timer.
        out.push(card([left, y, inner, 50.0 * z], 14.0 * z));
        let chip = |x: f32, w: f32, name: &str, id: Id, fill: [f32; 4]| El {
            rect: [x, y + 9.0 * z, w * z, 32.0 * z],
            radius: 11.0 * z,
            fill: Some(fill),
            label: label(name, 11.5 * z, true, Align::Centre, white(0.95)),
            id: Some(id),
            ..Default::default()
        };
        let right = left + inner - 8.0 * z;
        if let Some(timer) = world.timer {
            out.push(text([left + 14.0 * z, y + 9.0 * z, 140.0 * z, 32.0 * z], label(timer.shown(world.ticks), 22.0 * z, true, Align::Left, white(0.97))));
            out.push(chip(right - 150.0 * z, 78.0, if timer.running() { "Pause" } else { "Resume" }, Id::Pause, accent(0.55)));
            out.push(chip(right - 66.0 * z, 66.0, "Stop", Id::Stop, white(0.1)));
        } else {
            let field = [left + 8.0 * z, y + 9.0 * z, inner - 16.0 * z - (56.0 + 62.0 + 84.0 + 18.0) * z, 32.0 * z];
            out.push(El { rect: field, radius: 11.0 * z, field: Some((Id::Duration, "Timer: 1h 30")), id: Some(Id::Duration), ..Default::default() });
            out.push(chip(right - 214.0 * z, 56.0, "5 min", Id::Preset(300), white(0.1)));
            out.push(chip(right - 152.0 * z, 62.0, "15 min", Id::Preset(900), white(0.1)));
            out.push(chip(right - 84.0 * z, 84.0, "Focus 25", Id::Preset(1500), accent(0.6)));
        }
        y += 62.0 * z;

        // To do.
        let open = self.store.data.todos.iter().filter(|t| !t.done).count();
        out.push(text([left + 2.0 * z, y, inner, 22.0 * z], label(format!("To do  {open}"), 13.0 * z, true, Align::Left, white(0.9))));
        y += 26.0 * z;
        // A deleted row keeps its place and height; its button is not where the cross was, so a
        // double click does not take the delete back.
        let gone_row = |out: &mut Vec<El>, y: f32, x: f32, height: f32, n: u32| {
            out.push(text([x, y, 120.0 * z, height], label("Deleted", 12.0 * z, false, Align::Left, white(0.4))));
            out.push(El { rect: [left + inner - 100.0 * z, y + (height - 24.0 * z) / 2.0, 60.0 * z, 24.0 * z], radius: 8.0 * z, fill: Some(white(0.1)), label: label("Undo", 11.5 * z, true, Align::Centre, white(0.95)), id: Some(Id::Undo(n)), ..Default::default() });
        };
        for row in self.rows(None) {
            let i = match row {
                Row::Item(i) => i,
                Row::Gone(n) => {
                    gone_row(&mut out, y, left + 32.0 * z, 31.0 * z, n);
                    y += 32.0 * z;
                    continue;
                }
            };
            let todo = &self.store.data.todos[i];
            let check = [left + 4.0 * z, y + 6.0 * z, 19.0 * z, 19.0 * z];
            out.push(El {
                rect: check,
                radius: 6.0 * z,
                fill: todo.done.then(|| accent(0.9)),
                ring: Some(white(0.4)),
                icon: todo.done.then_some((Icon::Check, 12.0 * z, white(1.0))),
                id: Some(Id::Check(i)),
                ..Default::default()
            });
            out.push(text([left + 32.0 * z, y, inner - 66.0 * z, 31.0 * z], label(&todo.text, 12.0 * z, false, Align::Left, white(if todo.done { 0.4 } else { 0.92 }))));
            out.push(button([left + inner - 28.0 * z, y + 4.0 * z, 24.0 * z, 24.0 * z], Id::DropTodo(i), Icon::Cross, 9.0 * z, 0.6));
            y += 32.0 * z;
        }
        out.push(El { rect: [left, y + 2.0 * z, inner, 34.0 * z], radius: 11.0 * z, fill: Some(white(0.07)), field: Some((Id::TodoField, "Add a to do")), id: Some(Id::TodoField), ..Default::default() });
        y += 48.0 * z;

        // Calendar.
        let shown = self.selected;
        out.push(El {
            rect: [left, y, 170.0 * z, 28.0 * z],
            radius: 9.0 * z,
            label: label(format!("{} {}", MONTHS[usize::from(shown.m) - 1], shown.y), 14.0 * z, true, Align::Left, white(0.97)),
            icon: Some((if self.expanded { Icon::Up } else { Icon::Down }, 10.0 * z, white(0.7))),
            id: Some(Id::Month),
            ..Default::default()
        });
        out.push(button([left + inner - 62.0 * z, y, 28.0 * z, 28.0 * z], Id::Back, Icon::Left, 10.0 * z, 0.75));
        out.push(button([left + inner - 30.0 * z, y, 28.0 * z, 28.0 * z], Id::Forward, Icon::Right, 10.0 * z, 0.75));
        y += 32.0 * z;
        let cell = inner / 7.0;
        for column in 0..7 {
            let name = &WEEKDAYS[(self.first_weekday + column) % 7][..3];
            out.push(text([left + cell * column as f32, y, cell, 16.0 * z], label(name, 10.0 * z, false, Align::Centre, white(0.45))));
        }
        y += 19.0 * z;
        // Six weeks hold any month, so the panel keeps its height from one to the next.
        let (start, weeks) = if self.expanded {
            (Date { d: 1, ..shown }.week_start(self.first_weekday), 6)
        } else {
            (shown.week_start(self.first_weekday), 1)
        };
        for n in 0..weeks * 7 {
            let day = start.add(n as i64);
            let x = left + cell * (n % 7) as f32 + (cell - 34.0 * z) / 2.0;
            let top = y + 36.0 * z * (n / 7) as f32;
            let is_today = day == today;
            let ink = if day.m == shown.m || !self.expanded { 0.95 } else { 0.3 };
            out.push(El {
                rect: [x, top, 34.0 * z, 34.0 * z],
                radius: 11.0 * z,
                fill: is_today.then(|| accent(0.85)),
                ring: (day == self.selected && !is_today).then(|| white(0.45)),
                label: label(day.d.to_string(), 12.0 * z, is_today, Align::Centre, white(ink)),
                id: Some(Id::Day(day)),
                skip: day != self.selected,
                ..Default::default()
            });
            let dots = self.store.data.events.iter().filter(|e| e.day == day).count().min(3);
            for k in 0..dots {
                let x = x + 17.0 * z + (k as f32 - (dots - 1) as f32 / 2.0) * 5.0 * z - 1.5 * z;
                out.push(El { rect: [x, top + 27.0 * z, 3.0 * z, 3.0 * z], radius: 1.5 * z, fill: Some(if is_today { white(1.0) } else { accent(1.0) }), ..Default::default() });
            }
        }
        y += 36.0 * z * weeks as f32 + 8.0 * z;

        // The selected day: three rows' room however many entries it has.
        let rows = self.rows(Some(self.selected));
        let first = if self.scrolled.0 == self.selected { self.scrolled.1 } else { 0 }.min(rows.len().saturating_sub(ROWS));
        self.scrolled = (self.selected, first);
        let room = 38.0 * z * ROWS as f32;
        self.entries = [left, y, inner + 8.0 * z, room];
        if rows.is_empty() {
            out.push(text([left, y, inner, room - 4.0 * z], label("Nothing planned", 12.0 * z, false, Align::Centre, white(0.35))));
        }
        for (n, &row) in rows.iter().enumerate() {
            if n < first || n >= first + ROWS {
                // Kept for Tab, which scrolls to it.
                let id = match row {
                    Row::Item(i) => Id::DropEvent(i),
                    Row::Gone(n) => Id::Undo(n),
                };
                out.push(El { id: Some(id), ..Default::default() });
                continue;
            }
            let top = y + 38.0 * z * (n - first) as f32;
            out.push(card([left, top, inner, 34.0 * z], 10.0 * z));
            let i = match row {
                Row::Item(i) => i,
                Row::Gone(n) => {
                    gone_row(&mut out, top, left + 18.0 * z, 34.0 * z, n);
                    continue;
                }
            };
            let event = &self.store.data.events[i];
            out.push(El { rect: [left + 7.0 * z, top + 7.0 * z, 3.0 * z, 20.0 * z], radius: 1.5 * z, fill: Some(accent(1.0)), ..Default::default() });
            let time = event.at.map_or(String::new(), crate::date::clock);
            out.push(text([left + 18.0 * z, top, 70.0 * z, 34.0 * z], label(time, 10.5 * z, false, Align::Left, white(0.65))));
            out.push(text([left + 94.0 * z, top, inner - 128.0 * z, 34.0 * z], label(&event.title, 12.0 * z, false, Align::Left, white(0.95))));
            out.push(button([left + inner - 30.0 * z, top + 5.0 * z, 24.0 * z, 24.0 * z], Id::DropEvent(i), Icon::Cross, 9.0 * z, 0.6));
        }
        if rows.len() > ROWS {
            let track = room - 4.0 * z;
            let part = |n: usize| track * n as f32 / rows.len() as f32;
            out.push(El { rect: [left + inner + 4.0 * z, y + part(first), 3.0 * z, part(ROWS)], radius: 1.5 * z, fill: Some(white(0.25)), ..Default::default() });
        }
        y += room;
        let hint = if self.selected == today { "Add to today: lunch 13:00".to_string() } else { format!("Add to {} {}: lunch 13:00", &self.selected.month_name()[..3], self.selected.d) };
        out.push(El { rect: [left, y + 2.0 * z, inner, 34.0 * z], radius: 11.0 * z, fill: Some(white(0.07)), field: Some((Id::EventField, "")), id: Some(Id::EventField), ..Default::default() });
        if self.event.text.is_empty() {
            out.push(text([left + 30.0 * z, y + 2.0 * z, inner - 38.0 * z, 34.0 * z], label(hint, 12.0 * z, false, Align::Left, white(0.4))));
        }
        y += 40.0 * z;
        if let Some(problem) = &self.problem {
            out.push(text([left, y, inner, 16.0 * z], label(problem, 10.5 * z, false, Align::Left, [0.98, 0.75, 0.14, 1.0])));
            y += 18.0 * z;
        }
        self.height = y + 12.0 * z;
        self.elements = out;
    }

    /// The rows of the to dos (`None`) or of a day's entries, deleted ones in their places.
    fn rows(&self, list: Option<Date>) -> Vec<Row> {
        let mut items = match list {
            None => (0..self.store.data.todos.len()).collect(),
            Some(day) => self.store.data.on(day),
        }
        .into_iter()
        .peekable();
        let mut gone: Vec<&Gone> = self.gone.iter().filter(|g| g.list() == list).collect();
        gone.sort_by_key(|g| g.row);
        let mut gone = gone.into_iter().peekable();
        let mut rows = Vec::new();
        loop {
            let deleted = gone.next_if(|g| g.row <= rows.len() || items.peek().is_none());
            match deleted.map(|g| Row::Gone(g.serial)).or_else(|| items.next().map(Row::Item)) {
                Some(row) => rows.push(row),
                None => return rows,
            }
        }
    }

    /// Delete to do or entry `i`, keeping it for a while.
    fn delete(&mut self, id: Id) {
        let (list, i) = match id {
            Id::DropTodo(i) if i < self.store.data.todos.len() => (None, i),
            Id::DropEvent(i) if i < self.store.data.events.len() => (Some(self.store.data.events[i].day), i),
            _ => return,
        };
        let row = self.rows(list).iter().position(|&r| r == Row::Item(i)).unwrap_or(0);
        let what = match list {
            None => Removed::Todo(self.store.data.todos.remove(i)),
            Some(_) => Removed::Event(self.store.data.events.remove(i)),
        };
        self.serial += 1;
        self.gone.push(Gone { serial: self.serial, row, what, until: Instant::now() + UNDO });
        // From the keyboard, the focus moves to taking it back.
        self.focus = (self.focus == Some(id)).then_some(Id::Undo(self.serial));
        self.hover = None;
        self.save();
    }

    fn undo(&mut self, serial: u32) {
        let Some(at) = self.gone.iter().position(|g| g.serial == serial) else { return };
        let rows = self.rows(self.gone[at].list());
        // Back in front of the item that now follows it.
        let next = rows.iter().skip_while(|&&r| r != Row::Gone(serial)).find_map(|&r| if let Row::Item(i) = r { Some(i) } else { None });
        let data = &mut self.store.data;
        match self.gone.remove(at).what {
            Removed::Todo(todo) => data.todos.insert(next.unwrap_or(data.todos.len()), todo),
            Removed::Event(event) => data.events.insert(next.unwrap_or(data.events.len()), event),
        }
        (self.focus, self.hover) = (None, None);
        self.save();
    }

    /// A new item landed in `list` as its `rank`th: deleted rows after it move down one.
    fn added(&mut self, list: Option<Date>, rank: usize) {
        let mut gone: Vec<&mut Gone> = self.gone.iter_mut().filter(|g| g.list() == list).collect();
        gone.sort_by_key(|g| g.row);
        for (before, g) in gone.into_iter().enumerate() {
            if rank < g.row - before {
                g.row += 1;
            }
        }
    }

    /// When the next deleted row goes away.
    pub fn expiry(&self) -> Option<Instant> {
        self.gone.iter().map(|g| g.until).min()
    }

    /// Close up the rows whose time to be taken back has passed; whether any did.
    pub fn expire(&mut self, now: Instant) -> bool {
        let mut any = false;
        while let Some(at) = self.gone.iter().position(|g| g.until <= now) {
            let old = self.gone.remove(at);
            for g in self.gone.iter_mut().filter(|g| g.list() == old.list() && g.row > old.row) {
                g.row -= 1;
            }
            if self.focus == Some(Id::Undo(old.serial)) {
                self.focus = None;
            }
            // The rows moved, so the highlight may now be on another item.
            self.hover = None;
            any = true;
        }
        any
    }

    /// Scroll the day's entries so that row `rank` is in view.
    fn reveal(&mut self, rank: usize) {
        let first = if self.scrolled.0 == self.selected { self.scrolled.1 } else { 0 };
        self.scrolled = (self.selected, first.min(rank).max((rank + 1).saturating_sub(ROWS)));
    }

    /// Wheel travel over the content at `(x, y)`. `None` if it is not for the day's entries,
    /// otherwise whether they moved.
    pub fn wheel(&mut self, x: f32, y: f32, travel: f32) -> Option<bool> {
        let [ex, ey, w, h] = self.entries;
        let count = self.rows(Some(self.selected)).len();
        if count <= ROWS || !(ex..ex + w).contains(&x) || !(ey..ey + h).contains(&y) {
            return None;
        }
        // One notch of a wheel is 15 or so.
        self.wheel += travel;
        let steps = (self.wheel / 15.0).trunc();
        self.wheel -= steps * 15.0;
        let first = if self.scrolled.0 == self.selected { self.scrolled.1 } else { 0 };
        let moved = (first as i64 + steps as i64).clamp(0, (count - ROWS) as i64) as usize;
        self.scrolled = (self.selected, moved);
        Some(moved != first)
    }

    /// Paint the elements into a picture as wide as the panel and `height` tall, in RGBA.
    pub fn paint(&self, regular: &Font, bold: &Font, art: Option<&Pixmap>, accent: [f32; 3], scale: u32) -> Option<Pixmap> {
        let s = scale as f32;
        let z = self.zoom;
        let mut out = Pixmap::new((self.width() * s).ceil() as u32, (self.height * s).ceil() as u32)?;
        // Entries scrolled out of view are there for the keyboard only.
        for el in self.elements.iter().filter(|e| e.rect[2] > 0.0) {
            let physical = el.rect.map(|v| v * s);
            let [x, y, w, h] = physical;
            let radius = el.radius * s;
            let hovered = el.id.is_some() && el.id == self.hover;
            if let Some(fill) = el.fill {
                draw::fill(&mut out.as_mut(), physical, radius, fill);
            }
            if hovered && !el.id.is_some_and(Id::is_field) {
                draw::fill(&mut out.as_mut(), physical, radius, white(0.09));
            }
            if let Some(ring) = el.ring {
                draw::ring(&mut out.as_mut(), physical, radius, z * s * 1.2, ring);
            }
            if el.art
                && let Some(art) = art
            {
                let k = w / art.width() as f32;
                let paint = PixmapPaint { quality: resvg::tiny_skia::FilterQuality::Bilinear, ..Default::default() };
                out.draw_pixmap(0, 0, art.as_ref(), &paint, Transform::from_row(k, 0.0, 0.0, k, x, y), None);
            } else if let Some((icon, size, color)) = el.icon {
                // Beside a label it sits after the text; alone, in the middle.
                let cx = match &el.label {
                    Some(l) => x + bold.width(&l.text, l.size * s) + 14.0 * z * s,
                    None => x + w / 2.0,
                };
                draw_icon(&mut out, icon, cx, y + h / 2.0, size * s, color);
            }
            if let Some(l) = &el.label {
                let font = if l.bold { bold } else { regular };
                let size = l.size * s;
                let text = ellipsize(font, &l.text, size, w.max(1.0));
                let width = font.width(&text, size);
                let left = match l.align {
                    Align::Left => x,
                    Align::Centre => x + (w - width) / 2.0,
                    Align::Right => x + w - width,
                };
                font.draw(&mut out.as_mut(), &text, left.round(), y + h / 2.0, size, l.color);
            }
            if let Some((id, placeholder)) = el.field {
                self.paint_field(&mut out, id, placeholder, physical, regular, accent, s);
            }
            if el.id.is_some() && el.id == self.focus {
                draw::ring(&mut out.as_mut(), physical, radius, 1.6 * z * s, [accent[0], accent[1], accent[2], 1.0]);
            }
        }
        Some(out)
    }

    /// The left edge of a field's text and the part of it scrolled out of view.
    fn field_text(&self, id: Id, [x, _, w, _]: [f32; 4], font: &Font, size: f32, unit: f32) -> (f32, f32) {
        let field = self.shown_field(id);
        let room = w - 24.0 * unit - if id == Id::Duration { 0.0 } else { 18.0 * unit };
        let caret = font.width(&field.text[..field.caret], size);
        let start = x + 12.0 * unit + if id == Id::Duration { 0.0 } else { 18.0 * unit };
        (start, (caret - room).max(0.0))
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_field(&self, out: &mut Pixmap, id: Id, placeholder: &str, rect: [f32; 4], font: &Font, accent: [f32; 3], s: f32) {
        let z = self.zoom;
        let [x, y, w, h] = rect;
        let size = 12.0 * z * s;
        let field = self.shown_field(id);
        if id != Id::Duration {
            draw_icon(out, Icon::Plus, x + 16.0 * z * s, y + h / 2.0, 11.0 * z * s, white(0.55));
        }
        let (start, hidden) = self.field_text(id, rect, font, size, z * s);
        // The text is painted on its own strip, which cuts what does not fit.
        let room = (x + w - 8.0 * z * s - start).max(1.0);
        let Some(mut strip) = Pixmap::new(room.ceil() as u32, h.ceil() as u32) else { return };
        let target = &mut strip.as_mut();
        if let Some((a, b)) = field.selection()
            && self.focus == Some(id)
        {
            let from = font.width(&field.text[..a], size) - hidden;
            let to = font.width(&field.text[..b], size) - hidden;
            draw::fill(target, [from, h / 2.0 - 9.0 * z * s, to - from, 18.0 * z * s], 3.0 * s, [accent[0], accent[1], accent[2], 0.5]);
        }
        if field.text.is_empty() {
            font.draw(target, placeholder, 0.0, h / 2.0, size, white(0.4));
        } else {
            font.draw(target, &field.text, -hidden.round(), h / 2.0, size, white(0.95));
        }
        if self.focus == Some(id) {
            let caret = (font.width(&field.text[..field.caret], size) - hidden).round();
            draw::fill(target, [caret, h / 2.0 - 8.0 * z * s, 1.5 * s, 16.0 * z * s], 0.0, white(0.9));
        }
        out.draw_pixmap(start.round() as i32, y.round() as i32, strip.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
    }

    /// What is under a point of the content.
    pub fn hit(&self, x: f32, y: f32) -> Option<(Id, [f32; 4])> {
        self.elements.iter().rev().find_map(|el| {
            let [ex, ey, w, h] = el.rect;
            el.id.filter(|_| (ex..ex + w).contains(&x) && (ey..ey + h).contains(&y)).map(|id| (id, el.rect))
        })
    }

    /// Where the focused element is, to scroll it into view.
    pub fn focused(&self) -> Option<[f32; 4]> {
        self.elements.iter().find(|el| el.id.is_some() && el.id == self.focus && el.rect[2] > 0.0).map(|el| el.rect)
    }

    fn save(&mut self) {
        self.problem = self.store.save().err().map(|e| format!("Not saved: {e}"));
    }

    /// A click on `id`, at `x` of its `rect`. `font` places the caret of a field.
    pub fn click(&mut self, id: Id, x: f32, rect: [f32; 4], font: Option<&Font>) -> Option<Effect> {
        self.focus = id.is_field().then_some(id);
        if id.is_field() {
            let size = 12.0 * self.zoom;
            if let Some(font) = font {
                let (start, hidden) = self.field_text(id, rect, font, size, self.zoom);
                let text = self.shown_field(id).text.clone();
                let ends = text.char_indices().map(|(i, c)| i + c.len_utf8());
                let nearest = std::iter::once(0).chain(ends).min_by(|&a, &b| {
                    let away = |i: usize| (start + font.width(&text[..i], size) - hidden - x).abs();
                    away(a).total_cmp(&away(b))
                });
                if let Some(field) = self.field(id) {
                    field.place(nearest.unwrap_or(0));
                }
            }
            return None;
        }
        if id == Id::Seek {
            return Some(Effect::Media(Command::Seek((x - rect[0]) / rect[2])));
        }
        self.act(id)
    }

    fn act(&mut self, id: Id) -> Option<Effect> {
        match id {
            Id::Close => return Some(Effect::Close),
            Id::Previous => return Some(Effect::Media(Command::Previous)),
            Id::PlayPause => return Some(Effect::Media(Command::PlayPause)),
            Id::Next => return Some(Effect::Media(Command::Next)),
            Id::Preset(seconds) => return Some(Effect::Start(seconds)),
            Id::Pause => return Some(Effect::ToggleTimer),
            Id::Stop => return Some(Effect::StopTimer),
            Id::Check(i) => {
                self.store.data.todos.get_mut(i)?.done ^= true;
                self.save();
            }
            Id::DropTodo(_) | Id::DropEvent(_) => self.delete(id),
            Id::Undo(serial) => self.undo(serial),
            Id::Month => self.expanded = !self.expanded,
            Id::Back | Id::Forward => {
                let way = if id == Id::Back { -1 } else { 1 };
                self.selected = if self.expanded { self.selected.add_months(way) } else { self.selected.add(i64::from(way) * 7) };
            }
            Id::Day(day) => self.selected = day,
            _ => {}
        }
        None
    }

    /// Enter in a field.
    fn submit(&mut self, id: Id) -> Option<Effect> {
        match id {
            Id::Duration => {
                let seconds = timer::parse(&self.duration.text)?;
                self.duration.clear();
                return Some(Effect::Start(seconds));
            }
            Id::TodoField => {
                let text = self.todo.text.trim().to_string();
                if !text.is_empty() {
                    self.store.data.todos.push(Todo { done: false, text });
                    self.todo.clear();
                    self.added(None, self.store.data.todos.len() - 1);
                    self.save();
                }
            }
            Id::EventField => {
                let (title, at) = quick_add(&self.event.text);
                if !title.is_empty() {
                    self.store.data.events.push(Event { day: self.selected, at, title });
                    self.event.clear();
                    let new = self.store.data.events.len() - 1;
                    let rank = self.store.data.on(self.selected).iter().position(|&i| i == new).unwrap_or(0);
                    self.added(Some(self.selected), rank);
                    if let Some(row) = self.rows(Some(self.selected)).iter().position(|&r| r == Row::Item(new)) {
                        self.reveal(row);
                    }
                    self.save();
                }
            }
            _ => {}
        }
        None
    }

    fn tab(&mut self, back: bool) {
        let order: Vec<Id> = self.elements.iter().filter(|e| !e.skip).filter_map(|e| e.id).collect();
        let at = self.focus.and_then(|f| order.iter().position(|&id| id == f));
        let next = match (at, back) {
            (Some(i), false) => (i + 1) % order.len(),
            (Some(i), true) => (i + order.len() - 1) % order.len(),
            (None, false) => 0,
            (None, true) => order.len().saturating_sub(1),
        };
        self.focus = order.get(next).copied();
        let row = self.rows(Some(self.selected)).iter().position(|&r| match r {
            Row::Item(i) => self.focus == Some(Id::DropEvent(i)),
            Row::Gone(n) => self.focus == Some(Id::Undo(n)),
        });
        if let Some(row) = row {
            self.reveal(row);
        }
    }

    pub fn key(&mut self, key: Key, shift: bool) -> Option<Effect> {
        match key {
            Key::Tab => {
                self.tab(shift);
                return None;
            }
            // Out of a field first, then out of the panel.
            Key::Escape => {
                return match self.focus.take() {
                    Some(id) if id.is_field() => None,
                    _ => Some(Effect::Close),
                };
            }
            _ => {}
        }
        let focus = self.focus?;
        if let Id::Day(day) = focus {
            let step = match key {
                Key::Left => -1,
                Key::Right => 1,
                Key::Up => -7,
                Key::Down => 7,
                Key::Enter => 0,
                _ => return None,
            };
            self.selected = day.add(step);
            self.focus = Some(Id::Day(self.selected));
            return None;
        }
        if !focus.is_field() {
            return match key {
                Key::Enter | Key::Text(" ") => self.act(focus),
                _ => None,
            };
        }
        if key == Key::Enter {
            return self.submit(focus);
        }
        if key == Key::Paste {
            return Some(Effect::Paste);
        }
        let field = self.field(focus)?;
        match key {
            Key::Backspace => field.backspace(),
            Key::Delete => field.delete(),
            Key::Left => field.left(shift),
            Key::Right => field.right(shift),
            Key::Home | Key::Up => field.home(shift),
            Key::End | Key::Down => field.end(shift),
            Key::SelectAll => field.select_all(),
            Key::Copy => return field.selected().map(|s| Effect::Copy(s.to_string())),
            Key::Cut => {
                let cut = field.selected().map(str::to_string);
                field.remove_selection();
                return cut.map(Effect::Copy);
            }
            Key::Text(text) => field.insert(text),
            _ => {}
        }
        None
    }

    pub fn paste(&mut self, text: &str) {
        if let Some(field) = self.focus.and_then(|id| self.field(id)) {
            field.insert(text.trim_end_matches('\n'));
        }
    }
}

/// Icons drawn as lines in a square of `size` around a centre.
fn draw_icon(target: &mut Pixmap, icon: Icon, cx: f32, cy: f32, size: f32, [r, g, b, a]: [f32; 4]) {
    let mut path = PathBuilder::new();
    let h = size / 2.0;
    let at = |x: f32, y: f32| (cx + x * h, cy + y * h);
    let mut line = |points: &[(f32, f32)], close: bool| {
        for (i, &(x, y)) in points.iter().enumerate() {
            let (x, y) = at(x, y);
            if i == 0 { path.move_to(x, y) } else { path.line_to(x, y) }
        }
        if close {
            path.close();
        }
    };
    let mut filled = false;
    match icon {
        Icon::Check => line(&[(-0.8, 0.05), (-0.25, 0.6), (0.85, -0.55)], false),
        Icon::Cross => {
            line(&[(-0.8, -0.8), (0.8, 0.8)], false);
            line(&[(0.8, -0.8), (-0.8, 0.8)], false);
        }
        Icon::Left => line(&[(0.35, -0.8), (-0.45, 0.0), (0.35, 0.8)], false),
        Icon::Right => line(&[(-0.35, -0.8), (0.45, 0.0), (-0.35, 0.8)], false),
        Icon::Down => line(&[(-0.8, -0.35), (0.0, 0.45), (0.8, -0.35)], false),
        Icon::Up => line(&[(-0.8, 0.35), (0.0, -0.45), (0.8, 0.35)], false),
        Icon::Plus => {
            line(&[(-0.9, 0.0), (0.9, 0.0)], false);
            line(&[(0.0, -0.9), (0.0, 0.9)], false);
        }
        Icon::Note => {
            line(&[(-0.3, 0.55), (-0.3, -0.7), (0.75, -0.95), (0.75, 0.3)], false);
            line(&[(-0.75, 0.55), (-0.55, 0.35), (-0.3, 0.55), (-0.55, 0.8)], true);
            line(&[(0.3, 0.3), (0.5, 0.1), (0.75, 0.3), (0.5, 0.55)], true);
        }
        Icon::Play => {
            filled = true;
            line(&[(-0.55, -0.85), (0.85, 0.0), (-0.55, 0.85)], true);
        }
        Icon::Pause => {
            filled = true;
            line(&[(-0.7, -0.8), (-0.2, -0.8), (-0.2, 0.8), (-0.7, 0.8)], true);
            line(&[(0.2, -0.8), (0.7, -0.8), (0.7, 0.8), (0.2, 0.8)], true);
        }
        Icon::Previous | Icon::Next => {
            filled = true;
            let way = if icon == Icon::Next { 1.0 } else { -1.0 };
            line(&[(-0.8 * way, -0.8), (0.45 * way, 0.0), (-0.8 * way, 0.8)], true);
            line(&[(0.5 * way, -0.8), (0.85 * way, -0.8), (0.85 * way, 0.8), (0.5 * way, 0.8)], true);
        }
    }
    let Some(path) = path.finish() else { return };
    let mut paint = Paint { anti_alias: true, ..Default::default() };
    paint.set_color_rgba8((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8, (a * 255.0) as u8);
    let target = &mut target.as_mut();
    if filled {
        target.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    } else {
        let stroke = Stroke { width: (size / 8.0).max(1.2), line_cap: LineCap::Round, line_join: LineJoin::Round, ..Default::default() };
        target.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(name: &str) -> (Home, std::path::PathBuf) {
        let dir = crate::pins::scratch(name);
        let store = Store::load(&dir.join("home.txt"));
        (Home::new(store, Date::new(2026, 12, 28), "Ada".into(), 0, 1.0), dir)
    }

    fn build(home: &mut Home) {
        let now = Now { date: Date::new(2026, 12, 28), minutes: 989 };
        home.build(&World { now, player: None, timer: None, ticks: 0, accent: [0.5, 0.5, 1.0], clock_width: 150.0 });
    }

    #[test]
    fn keyboard_alone_adds_checks_and_leaves() {
        let (mut home, dir) = home("home-keys");
        build(&mut home);
        for _ in 0..20 {
            home.key(Key::Tab, false);
            if home.focus == Some(Id::TodoField) {
                break;
            }
        }
        assert_eq!(home.focus, Some(Id::TodoField));
        home.key(Key::Text("llamar a mamá"), false);
        home.key(Key::Enter, false);
        build(&mut home);
        home.key(Key::Tab, true);
        assert_eq!(home.focus, Some(Id::DropTodo(0)));
        home.key(Key::Tab, true);
        assert_eq!(home.focus, Some(Id::Check(0)));
        home.key(Key::Enter, false);
        assert_eq!(home.store.data.todos, [Todo { done: true, text: "llamar a mamá".into() }]);
        home.focus = Some(Id::EventField);
        home.key(Key::Text("lunch 13:00"), false);
        home.key(Key::Enter, false);
        assert_eq!(home.store.data.events, [Event { day: Date::new(2026, 12, 28), at: Some(780), title: "lunch".into() }]);
        assert_eq!(Store::load(&dir.join("home.txt")).data, home.store.data);
        assert_eq!(home.key(Key::Escape, false), None, "out of the field first");
        assert_eq!(home.key(Key::Escape, false), Some(Effect::Close));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_calendar_moves_by_week_or_month_and_arrows() {
        let (mut home, dir) = home("home-calendar");
        home.act(Id::Forward);
        assert_eq!(home.selected, Date::new(2027, 1, 4));
        home.act(Id::Month);
        home.act(Id::Back);
        assert_eq!(home.selected, Date::new(2026, 12, 4));
        home.focus = Some(Id::Day(home.selected));
        home.key(Key::Down, false);
        assert_eq!((home.selected, home.focus), (Date::new(2026, 12, 11), Some(Id::Day(Date::new(2026, 12, 11)))));
        build(&mut home);
        // Six weeks, Monday 30 November to Sunday 10 January.
        assert_eq!(home.elements.iter().filter(|e| matches!(e.id, Some(Id::Day(_)))).count(), 42);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn entry(day: Date, n: u32) -> Event {
        Event { day, at: Some(n * 60), title: format!("e{n}") }
    }

    #[test]
    fn days_and_months_never_change_the_height() {
        let (mut home, dir) = home("home-height");
        let days = [Date::new(2026, 12, 28), Date::new(2026, 12, 29), Date::new(2026, 12, 30), Date::new(2026, 12, 31)];
        for (day, count) in days.iter().zip([0, 1, 3, 10]) {
            home.store.data.events.extend((0..count).map(|n| entry(*day, n)));
        }
        // February 2027 takes four weeks, December 2026 five, August 2026 six.
        let months = [Date::new(2027, 2, 1), Date::new(2026, 12, 1), Date::new(2026, 8, 1)];
        for expanded in [false, true] {
            home.expanded = expanded;
            let mut heights = Vec::new();
            let mut fields = Vec::new();
            for day in days.iter().chain(&months) {
                home.selected = *day;
                build(&mut home);
                heights.push(home.height);
                fields.push(home.elements.iter().find(|e| e.id == Some(Id::Forward)).unwrap().rect);
            }
            assert!(heights.windows(2).all(|h| h[0] == h[1]), "{expanded}: {heights:?}");
            assert!(fields.windows(2).all(|f| f[0] == f[1]), "{expanded}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn more_entries_than_fit_scroll_by_wheel_and_focus() {
        let (mut home, dir) = home("home-scroll");
        let today = Date::new(2026, 12, 28);
        home.store.data.events.extend((0..10).map(|n| entry(today, n)));
        build(&mut home);
        let visible = |home: &Home| (0..10).filter(|&i| home.elements.iter().any(|e| e.id == Some(Id::DropEvent(i)) && e.rect[2] > 0.0)).collect::<Vec<_>>();
        assert_eq!(visible(&home), [0, 1, 2]);
        let [x, y, ..] = home.entries;
        assert_eq!(home.wheel(x + 5.0, y + 5.0, 30.0), Some(true));
        build(&mut home);
        assert_eq!(visible(&home), [2, 3, 4]);
        assert_eq!(home.wheel(x + 5.0, y - 5.0, 30.0), None);
        home.focus = Some(Id::DropEvent(7));
        home.tab(false);
        build(&mut home);
        assert_eq!(visible(&home), [6, 7, 8]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_delete_can_be_taken_back_into_its_place() {
        let (mut home, dir) = home("home-undo");
        let todo = |s: &str| Todo { done: false, text: s.into() };
        home.store.data.todos = ["a", "b", "c", "d"].map(todo).to_vec();
        home.store.data.events = (0..3).map(|n| entry(Date::new(2026, 12, 28), n)).collect();
        let all = home.store.data.todos.clone();
        build(&mut home);
        let height = home.height;
        home.act(Id::DropTodo(1));
        home.act(Id::DropTodo(1));
        home.act(Id::DropEvent(1));
        build(&mut home);
        assert_eq!(home.height, height, "the rows stay");
        assert_eq!(home.rows(None), [Row::Item(0), Row::Gone(1), Row::Gone(2), Row::Item(1)]);
        assert_eq!(Store::load(&dir.join("home.txt")).data.todos, [todo("a"), todo("d")], "saved at once");
        // Something added meanwhile goes last.
        home.todo.insert("e");
        home.submit(Id::TodoField);
        home.undo(2);
        home.undo(1);
        home.undo(3);
        assert_eq!(home.store.data.todos, [all, vec![todo("e")]].concat());
        assert_eq!(home.store.data.events, (0..3).map(|n| entry(Date::new(2026, 12, 28), n)).collect::<Vec<_>>());
        assert_eq!(Store::load(&dir.join("home.txt")).data, home.store.data);
        // After five seconds the row closes and there is nothing left to take back.
        home.act(Id::DropTodo(0));
        home.act(Id::DropTodo(2));
        assert!(!home.expire(Instant::now()));
        assert!(home.expire(Instant::now() + UNDO));
        assert_eq!((home.rows(None).len(), home.expiry()), (3, None));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn presses_are_ignored_only_on_what_moved_under_a_still_pointer() {
        let now = Instant::now();
        let at = (10.0, 10.0);
        let mut guard = Guard::default();
        assert!(!guard.blocks(at, now));
        guard.shifted(at, Some(1), Some(1), now);
        assert!(!guard.blocks(at, now), "nothing moved");
        guard.shifted(at, Some(1), None, now);
        assert!(!guard.blocks(at, now), "nothing to press");
        guard.shifted(at, Some(1), Some(2), now);
        assert!(guard.blocks((12.0, 11.0), now));
        assert!(!guard.blocks((16.0, 10.0), now), "the pointer moved");
        assert!(!guard.blocks(at, now), "and stays free");
        guard.shifted(at, None, Some(2), now);
        assert!(!guard.blocks(at, now + Duration::from_millis(400)));
    }
}

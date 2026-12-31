//! One notification as a card, for its popup and for the list. No Wayland, and no glass: that is
//! the caller's.
use crate::pills::clock;
use crate::panels::edit::Field;
use crate::notify::notices::{Notice, Progress};
use crate::panels::panel::MENU_ZOOM;
use crate::panels::preview::ellipsize;
use crate::panels::quick::INK;
use crate::paint::text::{Font, wrap};
use crate::paint::ui::{self, Align, El, Icon, Label, TextBox, label, white};

/// Of a popup, at zoom 1.
pub const WIDTH: f32 = 384.0;
/// Of a card's corners, at zoom 1, for the glass behind it.
pub const RADIUS: f32 = 18.0;

// The sizes of the design, at zoom 1.
const PAD: f32 = 15.0;
const FOOT: f32 = 14.0;
const ICON: f32 = 40.0;
/// Where the text starts.
const TEXT: f32 = 66.0;
const TITLE: f32 = ui::TEXT / MENU_ZOOM;
const BODY: f32 = TITLE;
const SMALL: f32 = ui::SMALL / MENU_ZOOM;
const LINE: f32 = 19.0;
/// Above a picture, a progress bar or the buttons.
const GAP: f32 = 13.0;
const URGENT: [f32; 4] = [1.0, 0.42, 0.42, 0.8];
const CLOSE: f32 = 26.0;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Part {
    Card,
    Close,
    /// The button that opens the reply field.
    Reply,
    /// The button at this place in the notice's.
    Button(usize),
    Field,
    Send,
    Pause,
    Cancel,
}

/// What the card shows besides the notice.
pub struct Shown<'a> {
    /// Logical pixels, the zoom applied.
    pub width: f32,
    pub zoom: f32,
    /// Unix seconds.
    pub now: i64,
    /// Others stacked below.
    pub more: usize,
    /// The reply being typed.
    pub reply: Option<&'a Field>,
    pub hovered: bool,
    /// Regular and bold.
    pub fonts: &'a (Font, Font),
    pub accent: [f32; 3],
}

/// How long ago, or the time of day past an hour: the list has headings for the days.
pub fn ago(at: i64, now: i64) -> String {
    match now - at {
        ..60 => "now".into(),
        s @ ..3600 => format!("{} min", s / 60),
        _ => {
            let minutes = clock::local(at).minutes;
            format!("{:02}:{:02}", minutes / 60, minutes % 60)
        }
    }
}

/// Words in a row whose middle is at `middle`.
fn words(x: f32, middle: f32, w: f32, label: Option<Label>) -> El<Part> {
    El { rect: [x, middle - 10.0, w, 20.0], label, ..Default::default() }
}

fn button(rect: [f32; 4], radius: f32, id: Part, fill: [f32; 4]) -> El<Part> {
    El { rect, radius, fill: Some(fill), id: Some(id), ..Default::default() }
}

/// The card's elements from (0, 0), and its height. The first is the card itself, for the caller
/// to fill if it has no glass of its own; the close button sticks out above and to the right.
pub fn lay_out(notice: &Notice, shown: &Shown) -> (Vec<El<Part>>, f32) {
    // Everything is placed at zoom 1 and grown at the end.
    let z = shown.zoom;
    let width = shown.width / z;
    let inner = width - 2.0 * PAD;
    let (regular, bold) = shown.fonts;
    let [r, g, b] = shown.accent;
    let accent = [r, g, b, 1.0];

    let mut out = vec![El { radius: RADIUS, ring: notice.urgent.then_some(URGENT), id: Some(Part::Card), ..Default::default() }];
    out.push(face(notice));

    // With nothing under it the title is level with the middle of the icon.
    let room = width - PAD - TEXT;
    let lines = wrap(&notice.body, room, 2, |text, strong| if strong { bold } else { regular }.width(text, BODY));
    let middle = if lines.is_empty() { PAD + ICON / 2.0 } else { PAD + 10.0 };
    let time = ago(notice.at, shown.now);
    let timed = regular.width(&time, SMALL) + 1.0;
    let rest = if shown.more > 0 { format!(" and {} more", shown.more) } else { String::new() };
    let title = ellipsize(bold, &notice.title, TITLE, room - timed - 8.0 - bold.width(&rest, TITLE)) + &rest;
    out.push(words(TEXT, middle, room - timed - 7.0, label(title, TITLE, true, Align::Left, white(0.97))));
    // A smaller size a point lower stands on the same line.
    out.push(words(width - PAD - timed, middle + 1.0, timed, label(time, SMALL, false, Align::Right, white(0.5))));
    let mut bottom = PAD + ICON;
    for (i, line) in lines.into_iter().enumerate() {
        let middle = PAD + 32.0 + LINE * i as f32;
        for (text, strong, x) in line {
            // Some room to spare, or rounding at another size could end it in an ellipsis.
            let w = if strong { bold } else { regular }.width(&text, BODY) + 2.0;
            out.push(words(TEXT + x, middle, w, label(text, BODY, strong, Align::Left, white(0.76))));
        }
        bottom = bottom.max(middle + 8.0);
    }

    let text_bottom = bottom;
    if let Some(picture) = &notice.picture {
        let height = (inner * picture.height() as f32 / picture.width() as f32).min(180.0);
        out.push(El { rect: [PAD, bottom + GAP, inner, height], radius: 10.0, image: Some(picture.clone()), cover: true, ..Default::default() });
        bottom += GAP + height;
    }
    if let Some(progress) = &notice.progress {
        bar(&mut out, progress, shown, [PAD, bottom + GAP, inner, 16.0], accent);
        bottom += GAP + 16.0;
    }
    if let Some((reply, value)) = notice.reply.as_ref().zip(shown.reply) {
        let [x, y, w, h] = [PAD, bottom + GAP, inner, 40.0];
        out.push(El { rect: [x, y, w, h], radius: 10.0, fill: Some(white(0.07)), ring: Some(accent), ..Default::default() });
        let typed = TextBox { value: value.clone(), placeholder: reply.placeholder.clone().into(), icon: None, size: BODY * z, mask: false };
        out.push(El { rect: [x, y, w - 40.0, h], radius: 10.0, id: Some(Part::Field), field: Some(typed), skip: true, ..Default::default() });
        let send = [x + w - 36.0, y + 4.0, 32.0, 32.0];
        out.push(El { icon: Some((Icon::Send, 14.0, INK)), ..button(send, 8.0, Part::Send, accent) });
        bottom += GAP + h;
    } else {
        let reply = notice.reply.iter().map(|r| (Part::Reply, &r.label));
        let buttons: Vec<_> = reply.chain(notice.buttons.iter().enumerate().map(|(i, b)| (Part::Button(i), &b.1))).take(2).collect();
        if !buttons.is_empty() {
            let w = (inner - 8.0 * (buttons.len() - 1) as f32) / buttons.len() as f32;
            for (i, (id, name)) in buttons.iter().enumerate() {
                let (fill, ink) = if i == 0 { (accent, INK) } else { (white(0.13), white(0.95)) };
                let name = ellipsize(bold, name, BODY, w - 16.0);
                let rect = [PAD + (w + 8.0) * i as f32, bottom + GAP, w, 34.0];
                out.push(El { label: label(name, BODY, true, Align::Centre, ink), ..button(rect, 10.0, *id, fill) });
            }
            bottom += GAP + 34.0;
        }
    }
    let height = if bottom > text_bottom { bottom + FOOT } else { (PAD + ICON + PAD).max(bottom + FOOT) };
    out[0].rect = [0.0, 0.0, width, height];

    // Last, to be hit before what it lies over.
    if shown.hovered {
        let rect = [width - CLOSE / 2.0, -CLOSE / 2.0, CLOSE, CLOSE];
        out.push(El { ring: Some(white(0.25)), icon: Some((Icon::Cross, 10.0, white(0.95))), ..button(rect, CLOSE / 2.0, Part::Close, [0.11, 0.11, 0.16, 0.95]) });
    }
    for el in &mut out {
        grow(el, z);
    }
    (out, height * z)
}

/// The app's icon, or a plain square with its first letter.
fn face(notice: &Notice) -> El<Part> {
    let rect = [PAD, PAD, ICON, ICON];
    let plate = El { rect, radius: 10.0, ..Default::default() };
    if let Some(icon) = &notice.icon {
        return El { image: Some(icon.clone()), cover: true, ..plate };
    }
    let plate = El { fill: Some(white(0.13)), ..plate };
    match notice.app.chars().find(|c| c.is_alphanumeric()) {
        Some(first) => El { label: label(first.to_uppercase().to_string(), 17.0, true, Align::Centre, white(0.9)), ..plate },
        None => El { icon: Some((Icon::Info, 18.0, white(0.9))), ..plate },
    }
}

/// The bar of a job in the row `rect`: how far it is, and under the pointer what can be done.
fn bar(out: &mut Vec<El<Part>>, progress: &Progress, shown: &Shown, [x, y, w, h]: [f32; 4], accent: [f32; 4]) {
    let middle = y + h / 2.0;
    let mut right = x + w;
    let mut controls = Vec::new();
    if shown.hovered {
        let pause = if progress.paused { Icon::Play } else { Icon::Pause };
        for (can, id, icon) in [(progress.can_cancel, Part::Cancel, Icon::Cross), (progress.can_pause, Part::Pause, pause)] {
            if can {
                right -= 22.0;
                let rect = [right, middle - 11.0, 22.0, 22.0];
                controls.push(El { icon: Some((icon, 9.0, white(0.95))), ..button(rect, 11.0, id, white(0.13)) });
                right -= 4.0;
            }
        }
        if !controls.is_empty() {
            right -= 4.0;
        }
    }
    let state = if progress.paused { Some("Paused".into()) } else { progress.percent.map(|p| format!("{p}%")) };
    if let Some(state) = state {
        let wide = shown.fonts.1.width(&state, SMALL) + 1.0;
        right -= wide;
        out.push(words(right, middle, wide, label(state, SMALL, true, Align::Right, white(0.85))));
        right -= 12.0;
    }
    let track = [x, middle - 3.0, right - x, 6.0];
    out.push(El { rect: track, radius: 3.0, fill: Some(white(0.2)), ..Default::default() });
    if let Some(done) = progress.percent.filter(|&p| p > 0) {
        let done = (track[2] * f32::from(done.min(100)) / 100.0).max(6.0);
        out.push(El { rect: [x, track[1], done, 6.0], radius: 3.0, fill: Some(accent), ..Default::default() });
    }
    out.extend(controls);
}

fn grow(el: &mut El<Part>, z: f32) {
    el.rect = el.rect.map(|v| v * z);
    el.radius *= z;
    if let Some(label) = &mut el.label {
        label.size *= z;
    }
    if let Some((_, size, _)) = &mut el.icon {
        *size *= z;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paint::draw::{self, Look, Panel};
    use crate::notify::notices::{Leave, Reply};
    use crate::paint::ui::{Brush, hit, paint};
    use resvg::tiny_skia::{Color, Pixmap, PixmapPaint, Transform};
    use std::sync::Arc;

    const NOW: i64 = 1_800_000_000;

    fn fonts() -> (Font, Font) {
        (Font::load("sans").unwrap(), Font::load("sans:semibold").unwrap())
    }

    fn notice(title: &str, body: &str) -> Notice {
        Notice {
            id: 1,
            serial: 1,
            group: "chat".into(),
            app: "Chat".into(),
            title: title.into(),
            body: if body.is_empty() { Vec::new() } else { vec![(body.into(), false)] },
            icon: None,
            picture: None,
            urgent: false,
            buttons: Vec::new(),
            opens: true,
            reply: None,
            progress: None,
            at: NOW,
            leave: Leave::Default,
            transient: false,
            popup: true,
            missed: false,
        }
    }

    fn buttons(names: &[&str]) -> Vec<(String, String)> {
        names.iter().map(|n| (n.to_string(), n.to_string())).collect()
    }

    fn job(percent: Option<u8>) -> Option<Progress> {
        Some(Progress { percent, paused: false, can_pause: true, can_cancel: true })
    }

    fn square(side: u32, color: [u8; 3]) -> Arc<Pixmap> {
        let mut out = Pixmap::new(side, side).unwrap();
        out.fill(Color::from_rgba8(color[0], color[1], color[2], 255));
        Arc::new(out)
    }

    fn shown(fonts: &(Font, Font)) -> Shown<'_> {
        Shown { width: WIDTH, zoom: 1.0, now: NOW, more: 0, reply: None, hovered: false, fonts, accent: [0.49, 0.36, 0.93] }
    }

    fn ids(out: &[El<Part>]) -> Vec<Part> {
        out.iter().filter_map(|el| el.id).collect()
    }

    fn texts(out: &[El<Part>]) -> Vec<&str> {
        out.iter().filter_map(|el| el.label.as_ref()).map(|l| l.text.as_str()).collect()
    }

    #[test]
    fn heights_are_those_of_the_design() {
        let fonts = fonts();
        let tall = |notice: &Notice, shown: &Shown| lay_out(notice, shown).1;
        let plain = shown(&fonts);
        assert_eq!(tall(&notice("Title", ""), &plain), 70.0);
        assert_eq!(tall(&notice("Title", "one line"), &plain), 70.0);
        let two = notice("Title", "one\ntwo");
        assert_eq!(tall(&two, &plain), 88.0);
        let mut message = two.clone();
        message.buttons = buttons(&["Mark as read"]);
        message.reply = Some(Reply { label: "Reply".into(), placeholder: "Type".into() });
        assert_eq!(tall(&message, &plain), 135.0);
        let typed = Field::default();
        assert_eq!(tall(&message, &Shown { reply: Some(&typed), ..shown(&fonts) }), 141.0);
        let mut copy = notice("Copying", "one line");
        copy.progress = job(Some(64));
        assert_eq!(tall(&copy, &plain), 98.0);
        assert_eq!(tall(&copy, &Shown { hovered: true, ..shown(&fonts) }), 98.0);
        let mut picture = notice("Saved", "one line");
        picture.picture = Some(square(400, [0, 0, 0]));
        assert_eq!(tall(&picture, &plain), 262.0);
        assert_eq!(tall(&picture, &Shown { width: WIDTH * 2.0, zoom: 2.0, ..shown(&fonts) }), 524.0);
    }

    #[test]
    fn two_buttons_at_most_and_the_reply_first() {
        let fonts = fonts();
        let mut n = notice("Title", "");
        n.buttons = buttons(&["a", "b", "c"]);
        let (out, _) = lay_out(&n, &shown(&fonts));
        assert_eq!(ids(&out), [Part::Card, Part::Button(0), Part::Button(1)]);
        n.reply = Some(Reply { label: "Reply".into(), placeholder: String::new() });
        let (out, _) = lay_out(&n, &shown(&fonts));
        assert_eq!(ids(&out), [Part::Card, Part::Reply, Part::Button(0)]);
        n.reply = None;
        n.buttons = buttons(&["Open folder"]);
        let (out, _) = lay_out(&n, &shown(&fonts));
        assert_eq!(out.iter().find(|el| el.id == Some(Part::Button(0))).unwrap().rect[2], WIDTH - 30.0);
    }

    #[test]
    fn the_pointer_finds_each_part_and_the_close_button_first() {
        let fonts = fonts();
        let mut n = notice("Copying", "files");
        n.progress = job(Some(10));
        let found = |out: &[El<Part>], id: Part| {
            let [x, y, w, h] = out.iter().find(|el| el.id == Some(id)).unwrap().rect;
            hit(out, x + w / 2.0, y + h / 2.0).map(|h| h.0)
        };
        let (out, _) = lay_out(&n, &shown(&fonts));
        assert_eq!(ids(&out), [Part::Card]);
        let (out, _) = lay_out(&n, &Shown { hovered: true, ..shown(&fonts) });
        for id in [Part::Card, Part::Pause, Part::Cancel, Part::Close] {
            assert_eq!(found(&out, id), Some(id));
        }
        assert_eq!(hit(&out, WIDTH - 2.0, 2.0).map(|h| h.0), Some(Part::Close));
        n.progress = None;
        n.reply = Some(Reply { label: "Reply".into(), placeholder: "Type".into() });
        let typed = Field::default();
        let (out, _) = lay_out(&n, &Shown { reply: Some(&typed), ..shown(&fonts) });
        for id in [Part::Field, Part::Send] {
            assert_eq!(found(&out, id), Some(id));
        }
    }

    #[test]
    fn a_stack_cuts_the_name_and_never_the_count() {
        let fonts = fonts();
        let title = |name: &str| {
            let (out, _) = lay_out(&notice(name, "hi"), &Shown { more: 2, ..shown(&fonts) });
            texts(&out)[1].to_string()
        };
        assert_eq!(title("Laura Vega"), "Laura Vega and 2 more");
        let long = title(&"Laura Vega ".repeat(20));
        assert!(long.ends_with("… and 2 more"), "{long}");
        let room = WIDTH - PAD - TEXT - fonts.0.width("now", SMALL) - 8.0;
        assert!(fonts.1.width(&long, TITLE) <= room);
    }

    #[test]
    fn a_job_says_how_far_it_is() {
        let fonts = fonts();
        let said = |progress| {
            let mut n = notice("Copying", "");
            n.progress = progress;
            let (out, _) = lay_out(&n, &shown(&fonts));
            texts(&out).last().map(|t| t.to_string()).unwrap()
        };
        assert_eq!(said(job(Some(64))), "64%");
        assert_eq!(said(job(None)), "now", "a bare track");
        assert_eq!(said(job(Some(3)).map(|p| Progress { paused: true, ..p })), "Paused");
    }

    #[test]
    fn ago_counts_minutes_and_then_gives_the_time() {
        assert_eq!(ago(NOW, NOW), "now");
        assert_eq!(ago(NOW + 30, NOW), "now");
        assert_eq!(ago(NOW - 59, NOW), "now");
        assert_eq!(ago(NOW - 60, NOW), "1 min");
        assert_eq!(ago(NOW - 3599, NOW), "59 min");
        let minutes = clock::local(NOW - 3600).minutes;
        assert_eq!(ago(NOW - 3600, NOW), format!("{:02}:{:02}", minutes / 60, minutes % 60));
    }

    #[test]
    #[ignore = "writes a sheet of cards to look at; run with SHEET=path"]
    fn sheet() {
        let Ok(path) = std::env::var("SHEET") else { return };
        let fonts = fonts();
        let typed = {
            let mut field = Field::default();
            field.insert("Yes, on my way");
            field
        };
        let mut message = notice("Laura Vega", "Are we still on for lunch? I booked the table by the window for 13:30.");
        message.icon = Some(square(80, [61, 150, 250]));
        message.buttons = buttons(&["Mark as read"]);
        message.reply = Some(Reply { label: "Reply".into(), placeholder: "Type a message".into() });
        let mut copy = notice("Copying 128 files", "Photos 2026 to External drive. 2 minutes left.");
        copy.icon = Some(square(80, [247, 165, 50]));
        copy.progress = job(Some(64));
        copy.at = NOW - 60;
        let mut paused = copy.clone();
        paused.progress = job(Some(64)).map(|p| Progress { paused: true, ..p });
        let mut unknown = copy.clone();
        unknown.progress = job(None);
        let mut review = notice("Design review", "Starts in 10 minutes. Meeting room 2.");
        review.icon = Some(square(80, [46, 196, 140]));
        review.at = NOW - 120;
        let mut urgent = notice("Battery at 5%", "Plug in now or the laptop will go to sleep.");
        urgent.icon = Some(square(80, [240, 90, 90]));
        urgent.urgent = true;
        let mut picture = notice("Screenshot saved", "In Pictures/Screenshots.");
        picture.icon = Some(square(80, [130, 100, 240]));
        let mut wide = Pixmap::new(640, 360).unwrap();
        wide.fill(Color::from_rgba8(46, 140, 140, 255));
        draw::fill(&mut wide.as_mut(), [430.0, 60.0, 90.0, 90.0], 45.0, [1.0, 0.9, 0.7, 1.0]);
        picture.picture = Some(Arc::new(wide));
        let mut done = notice("128 files copied", "Photos 2026 is on External drive.");
        done.icon = copy.icon.clone();
        done.buttons = buttons(&["Open folder"]);
        let mut bare = notice("Backup finished", "");
        bare.at = NOW - 7200;
        let mut long = notice(&"A very long title that goes on and on ".repeat(3), "");
        long.body = vec![("Bold words".into(), true), (" then plain ones 🙂 and then a_very_long_word_without_any_space_in_it_to_cut ".repeat(20), false)];
        long.buttons = buttons(&["A button with far too many words to fit", "No"]);

        let plain = || shown(&fonts);
        let hovered = || Shown { hovered: true, ..shown(&fonts) };
        let replying = || Shown { reply: Some(&typed), ..shown(&fonts) };
        let columns = [
            vec![(&message, plain()), (&copy, plain()), (&review, plain()), (&message, hovered()), (&copy, hovered())],
            vec![(&message, replying()), (&review, Shown { more: 2, ..plain() }), (&urgent, plain()), (&picture, plain()), (&paused, hovered())],
            vec![(&done, plain()), (&bare, plain()), (&long, Shown { more: 12, ..plain() }), (&unknown, plain())],
        ];

        let scale = 2;
        let s = scale as f32;
        let look = Look { top: [0.11, 0.11, 0.2], bottom: [0.08, 0.07, 0.13], opacity: 0.85, border: 1.0, shadow: 1.0, gloss: 1.0, blur: true };
        let mut out = Pixmap::new(1320 * scale, 860 * scale).unwrap();
        out.fill(Color::from_rgba8(92, 60, 130, 255));
        for (column, cards) in columns.into_iter().enumerate() {
            let x = 30.0 + 432.0 * column as f32;
            let mut y = 30.0;
            for (notice, shown) in cards {
                let (elements, height) = lay_out(notice, &shown);
                let reach = 34.0;
                let size = ((WIDTH + 2.0 * reach) as i32, (height + 2.0 * reach) as i32);
                let panel = Panel { size, rect: [reach, reach, WIDTH, height], radius: RADIUS, reach, drop: 6.0, zoom: 1.0 };
                let glass = panel.paint(&look, scale).unwrap();
                out.draw_pixmap(((x - reach) * s) as i32, ((y - reach) * s) as i32, glass.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
                // Room around for the close button.
                let elements: Vec<_> = elements.into_iter().map(|el| el.moved(13.0, 13.0)).collect();
                let hover = shown.hovered.then_some(Part::Close);
                let brush = Brush { regular: &fonts.0, bold: &fonts.1, accent: shown.accent, zoom: 1.0, scale, hover, focus: shown.reply.map(|_| Part::Field) };
                let card = paint(&elements, (WIDTH + 26.0, height + 26.0), &brush).unwrap();
                out.draw_pixmap(((x - 13.0) * s) as i32, ((y - 13.0) * s) as i32, card.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
                y += height + 24.0;
            }
        }
        out.save_png(path).unwrap();
    }
}

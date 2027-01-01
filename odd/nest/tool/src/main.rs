//! `nest-tool shot out.png` or `nest-tool click x y` (global logical pixels), inside the nest.
use dbus::arg::PropMap;
use resvg::tiny_skia::{IntSize, Pixmap};
use std::io::Read;
use std::time::Duration;
use wayland_client::{Connection, Dispatch, QueueHandle, globals::{GlobalListContents, registry_queue_init}, protocol::wl_registry};
use wayland_protocols_plasma::fake_input::client::org_kde_kwin_fake_input::OrgKdeKwinFakeInput as Fake;

struct S;
impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for S {
    fn event(_: &mut S, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<S>) {}
}
impl Dispatch<Fake, ()> for S {
    fn event(_: &mut S, _: &Fake, _: <Fake as wayland_client::Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<S>) {}
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args[0] == "shot" {
        let bus = dbus::blocking::Connection::new_session()?;
        let kwin = bus.with_proxy("org.kde.KWin", "/org/kde/KWin/ScreenShot2", Duration::from_secs(10));
        let (read, write) = rustix::pipe::pipe()?;
        let reader = std::thread::spawn(move || {
            let mut bytes = Vec::new();
            std::fs::File::from(read).read_to_end(&mut bytes).map(|_| bytes)
        });
        let (r,): (PropMap,) = kwin.method_call("org.kde.KWin.ScreenShot2", "CaptureWorkspace", (PropMap::new(), write))?;
        let n = |k: &str| r.get(k).and_then(|v| v.0.as_u64()).ok_or("missing") .map(|v| v as usize);
        let (w, h, stride) = (n("width")?, n("height")?, n("stride")?);
        // Formats from 16 are RGBA, the lower ones BGRA.
        let rgba = n("format")? >= 16;
        let bytes = reader.join().unwrap()?;
        let mut out = Vec::with_capacity(w * h * 4);
        for row in bytes.chunks(stride).take(h) {
            for p in row[..w * 4].chunks(4) {
                out.extend(if rgba { [p[0], p[1], p[2], 255] } else { [p[2], p[1], p[0], 255] });
            }
        }
        Pixmap::from_vec(out, IntSize::from_wh(w as u32, h as u32).ok_or("size")?).ok_or("pixmap")?.save_png(&args[1])?;
        println!("{w}x{h}");
    } else {
        let conn = Connection::connect_to_env()?;
        let (globals, mut queue) = registry_queue_init::<S>(&conn)?;
        let fake: Fake = globals.bind(&queue.handle(), 4..=4, ())?;
        fake.authenticate("nest".into(), "test".into());
        if args[0] == "key" {
            // evdev codes held down together, then let go
            let codes: Vec<u32> = args[1..].iter().map(|a| a.parse().unwrap()).collect();
            for c in &codes { fake.keyboard_key(*c, 1); }
            queue.roundtrip(&mut S)?;
            std::thread::sleep(Duration::from_millis(60));
            for c in codes.iter().rev() { fake.keyboard_key(*c, 0); }
            queue.roundtrip(&mut S)?;
            return Ok(());
        }
        let (x, y) = (args[1].parse()?, args[2].parse()?);
        // Keys after a scroll's amount are held from before the pointer arrives until it is done.
        let held: Vec<u32> = if args[0] == "scroll" { args[6..].iter().map(|a| a.parse().unwrap()).collect() } else { Vec::new() };
        for c in &held { fake.keyboard_key(*c, 1); }
        fake.pointer_motion_absolute(x, y);
        queue.roundtrip(&mut S)?;
        std::thread::sleep(Duration::from_millis(100));
        if args[0] == "scroll" {
            for _ in 0..args[4].parse::<u32>()? {
                fake.axis(0, args[5].parse()?);
                queue.roundtrip(&mut S)?;
                std::thread::sleep(Duration::from_millis(12));
            }
            for c in held.iter().rev() { fake.keyboard_key(*c, 0); }
        }
        if args[0] == "drag" {
            let (tx, ty): (f64, f64) = (args[3].parse()?, args[4].parse()?);
            fake.button(0x110, 1);
            for i in 1..=30 {
                let f = f64::from(i) / 30.0;
                fake.pointer_motion_absolute(x + (tx - x) * f, y + (ty - y) * f);
                queue.roundtrip(&mut S)?;
                std::thread::sleep(Duration::from_millis(15));
            }
            // Held there first, to see where it would land.
            std::thread::sleep(Duration::from_millis(args[5].parse()?));
            fake.button(0x110, 0);
            queue.roundtrip(&mut S)?;
            std::thread::sleep(Duration::from_millis(100));
            return Ok(());
        }
        if args[0] == "click" || args[0] == "rclick" {
            let button = if args[0] == "click" { 0x110 } else { 0x111 };
            fake.button(button, 1);
            queue.roundtrip(&mut S)?;
            std::thread::sleep(Duration::from_millis(60));
            fake.button(button, 0);
        }
        queue.roundtrip(&mut S)?;
        // The pointer goes away with this connection: stay for as long as asked.
        if let Some(ms) = args.get(3) { std::thread::sleep(Duration::from_millis(ms.parse()?)); }
        // `rclick x y ms x2 y2`: then pick there, as a menu does not outlive the pointer.
        if args[0] == "rclick" && args.len() > 5 {
            fake.pointer_motion_absolute(args[4].parse()?, args[5].parse()?);
            queue.roundtrip(&mut S)?;
            std::thread::sleep(Duration::from_millis(200));
            for state in [1, 0] {
                fake.button(0x110, state);
                queue.roundtrip(&mut S)?;
                std::thread::sleep(Duration::from_millis(60));
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    Ok(())
}

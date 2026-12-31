//! Pictures of windows from KWin's screenshot service, scaled down as they arrive. KWin only
//! answers programs whose installed .desktop file asks for this.
use dbus::arg::{PropMap, RefArg};
use resvg::tiny_skia::{IntSize, Pixmap};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::mpsc::Sender;
use std::time::Duration;

/// How KWin lays out the pixels it writes.
pub struct Raw {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    /// A `QImage::Format`.
    pub format: u32,
}

pub struct Shot {
    /// Which preview asked for it.
    pub generation: u64,
    pub uuid: String,
    /// Or the D-Bus error.
    pub picture: Result<Pixmap, String>,
}

/// Capture the windows one after another on a thread of their own, each scaled to fit `max`.
pub fn spawn(uuids: Vec<String>, max: (u32, u32), generation: u64, to: Sender<Shot>, wake: UnixStream) {
    std::thread::spawn(move || {
        for uuid in uuids {
            let picture = capture(&uuid, max);
            if to.send(Shot { generation, uuid, picture }).is_err() || (&wake).write_all(&[1]).is_err() {
                break;
            }
        }
    });
}

fn capture(uuid: &str, max: (u32, u32)) -> Result<Pixmap, String> {
    let fail = |e: &dyn std::fmt::Display| e.to_string();
    let named = |e: dbus::Error| format!("{}: {}", e.name().unwrap_or("?"), e.message().unwrap_or("?"));
    let connection = dbus::blocking::Connection::new_session().map_err(named)?;
    let kwin = connection.with_proxy("org.kde.KWin", "/org/kde/KWin/ScreenShot2", Duration::from_secs(3));
    let (read, write) = rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC).map_err(|e| fail(&e))?;
    // Our copy of the write end goes with the call, so the pipe ends when KWin is done.
    let (results,): (PropMap,) = kwin.method_call("org.kde.KWin.ScreenShot2", "CaptureWindow", (uuid, PropMap::new(), write)).map_err(named)?;
    let number = |key: &str| results.get(key).and_then(|v| v.0.as_u64()).and_then(|v| u32::try_from(v).ok()).ok_or_else(|| format!("no {key} in the reply"));
    if results.get("type").and_then(|v| v.0.as_str()) != Some("raw") {
        return Err("the reply is not a raw image".into());
    }
    let raw = Raw { width: number("width")?, height: number("height")?, stride: number("stride")?, format: number("format")? };
    thumbnail(std::fs::File::from(read), &raw, max)
}

/// Read an image row by row into an RGBA one that fits `max`, averaging the pixels each one covers.
/// Only one row and the result are ever in memory.
pub fn thumbnail(mut from: impl Read, raw: &Raw, max: (u32, u32)) -> Result<Pixmap, String> {
    let Raw { width, height, stride, format } = *raw;
    // These come from another process and decide how much is allocated.
    let sane = (1..=16384).contains(&width) && (1..=16384).contains(&height) && stride >= width * 4 && stride <= width * 4 + 4096;
    if !sane || max.0 == 0 || max.1 == 0 {
        return Err(format!("unusable image {width}x{height}, stride {stride}"));
    }
    // RGB32, ARGB32 and its premultiplied form are BGRA in memory; 16 to 18 are the RGBA ones.
    let (bgr, opaque, straight) = match format {
        4 => (true, true, false),
        5 => (true, false, true),
        6 => (true, false, false),
        16 => (false, true, false),
        17 => (false, false, true),
        18 => (false, false, false),
        _ => return Err(format!("unknown image format {format}")),
    };
    let k = (max.0 as f32 / width as f32).min(max.1 as f32 / height as f32).min(1.0);
    let (w, h) = (((width as f32 * k) as u32).max(1), ((height as f32 * k) as u32).max(1));
    let mut row = vec![0; stride as usize];
    let mut sums = vec![[0_u32; 5]; w as usize];
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..height {
        from.read_exact(&mut row).map_err(|e| format!("short image: {e}"))?;
        for (x, pixel) in row[..width as usize * 4].as_chunks::<4>().0.iter().enumerate() {
            let [mut r, g, mut b, mut a] = pixel.map(u32::from);
            if bgr {
                std::mem::swap(&mut r, &mut b);
            }
            if opaque {
                a = 255;
            }
            let [r, g, b] = if straight { [r, g, b].map(|c| c * a / 255) } else { [r, g, b] };
            let sum = &mut sums[x * w as usize / width as usize];
            for (total, v) in sum.iter_mut().zip([r, g, b, a, 1]) {
                *total += v;
            }
        }
        // The last source row of this output row.
        if (y + 1) * h / height != y * h / height {
            for sum in &mut sums {
                let [r, g, b, a, n] = std::mem::take(sum);
                let a = a / n.max(1);
                out.extend([r, g, b].map(|c| (c / n.max(1)).min(a) as u8));
                out.push(a as u8);
            }
        }
    }
    IntSize::from_wh(w, h).and_then(|size| Pixmap::from_vec(out, size)).ok_or_else(|| "bad thumbnail".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_down_and_converts_to_rgba() {
        // 4x2 BGRA with 4 bytes of padding per row: left half red, right half blue.
        let row = [[0, 0, 255, 255], [0, 0, 255, 255], [255, 0, 0, 255], [255, 0, 0, 255], [9; 4]].concat();
        let data = [row.clone(), row].concat();
        let raw = Raw { width: 4, height: 2, stride: 20, format: 6 };
        let out = thumbnail(&data[..], &raw, (2, 2)).unwrap();
        assert_eq!((out.width(), out.height()), (2, 1));
        assert_eq!(out.data(), [255, 0, 0, 255, 0, 0, 255, 255]);
        assert_eq!(thumbnail(&data[..], &raw, (100, 100)).unwrap().width(), 4, "never enlarged");
    }

    #[test]
    fn refuses_metadata_it_cannot_trust() {
        let raw = |width, height, stride, format| thumbnail(&[0_u8; 64][..], &Raw { width, height, stride, format }, (10, 10)).is_err();
        assert!(raw(0, 4, 16, 6));
        assert!(raw(100_000, 4, 400_000, 6));
        assert!(raw(4, 4, 8, 6), "stride shorter than a row");
        assert!(raw(4, 4, 1 << 30, 6));
        assert!(raw(4, 4, 16, 99));
        assert!(raw(4, 40, 16, 6), "short data");
    }
}

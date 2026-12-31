//! Who uses the camera: inotify says when a `/dev/video*` is opened or closed, `/proc` who holds
//! it. A camera is never opened here.

use crate::services::system::clean;
use rustix::fs::inotify;
use std::fs;
use std::mem::MaybeUninit;
use std::os::fd::OwnedFd;
use std::path::Path;

const DEV: &str = "/dev";

/// `video` and a number.
fn is_camera(name: &str) -> bool {
    name.strip_prefix("video").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

pub struct Watch {
    pub fd: OwnedFd,
}

impl Watch {
    pub fn new() -> Option<Watch> {
        let fd = inotify::init(inotify::CreateFlags::NONBLOCK | inotify::CreateFlags::CLOEXEC).ok()?;
        // For cameras that come and go; the permissions of a new one are set a moment later.
        let changes = inotify::WatchFlags::CREATE | inotify::WatchFlags::DELETE | inotify::WatchFlags::ATTRIB;
        inotify::add_watch(&fd, DEV, changes).ok()?;
        let watch = Watch { fd };
        for entry in fs::read_dir(DEV).into_iter().flatten().flatten() {
            if let Some(name) = entry.file_name().to_str().filter(|n| is_camera(n)) {
                watch.add(name);
            }
        }
        Some(watch)
    }

    fn add(&self, name: &str) {
        let uses = inotify::WatchFlags::OPEN | inotify::WatchFlags::CLOSE_WRITE | inotify::WatchFlags::CLOSE_NOWRITE;
        // One that is gone, or not ours to read yet.
        let _ = inotify::add_watch(&self.fd, Path::new(DEV).join(name), uses);
    }

    /// Take the events in: whether any of them is about a camera.
    pub fn read(&self) -> bool {
        let mut buffer = [MaybeUninit::uninit(); 4096];
        let mut events = inotify::Reader::new(&self.fd, &mut buffer);
        let mut ours = false;
        while let Ok(event) = events.next() {
            match event.file_name().map(|n| n.to_string_lossy()) {
                // Of a watched camera itself.
                None => ours = true,
                Some(name) if is_camera(&name) => {
                    self.add(&name);
                    ours = true;
                }
                Some(_) => {}
            }
        }
        ours
    }
}

/// The programs that hold a camera open, as far as `proc` lets us see. PipeWire holds it for
/// others, so it is named only as "an app", and only when nothing better is known.
pub fn holders(proc: &Path) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut relayed = false;
    for process in fs::read_dir(proc).into_iter().flatten().flatten() {
        if !process.file_name().to_str().is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit())) {
            continue;
        }
        let holds = fs::read_dir(process.path().join("fd")).into_iter().flatten().flatten().any(|fd| {
            fs::read_link(fd.path()).is_ok_and(|to| to.parent() == Some(Path::new(DEV)) && to.file_name().and_then(|n| n.to_str()).is_some_and(is_camera))
        });
        if !holds {
            continue;
        }
        let name = clean(&fs::read_to_string(process.path().join("comm")).unwrap_or_default(), 24);
        if name.is_empty() || name.starts_with("pipewire") || name == "wireplumber" {
            relayed = true;
        } else if !names.contains(&name) {
            names.push(name);
        }
    }
    names.sort();
    names.truncate(3);
    if names.is_empty() && relayed {
        names.push("an app".into());
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn holders_are_read_from_the_open_files() {
        let proc = crate::launcher::pins::scratch("camera");
        let process = |pid: &str, name: &str, open: &str| {
            let dir = proc.join(pid);
            fs::create_dir_all(dir.join("fd")).unwrap();
            fs::write(dir.join("comm"), format!("{name}\n")).unwrap();
            symlink(open, dir.join("fd/3")).unwrap();
        };
        process("1", "pipewire", "/dev/video0");
        process("2", "editor", "/dev/video-not");
        process("self", "other", "/dev/video0");
        fs::create_dir_all(proc.join("3")).unwrap();
        assert_eq!(holders(&proc), ["an app"]);
        process("4", "firefox", "/dev/video1");
        process("5", "firefox", "/dev/video0");
        assert_eq!(holders(&proc), ["firefox"]);
        fs::remove_dir_all(&proc).unwrap();
        assert!(holders(&proc).is_empty());
    }
}

# Clipboard history

Step 4 of `odd/next-session.md`, in place of Klipper.

## Specs

- S1: `src/clipboard.rs`, a thread "clipboard" with its own Wayland connection, bound to `ext_data_control_manager_v1` (wayland-protocols, staging). It keeps the last 25 things copied (the clipboard, not the middle-click selection), newest first, in memory only: never on disk, never in the log.
- S2: "Never store what password managers mark as secret." An offer with the type `x-kde-passwordManagerHint` is never read nor kept, whatever its value.
- S3: An entry keeps the contents of those of these types the app offers: `text/plain;charset=utf-8` (or `UTF8_STRING`, or `text/plain`), `text/html`, `text/uri-list`, `application/x-kde-cutselection`, `x-special/gnome-copied-files`; `image/png` only when there is no text. Text over 1 MiB or a picture over 16 MiB is not kept, and all entries together stay under 64 MiB, the oldest going first. Reading never blocks the thread, and an app that does not finish in 2 seconds is given up. Blank text is not kept. Copying the same thing again moves it to the top.
- S4: Meta+V (`Action::Clipboard`, "Clipboard history", in `shortcuts.rs`, so setup and System Settings handle it like the others) opens a glass panel on the active screen, bottom centre above the apps bar, where the volume capsule goes; again closes it. It does not go down a shell's pipe: it wakes the clipboard thread.
- S5: The panel: a head "Clipboard" with "Clear all"; a row per entry: up to two lines of text, or a file name (and "+N more"), or the picture's thumbnail with its size. Up and Down move, Enter or a click puts the entry on the clipboard, moves it to the top and closes; Delete or the row's close button, shown under the pointer, removes it; Escape, a click outside or losing the keyboard closes. Longer lists scroll, and the focused row stays in view. Empty: "Nothing copied yet". Look, glass, text sizes (`ui::HEAD`, `TEXT`, `SMALL`), icons, easing and accent as the other panels, and still when KDE animations are off.
- S6: When an entry is put on the clipboard the shell serves all its types plus a marker type of its own, by which it knows its own offer and does not read it. Writing to an app never blocks the thread.
- S7: When the app that holds the clipboard goes and it becomes empty, the shell offers the last entry again, unless the last thing copied was secret or not kept, or `org.kde.klipper` has an owner (Klipper does it then).
- S8: Removing the entry that the shell itself serves, or clearing all, also empties the clipboard if it is the shell's.

## Log

- L1: "4. Clipboard history on Meta+V, in place of Klipper. Never store what password managers mark as secret."
- Tested in the nest with `wl-copy`: text, files, a picture, a marked secret and a 1.5 MB text (both left out), 30 copies (25 kept), picking, Delete, the close button under the pointer, a click outside, Clear all, the last copy offered again when its app is killed and a secret one not. Opened through KGlobalAccel's `invokeShortcut`, not the key itself. Not tested: a screen unplugged while open, real password managers.

Risk: none

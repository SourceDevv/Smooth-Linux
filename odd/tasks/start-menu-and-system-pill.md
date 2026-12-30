# Start menu and system pill

Objective: a Start menu after Smooth, opened from a taskbar icon, and a third pill for the system, with a tray dropdown.
Branch: `main`. Delivery: commit and push after merging and checking (L8). Tests: `cargo test`, `cargo clippy --all-targets`.
Reference: Smooth 0.7 (GPL-3.0, as this project), https://github.com/fursonek/smooth: `crates/shell/src/views/start.rs`, `views/quick.rs`, `docs/images/dark.jpg`.

## Specs

- S1 "based on Smooth, make the Home/Windows menu. As close as possible". Same layout and sizes as Smooth's `start.rs`: a search field ("Search apps, files and the web"), "Pinned" (6 columns, tiles 92 high, icons 40), "Recent" (two columns), "All apps" with "A–Z", a footer with the avatar and name, settings, lock and power. Typing turns it into search: a list of results and a card for the chosen one, key hints below.
- S2 "Then add it as an extra icon to the taskbar". Smooth's four-dot icon, first in the bar. It magnifies and dips as the other icons do, cannot be dragged away or unpinned, and toggles the menu.
- S3 "Add a new pill where the system things are, it should have: Volume manager, WiFi Manager, Screen manager (Brightness, night light, etc.), Battery manager". Closed, it shows their state as icons and the battery's percentage. Open, it grows into quick settings after Smooth's `quick.rs`: wide tiles for Wi-Fi, Sound, Screen and Battery, each leading to a page of its own, brightness and volume sliders, and a footer.
  - Volume: level, mute, output device, microphone, level per app.
  - Wi-Fi: on/off, networks with strength and lock, connect (with a password when needed), disconnect, forget.
  - Screen: brightness of each display, night light on/off and its warmth, a way to the display settings.
  - Battery: percentage, state, time left, health, power profile.
- S4 "And a Arrow with a smooth dropdown (Similar to the time pill) Where the apps that run in the background are shown, same as Windows." An arrow on the system pill opens a flyout with the tray icons (StatusNotifierItem), with the same spring as the time pill. Left click activates, right click opens the app's own menu (dbusmenu), middle click is the secondary action.
- S5 The new pill is as independent as the others: Reorganize moves it, it can hide by itself, and it can share an edge and side with either or both of the others. Existing placements and settings keep working. (Follows from the earlier Reorganize feature.)
- S6 Everything that can block (D-Bus, `pactl`, file search) runs off the event loop. Wi-Fi passwords go over D-Bus only, never into arguments, logs or files of ours.
- S7 Existing behaviour is unchanged: time panel, previews, menus, dragging, auto-hide, overlay.

Out of scope, not asked for: Bluetooth and the other small tiles of Smooth, folders and dragging among Start's pins, the Meta key.

- **S8** (L14) "The new menus look good, but i feel them kind of big, Reduce a bit and smooth a bit more the overall UI of the new things." Start, quick settings and the tray flyout get smaller and their changes ease. The time panel is not one of "the new things" and keeps its size (assumption).
- **S9** (L14) System pill: "the content is big too and too compact, and i don't like the icons it's using. can you check out which icons is my cachyos using, and use those? also space it a bit more, and reduce overall size." The icons come from the icon theme set in KDE.
- **S10** (L14) "Now that i have both pills, time and system, i feel that the time pill also is big, reduce sizes."

## Tasks

- [x] T1 (S1, S3, S7) `ui.rs` shared by all panels; `panel.rs` holds one panel per kind, lifted from a pill or risen from a button. Delegated: parallel unit.
- [x] T2 (S3, S6) `system.rs`: worker for sound, Wi-Fi, displays, night light, battery. Delegated: parallel unit.
- [x] T3 (S4, S6) `tray.rs`: worker for tray items and their menus. Delegated: parallel unit.
- [x] T4 (S1, S6) `finder.rs`: apps, recent files, Start's pins, search, sums. Delegated: parallel unit.
- [x] T5 (S5, S7) third pill: placement, geometry, overlay, settings; the start icon in the bar (S2). Delegated, after T1 (same files).
- [x] T6 (S1, S2) `start.rs`: the Start panel. Delegated, after T1, T4, T5.
- [x] T7 (S3, S4) `quick.rs`: quick settings, its pages and the tray flyout. Delegated, after T1-T3, T5.
- [x] T8 (all) seam check in a nested KWin with stand-in system services, independent verification, README.
- [x] T9 (S9, S10) smaller side pills, icons of the KDE theme. Delegated: runs beside T10 with other files.
- [x] T10 (S8) smaller and smoother menus. Delegated: runs beside T9.

## Log

- L1 2026-12-29, the user: "Looking great!. Now, based on Smooth, make the Home/Windows menu. As close as possible, Then add it as an extra icon to the taskbar. Add a new pill where the system things are, it should have: Volume manager, WiFi Manager, Screen manager (Brightness, night light, etc.), Battery manager And a Arrow with a smooth dropdown (Similar to the time pill) Where the apps that run in the background are shown, same as Windows."
- L2 Mirror in Engram: pending. An earlier save was refused by the permission check in this session, so it was not tried again.
- L3 Decisions: a new pill defaults to the bottom right, as in Windows. All control of the system goes through worker threads that publish a state and wake the loop. Risk items: 2 (Wi-Fi credentials), 3 (shared code for all panels and placements), 4 (threads). An independent verifier runs at the end.
- L4 T4 accepted: `finder.rs`, `calc.rs` (107 tests, clippy clean). For T6: the display name comes from `panel.rs` `user_name`; a JPEG avatar needs a placeholder, as `icons::load` reads only PNG and SVG.
- L5 T3 accepted: `tray.rs` (96 tests, clippy clean). Changed in review: on KDE the pill never claims the watcher name, or a late kded would be locked out of it. Open: registering as a host with the real kded is untested; overlay icons are not drawn.
- L6 T3 and T4 are accepted in their working copies and not yet merged; T1 comes first.
- L7 T2 accepted: `system.rs` (96 tests, clippy clean; every command checked against stand-in services). Reviewed: passwords are redacted, wiped and sent over D-Bus only; a failed join deletes only the profile it created. Known limits: a saved network whose password changed has to be forgotten first; only the first Wi-Fi device; no write was run against the real services. Not merged yet.
- L8 2026-12-29, the user: "After merging, commit and push it". This authorizes committing and pushing once the parts are merged and checked. It replaces "uncommitted" in the header. Conventional commits, no AI attribution.
- L9 The earlier work (Reorganize and fixes) is commit b37367b, not pushed. T1 accepted: the time panel paints byte for byte as before. T1 to T4 merged into the tree: 125 tests pass. `start.rs` and `quick.rs` hold the entry points T5 calls and T6/T7 fill in, so the three run in parallel in copies of this tree and are merged against `backup/merged-base`.
- L10 T5 accepted and merged: third pill, placement of three pills, overlay, settings, start icon. `clockpill.rs` became `sidepill.rs`. Not seen live yet: the arrow turning while the tray is open, the face handed to quick settings, the wired, muted, off and charging icons, fractional scale, several screens. For T8.
- L11 T7 accepted and merged over T5: quick settings, its pages and the tray flyout (`quick.rs`, `flyout.rs`). 144 tests pass, clippy clean. For T8: the pill opening both panels, with the arrow turning and its face fading; the wheel over a slider and Left/Right on a focused one; a disabled menu row; the opening of the tray; the warmth after a drag, which the stand-in `kwriteconfig6` cannot show.
- L12 T6 accepted and merged: the Start menu (`start.rs`). 151 tests pass, clippy clean. A key press or scroll at zoom 1.5 takes 17 to 25 ms to paint, over a frame. For T8: opening it from the real icon, file search with an index, copying a sum, the clipboard keys, right click on a result, opening a recent file.
- L13 All parts are merged; README updated; a sum's card says "Copy". T8 handed to an independent verifier because the feature handles Wi-Fi passwords and deletes saved networks on request. Commit and push follow its findings (L8).
- L14 2026-12-29, the user: "The new menus look good, but i feel them kind of big, Reduce a bit and smooth a bit more the overall UI of the new things. The new pill it's fine but i feel the content is big too and too compact, and i don't like the icons it's using. can you check out which icons is my cachyos using, and use those? also space it a bit more, and reduce overall size. Now that i have both pills, time and system, i feel that the time pill also is big, reduce sizes." The theme inherits from breeze-dark; its status icons mix white and dark single colours, so they are tinted.
- L15 T8 done by an independent verifier: no crash, leak or protocol error; S1, S2, S4, S5, S6 pass, S3 and S7 partly. Findings: (1) the eye takes the focus from the password field and (3) disk work when Start opens: to T10. (2) open panels vanish when the system pill's width changes and (7) icon files of any size: to T9. (4) a broken byte in `chosen` lost all of it and (5) recent files outside the index were not found: fixed in `finder.rs`. (6) the password's copy inside the D-Bus message is not wiped: accepted, the library owns it. After T9 and T10 the fixes are checked again.
- L16 T9 accepted and merged: side pills at 0.8, status icons of the KDE theme, findings 2 and 7 fixed. The theme is read at start, as for app icons, so another theme needs a restart of the pill. Found on the way, older than this work: a compositor that was busy for a moment (EAGAIN on the socket) ended the pill; `sys.rs` now waits for it.
- L17 T10 accepted and merged: menus at zoom 0.72, Start at most 62 % of the screen, eased changes (`ease.rs`), findings 1 and 3 fixed. 167 tests pass, clippy clean. Seam check in the nested session with the merged build: every panel, search, tray, the eye with typing going on, a wrong password, six stalls in the middle of an animation, memory flat, 0 ticks idle. Open: some first frames of new search results take up to 19 ms; animations off only tested in unit tests.

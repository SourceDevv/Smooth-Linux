# Screens, icons, personalization and Bluetooth

Objective: the shell on every screen at a matching size, own icons, more looks to choose from, Bluetooth, centred tile arrows.
Branch: `feat/screens-icons-bluetooth`. Delivery: work-unit commits on the branch; push and merge are the user's. Tests: `cargo test`, `cargo clippy --all-targets`.

## Specs

- S1 "i'm in my OMEN monitor, the size of the shell looks too small compared to the laptop screen, which looks perfect". The shell takes the same share of every screen: zoom = short logical side / 888.76, which keeps the laptop (1920x1200, 344 mm wide) at the 1.35 it has now and gives 2560x1440 about 1.62. Clamped to 0.9..3.0, then `bar_size`, then the existing shrink-to-fit. Physical size no longer matters.
- S2 "When using both screens at the same time, the shell only shows in the main one, make it "reflect" in the second one too." Every output has the whole shell (bar, clock, system pill, panels). Plugging and unplugging a screen adds and removes its shell; the program ends only when the compositor goes or no shell can be made.
- S3 "make custom, minimalistic icons for the system tray pill, replacing the current theme on my pc, For references use MacOS style icons". Own drawings, in the manner of SF Symbols, not copies. The icon theme is no longer used for status icons. Icons of apps, in the bar and in the tray flyout, stay the apps' own.
- S4 "Add more personalization features to the pills like modifying background color, blur (if integrated in code, if native of kde don't change it), etc." Blur is KWin's (`ext-background-effect-v1`), so it is left alone. New: background colour (follow the system, presets, hue, saturation, brightness), accent colour, shadow, gloss.
- S5 "in the system tray panel, the arrows that open wifi, screen, volume, etc are not centered correctly".
- S6 "Also add Bluetooth button to it, with a custom, minimalistic icon too for the pill." A tile that switches Bluetooth, a page with the paired devices to connect and disconnect, a way to the Bluetooth settings; the icon in the closed pill. Pairing stays in System Settings (assumption).

## Tasks

- [x] T1 (S1, S2) one shell per output; size by share of the screen. Delegated: parallel unit. Commit 43125d6.
- [x] T2 (S3, S5, S6) icons, arrows, Bluetooth. Delegated: parallel unit. Commits d72dad8, 61d7ee5, 9a6451d, 8d2d371.
- [x] T3 (S4) personalization. Delegated: parallel unit. Commits 2c0bfce, 5369ee6.
- [x] T4 (all) merge, README, seam check in a nested KWin with two screens. Merges 217de96, 68b5b1c, then the README commit.

## Log

- L1 2026-12-30, the user: "I see two things now that i'm in my OMEN monitor, the size of the shell looks too small compared to the laptop screen, which looks perfect. When using both screens at the same time, the shell only shows in the main one, make it "reflect" in the second one too. Then make custom, minimalistic icons for the system tray pill, replacing the current theme on my pc, For references use MacOS style icons. Add more personalization features to the pills like modifying background color, blur (if integrated in code, if native of kde don't change it), etc. and finally, in the system tray panel, the arrows that open wifi, screen, volume, etc are not centered correctly. Also add Bluetooth button to it, with a custom, minimalistic icon too for the pill."
- L2 Design of T1: one thread per output, each with its own Wayland connection, queue and `Pill`; the main thread only follows the outputs. The alternative, one `Pill` holding N surfaces, would touch every handler and gain nothing a mirrored shell needs.
- L3 Evidence on merge 68b5b1c: `cargo test` 176 passed, 0 failed, 1 ignored; clippy without warnings; debug and release builds succeed. Nested KWin with two 2560x1440 outputs: whole shell on both, live colour change with a panel open, output off and on again, 0 CPU ticks in 5 s idle.
- L4 Not checked: real Bluetooth (switching, connecting, rfkill), a laptop-sized and a 1440p output side by side on the merged build, quick settings and previews live on two screens, a timer running out live.

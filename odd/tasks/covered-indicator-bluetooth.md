# Hide when covered, on-screen indicator, monitors, Bluetooth

Objective: pills that make way for windows, the shell's own volume and brightness indicator, a brightness slider per monitor, Bluetooth pairing and safer disconnecting.
Branch: `feat/covered-indicator-bluetooth`. Delivery: work-unit commits; the user asked for commit and push. Tests: `cargo test`, `cargo clippy --all-targets`.

## Specs

- S1 "when theres something behind the top pills, we cannot interact with it". Agreed: "Hide when covered". The pill stays while the space behind it is free, slides away while a window sits under its resting place, and comes back when the pointer rests briefly at the screen edge. "turn it on for both pills" (clock and system).
- S2 "Build the volume and brightness popup". Agreed: a glass indicator in place of KDE's. Plasma's is off through `plasmarc` `[OSD] Enabled=false`, written by setup; the shell shows its own only while that is off, so there are never two. It listens to the method calls to `org.kde.osdService`, which come whether or not Plasma shows its own.
- S3 "in the screen configs (if possible) have an extra section for more connected monitors, as the brightness only affects the laptop screen right now". A labelled slider per display on the main quick settings panel.
- S4 "polish bluetooth too". Agreed: ask before disconnecting a mouse or keyboard, and pair new devices without System Settings.
- S5 "The notification didnt showed up, we need to see a solution for that". Finding: the pop-up is made, on the laptop screen (KWin: 4112,276 332x80 on eDP-1), where the tray panel is. Solution to propose; the user wants to design notifications.
- S6 "Add some shortcuts too, if possible, replace the super/windows key to open the menu from the taskbar, right now is opening the plasma menu". Super: Start. Chosen by us: Super+1..9 the taskbar's apps, Super+S quick settings, Super+C time panel. Through KGlobalAccel, so System Settings can change them; setup moves the keys from Plasma.

## Tasks

- [x] T1 (S1) delegated: parallel unit, worktree.
- [x] T2 (S2) delegated: parallel unit, worktree.
- [x] T3 (S3, S4) delegated: parallel unit, worktree.
- [x] T5 (S6) delegated: parallel unit, worktree.
- [x] T4 merge, README, live check, commit, push. Inline.

## Log

- L1 2026-12-30, the user: "Yes, build it and turn it on for both pills, The notification didnt showed up, we need to see a solution for that. Build the volume and brightness popup, and in the screen configs (if possible) have an extra section for more connected monitors, as the brightness only affects the laptop screen right now. polish bluetooth too and then, commit and push it"
- L2 2026-12-30, the user: "Add some shortcuts too, if possible, replace the super/windows key to open the menu from the taskbar, right now is opening the plasma menu"
- L3 Commits: cf48599 (T1), 501e340 (T2), wip/bt (T3), wip/keys (T5), merged at 2492264. 208 tests pass, clippy clean. Nested KWin, two screens: covered, uncovered, minimized, edge rest and quick pass; Super with typing, Meta+S, Meta+C; indicator per screen; 0 idle ticks. Live: setup moved the keys, external brightness changes through KDE.
- L4 Not checked: real pairing and search, disconnect question on a real mouse, Meta+N on the real taskbar, second click through the edge.

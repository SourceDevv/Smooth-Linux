# Desktops pill and dynamic desktops

Objective: a pill of dots for KDE's virtual desktops, and desktops that come and go as in GNOME.
Branch: `feat/desktops`, on top of `feat/covered-indicator-bluetooth`. Delivery: work-unit commits; push and merge are the user's. Tests: `cargo test`, `cargo clippy --all-targets`.

## Specs

- S1 "a pill with dots where we could use the mouse scroll, keyboard (or touchpad gestures) to change between desktops". A fourth pill with its own place, hiding and switch in Settings; a dot per desktop, the current one longer; click and scroll switch. Keyboard (Meta+Ctrl+arrows) and touchpad swipes are KWin's own and the dots follow them.
- S2 "dynamic multidesktop like GNOME does (It creates two desktops default, if the second one gets occupied, it creates a third one, etc. if it gets liberated, it removes the next one)". Always one empty desktop at the end, two at the least; a setting, off by default for others.
- S3 "still blinks with the night light preview". KWin's temperature was measured: even 50 K steps, no jump, no error. To find out with the user: which screen, and whether System Settings' own slider does it too.

## Tasks

- [x] T1 (S1) the pill. Delegated: context, one writer for T1 and T2. Commit `5d05ef0`.
- [x] T2 (S2) dynamic desktops. Commit `5d05ef0`.
- [ ] T3 (S3) diagnosis with the user.

## Log

- L1 2026-12-30, the user: "Looking nice, but still blinks with the night light preview. I like the idea of a pill with dots where we could use the mouse scroll, keyboard (or touchpad gestures) to change between desktops. I don't know if its possible to make a dynamic multidesktop like GNOME does (It creates two desktops default, if the second one gets occupied, it creates a third one, etc. if it gets liberated, it removes the next one)"
- 2026-12-30, T1 and T2: `cargo test` 227 passed, clippy clean. Nested KWin: click, scroll, 5 desktops cut to 2, a third added and removed, grouped with the bar and with the clock, hidden while covered, 0 idle ticks. Installed; the real session went from 5 desktops to 3. Not checked: a real touchpad and wheel.
- 2026-12-30, T3: recorded two real drags. The whole OMEN blinks. During ours the colour table and the picture change in the same commit; with bare `preview` calls mostly the table alone. KDE's slider (QML read from its module) calls `preview` on each move and `stopPreview` on release. No drag of KDE's slider was recorded.
- 2026-12-30, T3: the user: "still blinking, when i let go and it goes back to normal". The recording shows `/KWin reconfigure` right before `stopPreview`, which KDE's slider never sends. Removed; in a nested KWin each NightColor write is followed without it. Waits for the user's eyes.
- 2026-12-30: PR #2 merged to main. T3: the user: "In many apps it does not blink anymore but in VSCode it does blink." Open.

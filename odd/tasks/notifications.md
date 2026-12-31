# Notifications

Objective: Smooth Linux shows the notifications and the file jobs instead of plasmashell (step 1 of replacing it).
Branch: `feat/notifications`, from `main`. Delivery: work-unit commits; push, PR and merge are asked first. Tests: `cargo test`, `cargo clippy --all-targets`, then the virtual session (`odd/nest/README.md`).
Design: `odd/design/smooth-linux-notifications-{1-popups,2-center,3-states}.png`, 1 px = 1 unit at zoom 1. Colors in them are examples; ours follow the settings.

## Specs

Popups
- S1 "Glass cards 384 wide (at zoom 1), centered under the clock pill, or wherever that pill is. They drop out of it one after another, like the grouped pills do. Newest on top, three at most; the rest wait."
- S2 "Card: app icon, title, time, up to two lines of text, up to two buttons, the first one in the accent color."
- S3 "They leave after 5 seconds or the time the app asks for. With the pointer over a card its timer stops and a close button appears. A click runs the app's default action."
- S4 "Urgent ones have a red edge and stay until closed."
- S5 "Several from one app become one stack; a click opens it." Its title is "Laura Vega and 2 more".
- S6 "A picture sent by the app shows under the text."
- S7 "If the app allows replies, Reply turns the buttons into a text field. Enter sends, Esc goes back."
- S8 "File copies and downloads show a progress bar, and turn into their result ("128 files copied", Open folder)."

Notification center
- S9 "A second glass panel beside the clock panel, opened with it: today, then earlier days, newest first."
- S10 "Clear all, and a moon button for do not disturb. When empty: "You're all caught up"."
- S11 "The clock pill shows a count of the missed ones, and a moon during do not disturb. Do not disturb hides popups, except urgent ones, and still keeps them in the list."

All
- S12 "reuse the shell's own glass (`draw::Panel`, `Look`), text, icons, easing and colors. Accent, background, blur, shadow and gloss follow my settings, not the colors in the picture. One card on the active screen, not one per screen; the center opens on the screen I click."
- S13 "There must never be two popups for one notification, and never none. If our shell stops, notifications have to go back to Plasma."
- S14 "Treat notification text as untrusted: limit its length and the picture size, and allow only the basic markup." "Advertise only what we support."
- S15 "History can hold private messages. Keep it in memory only, unless I ask to save it."

## Decisions

- Names. A running plasmashell never gives them up (`RequestName` answers 3, or 2 when queued). Held before it starts, it runs fine without them. It does not take them back when they come free; only its restart does. So: the shell's service starts before plasmashell, claims queued and never replaces anyone; and a hook of the service restarts plasmashell when the shell is really stopped, or dies right after starting, but not when it is restarted or at logout.
- During the 2 s before systemd restarts a crashed shell, D-Bus activation (`plasma_waitforname`) makes the apps' calls wait, so none is lost.
- The names: `org.freedesktop.Notifications`, `org.kde.JobViewServer`, `org.kde.kuiserver`, `org.freedesktop.impl.portal.desktop.plasmanotify` (sandboxed apps). All or none are used: they come together from a plasmashell that goes.
- A popup whose time is the default leaves without the app being told: it stays in the list with its buttons working. One with a time of its own is closed for the app too (reason 1), and stays in the list without buttons, unless it is transient.
- Popups are on layer Top, so a full-screen game or film covers them and they count as missed; urgent ones are on Overlay.
- Do not disturb is remembered in `$XDG_STATE_HOME/smooth-linux/quiet`, or an update would turn it off.
- Setting `notifications` (Behavior, on by default) gives them back to Plasma.

## Parts

`src/notices.rs` (written first) is what the threads share: `Notice`, `Command`, `Board`. `notifier.rs` + `jobs.rs` serve D-Bus. `card.rs` lays out and paints one card, for both places. `popups.rs` shows popups on a thread of its own. `noticelist.rs` is the center.

## Tasks

- [x] T1 (S8, S13-S15) the server: `notifier.rs`, `jobs.rs`. Delegated to `coder` (the user's standing choice). Commit `c24999f`.
- [x] T2 (S2-S8, S12) the card: `card.rs`. Delegated, beside T1. Commit `ba843ea`, `a7dfe8c`.
- [x] T3 (S1, S3-S8, S12) popups: `popups.rs`. Delegated. Commit `75cb6fd`, `4dee564`.
- [x] T4 (S9-S11) center, count and moon. Delegated, beside T3. Commit `f86da6f`.
- [x] T5 (S13) service order, handing back, setup, the setting, README. Inline.
- [ ] T6 all of it in the virtual session with a plasmashell beside it; then install.

## Log

- L1 2026-12-30, the user: "Read odd/next-session.md and follow it. The notification design is approved. Start with step 1." The specs above quote that file.
- 2026-12-30, probed in the virtual session with its own plasmashell and a small name holder: the facts under Names. Jobs: `/JobViewServer` serves `org.kde.JobViewServer.requestView(ssi)`, `org.kde.JobViewServerV2.requestView(sia{sv})` and `org.kde.kuiserver`. In a throwaway unit's `ExecStopPost`, `systemctl --user list-jobs` says `restart`, `stop` or nothing (a crash).
- 2026-12-30, tested in the virtual session with a real plasmashell beside the shell: one card for each notification and none of Plasma's; a button, a reply and the close button reach the app (`ActivationToken`, `ActionInvoked`, `NotificationReplied`, `NotificationClosed`); a job pauses, resumes and cancels, and its result shows; the list, clear all, do not disturb, the count; the setting releases the names and takes them back. Once or twice in some 70 rounds the first click on the clock pill did nothing about 2 s after the shell started; it did not happen again with the protocol log on, nor in 25 rounds on a running shell. Cause unknown.
- 2026-12-30, an independent check of the handover found that the shell lived on without the names after losing the bus (now it exits, and the service starts it again) and that a pipe swapped in for a picture could block the server (now asked of the open file). Left: a stop within the 2 s in which systemd waits to start a crashed shell gives nothing back to Plasma until its shell restarts.

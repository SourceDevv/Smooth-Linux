Continue Smooth Linux: replace plasmashell, one step at a time, starting with notifications.

## Read first

- Memory: `project_replace_plasmashell.md` (goal and order) and `project_night_light_blink.md` (open bug).
- `README.md`, then `odd/nest/README.md`: a virtual KWin session to test in. Use it before touching my real session.
- The notification design, in `odd/design/` (FigCraft's own copy is in `~/Documentos/ArtCraft/Agents/FigCraft/`):
  - `smooth-linux-notifications.figcraft` (open it with the FigCraft MCP for exact sizes and colors)
  - `smooth-linux-notifications-1-popups.png`, `-2-center.png`, `-3-states.png`

`main` holds everything so far (PR #2). Start each step on its own branch from `main`.

## Step 1: notifications

**Popups**
- Glass cards 384 wide (at zoom 1), centered under the clock pill, or wherever that pill is. They drop out of it one after another, like the grouped pills do. Newest on top, three at most; the rest wait.
- Card: app icon, title, time, up to two lines of text, up to two buttons, the first one in the accent color.
- They leave after 5 seconds or the time the app asks for. With the pointer over a card its timer stops and a close button appears. A click runs the app's default action.
- Urgent ones have a red edge and stay until closed.
- Several from one app become one stack; a click opens it.
- A picture sent by the app shows under the text.
- If the app allows replies, Reply turns the buttons into a text field. Enter sends, Esc goes back.
- File copies and downloads show a progress bar, and turn into their result ("128 files copied", Open folder).

**Notification center**
- A second glass panel beside the clock panel, opened with it: today, then earlier days, newest first.
- Clear all, and a moon button for do not disturb. When empty: "You're all caught up".
- The clock pill shows a count of the missed ones, and a moon during do not disturb. Do not disturb hides popups, except urgent ones, and still keeps them in the list.

**Look:** reuse the shell's own glass (`draw::Panel`, `Look`), text, icons, easing and colors. Accent, background, blur, shadow and gloss follow my settings, not the colors in the picture. One card on the active screen, not one per screen; the center opens on the screen I click.

**What is known**
- plasmashell owns `org.freedesktop.Notifications`, `org.kde.JobViewServer` and `org.kde.kuiserver`. Interfaces: `/usr/share/dbus-1/interfaces/kf6_org.kde.JobView*.xml`.
- Plasma 6.8.4 advertises: body, body-hyperlinks, body-markup, body-images, icon-static, actions, persistence, inline-reply, sound, x-kde-urls, x-kde-origin-name, x-kde-display-appname, inhibitions. It also has `Inhibit`/`UnInhibit`, `NotificationReplied` and `ActivationToken`. Advertise only what we support.
- Find out first, in the virtual session: can we take these names while plasmashell still runs, and what does plasmashell do then? There must never be two popups for one notification, and never none. If our shell stops, notifications have to go back to Plasma.
- Treat notification text as untrusted: limit its length and the picture size, and allow only the basic markup.
- History can hold private messages. Keep it in memory only, unless I ask to save it.

## Steps 2 to 6, after I have tried step 1

2. Volume and brightness messages: own `org.kde.plasmashell` `/org/kde/osdService` instead of listening in on it.
3. Wallpaper first. Ask me whether I use desktop icons.
4. Clipboard history on Meta+V, in place of Klipper. Never store what password managers mark as secret.
5. Small tray tools: USB drives, keyboard layout, camera indicator, KDE Connect, weather. Ask me which ones I use.
6. A `--setup` option that turns `plasma-plasmashell` off, with one command to bring it back.

## How to work

- For each step: explore, write `odd/tasks/<step>.md`, build, test in the virtual session, install with `target/release/smooth-linux --setup`, then tell me what to try. Wait for my answer before the next step.
- Commit on the branch as you go. Ask me before you push, open a PR or merge.
- Update the README with each step.
- Before turning off anything of Plasma's on my real session, make a backup and give me the command to undo it.
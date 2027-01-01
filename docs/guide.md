# Smooth Linux guide

Everything the shell does, and how to set it up. For a quick look, see the [README](../README.md).

A small glass-style pill for Wayland: the time and date, which grow into a panel when clicked, next to them a Start icon, the apps pinned to the KDE Plasma task manager and the other open apps behind a separator, a system pill with the network, Bluetooth, the volume, the battery and the tray, and a pill of dots for the [virtual desktops](#virtual-desktops). Icons grow under the pointer, like in the macOS dock (not when KDE animations are turned off). The clock and the taskbar start joined at the bottom center, the system pill at the bottom right, the desktops pill at the bottom left, and each can be [placed elsewhere](#reorganize).

It needs a compositor with `wlr-layer-shell` (KWin has it). Blur behind the pill uses `ext-background-effect-v1`; without it the pill is drawn nearly opaque.

## Install

```sh
cargo run --release -- --setup
```

Building needs the system's `libdbus-1` and `libxkbcommon`. A [ready-built file](https://github.com/SourceDevv/Smooth-Linux/releases/latest) needs no Cargo: run it with `--setup`.

Close any copy you started by hand first. `--setup` opens a window; afterwards it is in the start menu as **Smooth Linux Setup**.

**Install** copies the program to `~/.local/bin/smooth-linux` and adds the user service `smooth-linux.service`, which starts it at login and restarts it if it stops. It also switches Plasma's volume and brightness indicator off, so the [shell's own](#volume-and-brightness-indicator) shows. **Update** appears when the program you run is not the installed one; apps you opened from the shell stay open.

Before the first install the switches are choices; after it they act at once:

- **Super key and shortcuts** (on): the shell takes the [shortcuts](#shortcuts) Plasma holds, after a backup. To give them back, reset the "plasmashell" shortcuts in System Settings.
- **Notifications** (on): the shell shows the [notifications](#notifications). Plasma's shell may restart once to let go of them.
- **Run without Plasma's shell** (off): see [below](#without-plasmas-shell). The same switch brings it back.
- **Clear Plasma's panels** (off): one with the system tray stays and hides itself, because the clipboard and Plasma's other tray tools live in it; widgets on removed panels go with them.

What takes something away asks first. Backups go to `smooth-linux/` in the config directory, and the commands to restore the panels are printed to the terminal or the journal. **Remove** brings Plasma back and deletes the program, the service and the menu entry; your settings and the backups stay.

`smooth-linux --setup --terminal` asks the same in the terminal, and so does `--setup` when no window can be opened. Enter says yes to the shortcuts and the notifications, and no to the other two.

To run without installing: `systemctl --user stop smooth-linux` (if installed), then `cargo run --release`.

To uninstall by hand: `systemctl --user disable --now smooth-linux`, then delete `~/.local/bin/smooth-linux`, `~/.config/systemd/user/smooth-linux.service` and `~/.local/share/applications/smooth-linux-setup.desktop`, and bring Plasma's indicator back with `kwriteconfig6 --notify --file plasmarc --group OSD --key Enabled --delete`. Stopping the service gives the notifications back to Plasma, by restarting its shell once.

Every screen has the whole shell, and plugging or unplugging one adds or removes it there. The size follows each screen's resolution, growing more slowly on large ones (1.35x at 1920x1200, 1.48x at 2560x1440), and shrinks if it would not fit. One panel is open at a time, and a running timer shows on every screen.

Plasma's pins are read from `~/.config/plasma-org.kde.plasma.desktop-appletsrc`, where the shell only ever writes the [wallpaper](#wallpaper).

## Windows and clicks

A dot under an icon means the app has one window open, a wider one means several, and an accent dash with a soft highlight marks the active app. An amber dot means a window wants attention; the app then also gets an amber highlight, and the system's attention sound plays once (not with system sounds off or do not disturb on).

A left click launches an app with no open window. With one window it activates it, or minimizes it if it is already active. With several it activates the most recently used one, or cycles through them if one is active.

The window list comes from KWin's `org_kde_plasma_window_management`. Without it the pill runs without indicators and a click always launches.

While an app is opening its dot pulses and further clicks on it are ignored, until its new window has been up for a moment or 5 seconds pass.

Hold the left button on an icon for 1 second to open another window; an outline fills around the icon meanwhile, and leaving the icon or pressing another button calls it off. This runs the new-window action of the app's `.desktop` file when it has one, and launches it again otherwise. Apps that allow a single instance just focus the window they have.

## Shortcuts

| Keys | Does |
| --- | --- |
| Super | Start menu |
| Meta+1 to Meta+9 | A click on the first to ninth app of the taskbar |
| Meta+S | Quick settings |
| Meta+C | Time panel |
| Meta+V | [Clipboard history](#clipboard-history) |

They act on the active screen. Change them in [Settings](#settings) > Shortcuts, or in System Settings > Keyboard > Shortcuts under Smooth Linux; they need KDE's global shortcut service, which is the only place they are kept.

In Settings > Shortcuts, click a row and press the new keys; Esc alone, a click elsewhere or leaving the window cancels. KWin's own shortcuts are held off while it listens, so Super on its own and keys such as Meta+X can be recorded. A key that another program or another action holds is not taken, and the row says who has it. A key that types (a letter, a digit, Enter, Tab, an arrow and so on) needs Ctrl, Alt or Meta; function and media keys do not. **Restore** at the end of the page puts the defaults back, except for keys that another program holds.

Plasma holds Super, Meta+1 to 9 and Meta+V by default. Setup takes only those keys from it (Alt+F1 still opens Plasma's launcher) and first copies `kglobalshortcutsrc` to `smooth-linux/shortcuts-backup-<time>` in the config directory. Say no and those shortcuts stay without a key. To give the keys back after uninstalling, reset the `plasmashell` shortcuts to default in the same page.

## Previews

Rest the pointer on an app with open windows for 1 second to see them. Each has its title and a close button above its picture, as in Windows; the cross is the icon theme's `window-close-symbolic`. Click a picture to go to that window, the cross to close it, or `+` to open another. Closing asks the window politely, so an app can still offer to save.

Hold Ctrl and scroll over one to change that app's volume, 5% a notch; a bar over the picture shows the level, or says "No sound" when the app plays nothing. Turning it up unmutes. Only the app's own sound streams change, never the system volume: those of the programs of its windows and of what they started, or, for sandboxed apps, those that go by the app's name. An app whose streams match neither is left alone. Needs `pactl`. Alt or Shift can take Ctrl's place, in Settings > Shortcuts (`volume_modifier` in the config file: 0 Ctrl, 1 Alt, 2 Shift).

Drag a picture out of the preview to bring its window to the desktop shown on the screen where you let go; an outline shows where the window will be. It keeps its size and place, or about the same place on another screen. Letting go over the pills or where the preview was changes nothing, and a right click calls it off.

The pictures come from KWin's `org.kde.KWin.ScreenShot2`. They are taken when the preview opens and are only kept while it is open. A window that cannot be captured, such as a minimized one, shows its icon instead. Window titles are drawn there and are never logged.

## Pins

Right-click an app to pin it to the taskbar or unpin it. An app without a `.desktop` file cannot be pinned. While it has windows open the menu also has **Close app**, which asks all of them to close, on every desktop and screen; nothing is killed.

The pill starts with the pins of the Plasma task manager, read only. The first time you pin or unpin, that list is copied with your change to `smooth-linux/pins` in the config directory, one launcher entry per line, and from then on that file is the source. Delete it to follow Plasma again. Changes by hand apply at once, and an empty file means no pins.

Drag an icon sideways to reorder the pins. Dragging an open app among them pins it there; dragging a pin past the separator snaps back. A right click cancels the drag. The new order is saved to the same file.

## Start menu

The four dots at the start of the taskbar open it. It shows the apps pinned to Start, recent files and all apps; "A–Z" jumps to a letter. The footer has System Settings, lock and the power menu. Right-click an app to pin it to Start or the taskbar, or to run one of its own actions.

Type to search apps, System Settings pages and files (through KDE's Baloo index, when it is on), or to work out a sum such as `12*7`. The last result searches the web with DuckDuckGo, or with Google, Bing, Brave Search, Startpage or Ecosia, chosen in Settings > Behavior > Web search (`search_engine` in the config file: 0 DuckDuckGo, the default, 1 Google, 2 Bing, 3 Brave Search, 4 Startpage, 5 Ecosia); nothing is sent until you choose the result. Up and Down choose, Enter opens, Esc clears the text and then closes.

Start's pins begin as the taskbar's and are kept in `smooth-linux/start-pins` in the config directory once you change them. What you open from search is remembered in `~/.local/state/smooth-linux/chosen`, to rank it higher next time.

## System pill

Scroll over it to change the volume. Click it for quick settings:

- **Wi-Fi**: turn it on or off, join, leave or forget a network. Needs NetworkManager. A password is given to NetworkManager over the system bus and is not logged or kept by the pill. Company networks (802.1X) and WEP are set up in System Settings.
- **Bluetooth**: turn it on or off, and connect or disconnect the paired devices, with their battery when they report it. It asks before cutting off a connected mouse or keyboard. **Pair a new device** searches while its page is open, and asks before pairing or shows the code to type. Needs BlueZ.
- **Sound**: volume, output and input devices, and the volume of each app. Needs `pactl`, on PipeWire or PulseAudio.
- **Screen**: the brightness of each display, each with its own slider on the first page too, and night light with its warmth. Needs Plasma's services.
- **Battery**: time left, health and the power profile. Needs UPower, and power-profiles-daemon or a replacement for the profiles.
- **Phone**: the devices of KDE Connect, with their battery: ring the phone, browse its files, send it the clipboard, and pair. Needs KDE Connect to be running; Browse files also needs `sshfs`.
- **Drives**: USB and other removable drives. Click one to open it. The eject button unmounts all of the drive and turns it off, never by force, and says if something still uses it. Needs UDisks. Encrypted drives are not shown.
- **Camera**: shown, with an icon in the pill, while a program has the camera open, and names it.
- **Keyboard**: the layouts, with the current one in the pill. Only with two layouts or more; add them in System Settings.
- **Weather**: now and the next five days. Off until you choose a city; nothing is sent before that. From then on the shell asks [Open-Meteo](https://open-meteo.com) every 30 minutes, with `curl`. The city is kept in `smooth-linux/weather` in the config directory; delete the file to turn it off.

The status icons are the pill's own and do not follow the icon theme set in KDE. Parts the system does not have are left out. Changing the warmth writes to the `NightColor` group of `kwinrc`, as does turning night light on when it is disabled there; this is the only Plasma setting the pill writes itself.

The arrow opens the icons of apps running in the background. A left click opens the app, a middle click is its second action, and a right click shows its menu.

## Hardware pills

Two pills, at the top left by default, show how hard the computer works: one the usage of the processor and of the graphics card, the other their temperatures, in Fahrenheit where the weather is. Each number can have a curve of the last minute, a ring around its icon, or nothing else. Over 80 (percent, or degrees Celsius) the colour turns orange, over 92 red. A click on either pill opens Settings > Hardware.

The numbers come from KDE's `ksystemstats`, which is only asked for what a pill shows. Note that a laptop's dedicated graphics card does not go to sleep while it is watched. To avoid that, choose the other card under "Graphics card" (on automatic, the first card that reports a temperature is taken, which is often the dedicated one), or switch off "Graphics usage" and "Graphics temperature".

Settings > Hardware switches each of the four numbers (a pill with none left is gone) and picks the card: automatic, one by name, or all of them; and the style. Settings > Hiding says when each pill hides. The config keys are `cpu_usage`, `gpu_usage`, `cpu_temperature` and `gpu_temperature` (default `true`), `gpu` (a card's name in quotes, `"all"`, or `""` for automatic) and `meters` (0 full, 1 ring, 2 number only).

## Island

One more pill, at the top right by default, is only there while it has something to show: the timer, else a running file job, else what is playing. It grows out of a dot and shrinks away again.

- The timer has a ring of what is left, the time and a button to pause or resume it. While it is here, the time pill shows the time as usual.
- A file job has its icon, its title, the percentage and a ring.
- Media has the cover, title and artist, a line for the position, and a sound wave while it plays (a drawing, not the real sound). Point at it for previous, play or pause and next. A paused player goes after 5 minutes. As in the time panel, only covers that are files or inline data are shown: nothing is fetched.

A click elsewhere on it opens the time panel, which has the timer, the player and the notifications. Settings > Island switches the pill and each of the three; Settings > Hiding says when it hides. The config keys are `island`, `island_media`, `island_timer` and `island_jobs` (default `true`), `island_top` (default `true`), `island_align` (0 left, 1 center, 2 right, the default), `island_auto_hide` and `island_hide_covered`.

## Virtual desktops

With two desktops or more, a pill shows a dot for each; the long accent one is the current desktop, and a brighter dot has a window on it. Click a dot to go there, or scroll over the pill for the next or previous one, without wrapping around. KWin's own shortcuts (Meta+Ctrl+arrows) and touchpad swipes work as always and the dots follow. It needs KWin's `org_kde_plasma_virtual_desktop_management`. With KWin's separate desktops per screen, each screen's pill shows and switches its own.

**Dynamic desktops** (Settings > Behavior, off by default) keeps them as GNOME does: always one empty desktop at the end, and never fewer than two. A window on the last one adds another; an emptied desktop is removed, once you have left it on every screen. A minimized window counts, one shown on all desktops does not. Switching it off leaves the desktops as they are.

## Wallpaper

While Plasma's shell is not running, the shell draws the wallpaper of each screen: the picture or plain color set in Plasma. While Plasma's shell runs it draws its own and this one is gone, so there are never two.

Plasma's wallpaper settings, Dolphin's "Set as wallpaper" and `plasma-apply-wallpaperimage` still work, the settings per screen and the other two for all screens, but only with pictures and plain colors, always scaled and cropped: positioning, slideshows and other wallpaper types are not supported. The choice is also written to Plasma's desktop settings, so its own shell starts with it.

`smooth-linux --wallpaper <picture>` sets another one, for all screens, and without a picture goes back to Plasma's. PNG, JPEG and WebP pictures and Plasma's wallpaper packages work. The picture always covers the screen, centered. There are no desktop icons, and a photo's rotation mark is not followed.

## Without Plasma's shell

Setup offers, off unless you say yes, to run without Plasma's own shell (`plasma-plasmashell`), as a trial. Its panels, widgets and desktop icons go, and so do its tray tools: KDE Connect, USB drives, the camera indicator, the keyboard layout and the weather. The programs behind them keep running, and so do KWin, the lock screen, power management and password prompts, which are not part of it. Its settings are first copied to `smooth-linux/plasma-backup-<time>` in the config directory.

`smooth-linux --plasma` brings it back. So does stopping the service (`systemctl --user stop smooth-linux`), and the shell failing to start, so there is always one of the two. Without the program: `systemctl --user unmask plasma-plasmashell.service`, then the same with `start`.

While it is off the shell shows the notifications whatever its setting says, as nobody else would.

## Clipboard history

Meta+V opens the last 25 things copied, on the active screen: text, files and pictures. Up and Down move, Enter or a click puts one back on the clipboard, ready to paste; Delete or the row's cross removes it, and Clear all empties the list and the clipboard, if what is on it came from there. Escape or a click outside closes it.

The history is in memory only and is gone when the shell stops. What a password manager marks as secret (`x-kde-passwordManagerHint`) is not even read. Texts over 1 MiB, pictures over 16 MiB and the middle-click selection are not kept. When the app you copied from closes, the last copy stays on the clipboard; while Klipper runs, it does that. It needs the compositor's `ext_data_control_manager_v1`.

## Volume and brightness indicator

The volume and brightness keys show a small glass capsule at the bottom center of the active screen (a display's brightness on that display, with its name). Clicks go through it. It also stands in for Plasma's other indicators, such as the keyboard layout, the touchpad or the power profile.

It shows only while Plasma's own is off (`Enabled=false` in the `OSD` group of `plasmarc`, which setup writes), so there are never two. It reads Plasma's requests by monitoring the session bus, for those calls only. This also works without Plasma's shell running.

## Notifications

Notifications drop out of the clock pill of the active screen as glass cards, the newest on top and three at most; the others wait. They leave after 5 seconds, or the time the app asks for. The pointer over a card stops its time and shows a close button, and a click opens what it is about. Urgent ones have a red edge, stay until closed, and are the only ones over a full-screen window. Several from one app become one stack, which a click opens. If the app takes replies, Reply opens a text field: Enter sends, Esc goes back.

File copies and downloads of KDE apps show a progress bar with pause and cancel under the pointer, and then their result with **Open folder**.

The list of all of them opens beside the time panel, today's first, then earlier days. **Clear all** empties it, and the moon is do not disturb: popups stay away, except urgent ones, and go to the list. An app that shares the screen can ask for the same. The clock pill shows how many you missed, and a moon during do not disturb, which is remembered. On a screen too narrow for both, only the time panel opens.

The list is kept in memory only and is gone when the shell stops. Text and pictures are cut to a limit, only bold is kept of the text's markup, and nothing is fetched from the network. There are no notification sounds.

Plasma has to be without them, so there are never two popups: the service starts before Plasma's shell and holds the names apps send notifications and file jobs to. If the service is stopped, or cannot start, Plasma's shell is restarted once and takes them back. **Settings > Behavior > Notifications** does the same without stopping anything else.

## Time panel

The clock pill shows the local time and date. Click it and it grows into a panel, away from the edge the pill is on, with a greeting, the media player (any MPRIS player; cover art only from local files and `data:` addresses), a timer (`5 min`, `15 min`, `Focus 25`, or typed, such as `1h 30`; a notification says when it is done, and the capsule shows the time left), to dos, a calendar and the entries of the selected day. Typing `lunch 13:00` adds an entry at that time. Click the clock again, click outside or press Esc to close; Tab, arrows and Enter work from the keyboard.

To dos and entries are kept in `$XDG_DATA_HOME/smooth-linux/home.txt` (`~/.local/share/smooth-linux/home.txt` by default). A file that cannot be read completely, or that was changed by hand while the panel was open, is copied to `home.bak0`, `.bak1` and so on before it is replaced. A deleted to do or entry can be brought back with Undo for 5 seconds. The selected day shows three entries at a time; scroll or Tab for the rest. A running timer is not kept when the pill restarts.

## Settings

Right-click a pill and choose Settings, or run `smooth-linux --settings`. Changes apply while you drag. The sidebar has Layout (bar size, icon size, corner radius, distance from the edge, pill positions, the desktops pill on or off), Appearance (glass opacity, border brightness, shadow, gloss), Colors (background color: the system's, a preset, or your own hue, saturation and brightness; accent color), Animation (magnification and its strength), Behavior (dynamic desktops, whether the shell shows the notifications, and the [Start menu](#start-menu)'s web search engine), Hardware, Island, Hiding (when each pill hides, and the delay), [Shortcuts](#shortcuts) (scroll for the rest of the list) and a reset of the settings to their defaults, which leaves the shortcuts as they are. Tab, the arrow keys, Space or Enter, and Esc work from the keyboard.

Each pill is always visible, hidden when covered, or auto-hidden. With auto-hide it slides past its screen edge and returns when the pointer touches the edge where it was. When covered, it does so only while a window of the current virtual desktop is under its resting place; the pointer has to rest at the edge for a moment to call it back, and a click there before that leaves the edge free for a second, so the next one goes through. The taskbar's setting also rules the pills joined to it, whose own switches are disabled. Pills that stand side by side hide and return together, one shortly after another: what calls or covers one does so for all, each by its own setting.

Pills with "Together" on (in Reorganize, off by default) that share an edge hide and return as one wherever they stand on it, with whatever stands beside them. While one of them is away, the pointer anywhere along that edge of the screen brings them all, the nearest first; an always visible pill stays put.

Settings are stored in `$XDG_CONFIG_HOME/smooth-linux/config.toml` (`~/.config/smooth-linux/config.toml` by default). The pill creates that directory and watches it, so edits by hand apply at once. A file that cannot be read completely is copied to `config.toml.bak` before it is replaced.

## Reorganize

Settings > Layout > Reorganize closes the settings and dims the screen, with the pills on it. Drag a pill to one of the six outlined spots (top or bottom; left, center or right), or select it and use the arrows in its toolbar, which also has its auto-hide and Together switches. "Done" (Enter) saves, "Cancel" (Esc) changes nothing and "Reset" goes back to the defaults. It opens on the screen the settings were opened from, and the arrangement applies to every screen. From the keyboard, the arrow keys move the selected pill, Tab switches pills, H toggles auto-hide and T toggles Together. Toggling auto-hide on a Together pill sets it for all of them on that edge. A right click or Esc cancels a drag.

Pills on the same edge with the same alignment, or that would overlap, stand side by side: desktops, clock, taskbar, system, usage, temperatures, island. To change that order, drop a pill between two others or at either end; the arrows move it one place among its neighbours first, and to the next spot from the end. The order is kept in `desktops_order`, `clock_order`, `bar_order`, `system_order`, `usage_order`, `temperatures_order` and `island_order` (0 to 6, leftmost first). Together is `desktops_together`, `clock_together`, `bar_together`, `system_together`, `usage_together`, `temperatures_together` and `island_together` (default `false`). The island is always there to be placed while it is switched on. The hardware pills also have `usage_top`, `usage_align`, `usage_auto_hide`, `usage_hide_covered` and the same four starting with `temperatures_`. The config keys are `desktops_top`, `clock_top`, `bar_top` and `system_top` (`false` is the bottom edge), `desktops_align`, `clock_align`, `bar_align` and `system_align` (0 left, 1 center, 2 right), and `desktops_auto_hide`, `clock_auto_hide`, `auto_hide` (the taskbar) and `system_auto_hide`, which win over `desktops_hide_covered`, `clock_hide_covered`, `hide_covered` (the taskbar) and `system_hide_covered`; `hide_delay_ms` is shared. `desktops_pill` (default `true`) shows the desktops pill, and `dynamic_desktops` (default `false`) turns on dynamic desktops.

The look follows [Smooth](https://github.com/fursonek/smooth) by fursonek, a Windows 11 shell (GPL-3.0). The calendar arithmetic (`src/date.rs`) and the spring of the panel (`src/panels/panel.rs`) are ported from it, and the layouts of the panels follow its home, Start and quick settings panels. smooth-linux is a separate project, not affiliated with it.

License: GPL-3.0-only.

# smooth-linux

A small glass-style pill for Wayland: the time and date, which grow into a panel when clicked, and next to them the apps pinned to the KDE Plasma task manager, then the other open apps behind a separator. Icons grow under the pointer, like in the macOS dock (not when KDE animations are turned off). They start joined at the bottom center and can be [placed apart](#reorganize).

It needs a compositor with `wlr-layer-shell` (KWin has it). Blur behind the pill uses `ext-background-effect-v1`; without it the pill is drawn nearly opaque.

```sh
cargo run --release
```

Building needs the system's `libdbus-1` and `libxkbcommon`.

The size follows the physical density of the screen the pill is on (about 1.35x on a 14-16" 1920x1200 laptop, 1.04x on a 27" 1440p monitor), and shrinks if the pill would not fit.

Plasma's pins are read from `~/.config/plasma-org.kde.plasma.desktop-appletsrc`. Nothing is written to Plasma's configuration.

## Windows and clicks

A dot under an icon means the app has one window open, a wider one means several, and an accent dash with a soft highlight marks the active app. An amber dot means a window wants attention.

A left click launches an app with no open window. With one window it activates it, or minimizes it if it is already active. With several it activates the most recently used one, or cycles through them if one is active.

The window list comes from KWin's `org_kde_plasma_window_management`. Without it the pill runs without indicators and a click always launches.

While an app is opening its dot pulses and further clicks on it are ignored, until its new window has been up for a moment or 5 seconds pass.

Hold the left button on an icon for 1 second to open another window; an outline fills around the icon meanwhile, and leaving the icon or pressing another button calls it off. This runs the new-window action of the app's `.desktop` file when it has one, and launches it again otherwise. Apps that allow a single instance just focus the window they have.

## Previews

Rest the pointer on an app with open windows for 1 second to see them. Click a picture to go to that window, the button in its corner to close it, or `+` to open another. Closing asks the window politely, so an app can still offer to save.

The pictures come from KWin's `org.kde.KWin.ScreenShot2`. They are taken when the preview opens and are only kept while it is open. A window that cannot be captured, such as a minimized one, shows its icon instead. Window titles are drawn there and are never logged.

## Pins

Right-click an app to pin it to the taskbar or unpin it. An app without a `.desktop` file cannot be pinned.

The pill starts with the pins of the Plasma task manager, read only. The first time you pin or unpin, that list is copied with your change to `smooth-linux/pins` in the config directory, one launcher entry per line, and from then on that file is the source. Delete it to follow Plasma again. Changes by hand apply at once, and an empty file means no pins.

Drag an icon sideways to reorder the pins. Dragging an open app among them pins it there; dragging a pin past the separator snaps back. A right click cancels the drag. The new order is saved to the same file.

## Time panel

The clock pill shows the local time and date. Click it and it grows into a panel, away from the edge the pill is on, with a greeting, the media player (any MPRIS player; cover art only from local files and `data:` addresses), a timer (`5 min`, `15 min`, `Focus 25`, or typed, such as `1h 30`; a notification says when it is done, and the capsule shows the time left), to dos, a calendar and the entries of the selected day. Typing `lunch 13:00` adds an entry at that time. Click the clock again, click outside or press Esc to close; Tab, arrows and Enter work from the keyboard.

To dos and entries are kept in `$XDG_DATA_HOME/smooth-linux/home.txt` (`~/.local/share/smooth-linux/home.txt` by default). A file that cannot be read completely, or that was changed by hand while the panel was open, is copied to `home.bak0`, `.bak1` and so on before it is replaced. A deleted to do or entry can be brought back with Undo for 5 seconds. The selected day shows three entries at a time; scroll or Tab for the rest. A running timer is not kept when the pill restarts.

## Settings

Right-click a pill and choose Settings, or run `smooth-linux --settings`. Changes apply while you drag. The sidebar has Layout (bar size, icon size, corner radius, distance from the edge, pill positions), Appearance (glass opacity, border brightness), Animation (magnification and its strength), Behavior (auto-hide for the taskbar and for the clock, and the delay) and a reset to the defaults. Tab, the arrow keys, Space or Enter, and Esc work from the keyboard.

With auto-hide on, a pill slides past its screen edge and returns when the pointer touches the edge where it was. While the two pills are joined the taskbar's setting rules both, and "Hide clock" is disabled.

Settings are stored in `$XDG_CONFIG_HOME/smooth-linux/config.toml` (`~/.config/smooth-linux/config.toml` by default). The pill creates that directory and watches it, so edits by hand apply at once. A file that cannot be read completely is copied to `config.toml.bak` before it is replaced.

## Reorganize

Settings > Layout > Reorganize closes the settings and dims the screen, with both pills on it. Drag a pill to one of the six outlined spots (top or bottom; left, center or right), or select it and use the arrows in its toolbar, which also has its auto-hide switch. "Done" (Enter) saves, "Cancel" (Esc) changes nothing and "Reset" goes back to the defaults. From the keyboard, the arrow keys move the selected pill, Tab switches pills and H toggles auto-hide. A right click or Esc cancels a drag.

The two pills stay joined, clock to the left of the taskbar, when they are on the same edge with the same alignment, or would overlap. The config keys are `clock_top` and `bar_top` (`false` is the bottom edge), `clock_align` and `bar_align` (0 left, 1 center, 2 right), and `auto_hide` (the taskbar) and `clock_auto_hide`; `hide_delay_ms` is shared.

The look follows [Smooth](https://github.com/fursonek/smooth) by fursonek, a Windows 11 shell (GPL-3.0). The calendar arithmetic (`src/date.rs`) and the spring of the panel (`src/panel.rs`) are ported from it, and the panel's layout follows its home panel. smooth-linux is a separate project, not affiliated with it.

License: GPL-3.0-only.

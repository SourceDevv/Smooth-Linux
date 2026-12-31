# Wallpaper changes while Plasma's shell is off

The user: "changing the plasma wallpaper resets the wallpaper back to the one that i had, it doesn't updates it, can you add parity to that, instead of having to do it through a command?"

Cause: System Settings (`kcm_wallpaper`), the portal (`xdg-desktop-portal-kde`), Dolphin's "Set as wallpaper" and `plasma-apply-wallpaperimage` all call `org.kde.plasmashell` `/PlasmaShell` `org.kde.PlasmaShell`. With Plasma's shell off nobody has that name.

## Specs

- S1: While Plasma's shell is off (`setup::plasma_off`), and only then, the shell owns `org.kde.plasmashell`, without queueing for it. It lets go at once when the mask goes (inotify on the user's unit directory), because plasmashell cannot start while another has the name. `--plasma` and setup wait up to 2 s for the name to be free between unmask and start.
- S2: The name being ours does not count as Plasma's shell being there: the wallpaper stays.
- S3: `/PlasmaShell` answers `setWallpaper(s plugin, a{sv} parameters, u screen)`: `org.kde.image` with `Image` (path or `file://` URL) or `org.kde.color` with `Color`; the screen shows it at once and `wallpaperChanged(u)` is sent. Anything else, or a picture that cannot be read, gets a D-Bus error and changes nothing. `wallpaper(u screen)` gives what that screen shows now, with `wallpaperPlugin` and `Image` or `Color`, as Plasma does.
- S4: `evaluateScript(s)` runs no script: it only recognises the ones that `plasma-apply-wallpaperimage` and Dolphin send, by their `org.kde.image` group and `writeConfig('Image', '…')`, sets that picture on every screen and answers with an empty string. Any other script gets an error.
- S5: `/org/kde/osdService` calls get an empty answer, so callers see no error; the indicator goes on reading them by monitor. Introspection works. Other calls get `UnknownMethod`.
- S6: The choice is kept per screen in `smooth-linux/wallpaper`: a first line with only a path stays what it was, all screens; lines `<connector> <path or #rrggbb>` are for one screen and win. Plasma's own file is never written, so Plasma shows its own again when it is back.

## Log

- L1: the user's words above, 2026-12-31.

# Wallpaper

Step 3 of `odd/next-session.md`. The wallpaper of each screen while plasmashell is not there. No desktop icons: the user's desktop folder is empty.

## Specs

- S1: `src/wallpaper.rs`, a thread "wallpaper" with its own Wayland connection, as `osd.rs` has. One `Layer::Background` surface per screen, anchored to all edges, exclusive zone -1, no keyboard, empty input region, opaque. It follows screens that come, go or change size or scale.
- S2: The surfaces exist only while nobody owns `org.kde.plasmashell` on the session bus (`NameHasOwner`, then `NameOwnerChanged` for that name). Never two wallpapers. Without a session bus: show none.
- S3: Which picture: the path in `smooth-linux/wallpaper` in the config directory if that file is there, for all screens; else, read only, what Plasma's `plasma-org.kde.plasma.desktop-appletsrc` says for that screen: the `[Containments][N]` with that `lastScreen` that is not a panel and has a `wallpaperplugin`, and `Image` in its `[Wallpaper][org.kde.image][General]` (a path or a `file://` URL, percent-encoded). `org.kde.color` gives a plain `Color=r,g,b`. A screen Plasma has nothing for uses the lowest screen's. Plasma counts screens in the order of `kde_output_order_v1`. `Image` may be a wallpaper package, a directory with `contents/images/<W>x<H>.<ext>`: take the smallest that covers the screen, else the largest.
- S4: Scaled to cover the screen, centred, cropped; sharp when scaled down a lot. PNG, JPEG, WebP. File and picture sizes are limited, but a 8K photo must work. A picture that cannot be read gives a plain dark background and one line in the log.
- S5: `smooth-linux --wallpaper <picture>` checks that the picture can be read, writes its absolute path to that file, and the shell shows it at once. `smooth-linux --wallpaper` without a picture removes the file, back to Plasma's. The unknown-argument message names the option.
- S6: Nothing is drawn again without a change, and no decoded picture is kept in memory after it is drawn.

## Log

- L1: "3. Wallpaper first. Ask me whether I use desktop icons."
- Tested in the nest, two screens: Plasma's picture (a `file://` path with a space and an accent) and plain color per screen, `--wallpaper` set, refused and removed, gone while something owns `org.kde.plasmashell` and back after, Show Desktop keeps it, no effect on the taskbar, the dots or hiding. Not tested: screens unplugged, scales over 1, more than one activity.

Risk: none

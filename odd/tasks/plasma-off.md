# Running without Plasma's shell

Step 6 of `odd/next-session.md`: a trial switch, with one command to go back. Setup only offers it; nothing is turned off without a yes.

## Specs

- S1: "Off" means `plasma-plasmashell.service` is masked for the user (`~/.config/systemd/user/plasma-plasmashell.service` links to `/dev/null`). One function reads that link; nothing else is stored.
- S2: `--setup`, once the shell runs, asks "Run without Plasma's shell?", No by default, saying first what goes with it (Plasma's panels, widgets and desktop icons, and tray tools the shell does not have) and that it can be undone. Yes: first a backup, in a new `smooth-linux/plasma-backup-<time>`, of `plasma-org.kde.plasma.desktop-appletsrc`, `plasmashellrc`, `kglobalshortcutsrc` and `plasmarc` (those there are); no backup, no change. Then `systemctl --user mask --now plasma-plasmashell.service`. Then it prints the backup's place and the command to go back. When it is off already, setup says so with that command, and asks neither this nor about Plasma's panels.
- S3: `smooth-linux --plasma` brings it back: unmask, then start. It works when it is on already, and says what it did. The equivalent `systemctl` commands are printed by setup too, for when the program is gone.
- S4: The user is never left without a shell. When the service ends for good (`gone` in `setup.rs`) and Plasma's is off, `--hand-back` does the same as `--plasma`. Not when the session itself ends, or the trial would end at every logout; an update or a restart does not either.
- S5: The notifications have no one to go back to while Plasma's shell is off: then the shell keeps them whatever `Key::Notifications` says, and setup does not ask about them.
- S6: The login splash waits for plasmashell to say `setStage("desktop")` to `org.kde.KSplash` `/KSplash` (up to 40 s). While Plasma's shell is off the shell says it, once, after its first wallpaper is drawn, without starting the splash through D-Bus activation.

## Log

- L1: "6. A `--setup` option that turns `plasma-plasmashell` off, with one command to bring it back."
- L2: "Before turning off anything of Plasma's on my real session, make a backup and give me the command to undo it."
- Tested: with throwaway units that mirror ours, a real systemd stops the session target (its state is `inactive` and only the service has a stop job), restarts, and stops the service, whose `ExecStopPost` can unmask and start another unit ordered after it. In the nest with the unit masked, `ksplashqml` stays up until the shell draws its wallpaper, then ends. Not tested: turning Plasma's shell off in the real session, and a logout and login with it off.

Risk: item 5 (it changes what starts at login; only after a yes, with a backup and a way back)

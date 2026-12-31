# A window for setup

`--setup` asks its questions in a terminal. A window does the same with switches and buttons.

## Specs

- S1: `smooth-linux --setup` opens the window. `--setup --terminal` asks in the terminal as before, with the same questions, defaults and texts; so does `--setup` when no window can be opened. One window at a time.
- S2: Look and controls are those of the settings window: glass colours, switches, buttons, focus by keyboard, our own title bar where the compositor draws none. What the two windows share is one piece of code.
- S3: At the top the name, one line on how things are ("Not installed", "Installed and running", "Installed, not running", "This is another version than the installed one") and the main button: Install, Update, Start, or none when there is nothing to do.
- S4: Below, a row for each choice, with one line under it that says in plain words what it does and what goes with it:
  - "Super key and shortcuts": takes the keys from whoever holds them, after a backup.
  - "Notifications": the shell shows them instead of Plasma.
  - "Run without Plasma's shell": what goes with it, and that this switch brings it back.
  - "Clear Plasma's panels" (a button), only while Plasma's shell is on and has panels to clear.
- S5: Before the first install the rows are choices, set as the terminal's defaults (yes, yes, no, no), and Install does the lot in the terminal's order. After it they show how things are, and a click does it at once.
- S6: Turning Plasma's shell off, clearing the panels and removing ask first, in the window, saying what goes and where the backup will be. Escape and the cancel button change nothing; the safe one has the focus.
- S7: At the bottom the last result: what was done, where the backup is, or in one sentence what went wrong. The full text goes to the terminal or the journal as well. Work is done off the window's thread; until it ends the controls are off and the row says "Working…". Closing the window meanwhile does not leave a step half done.
- S8: Buttons for Settings (opens `--settings`) and Remove. Remove brings Plasma's shell back first if it is off, gives the notifications and the indicator back, disables the service and deletes the program, the unit and the menu entry; the settings file and the backups stay, and it says so.
- S9: Setup adds "Smooth Linux Setup" to the start menu: `smooth-linux-setup.desktop` in the user's applications directory, for the installed program.
- S10: The steps themselves are the ones `setup.rs` has. They are split into what is asked, what is done and what is said, and both versions use them. Every backup the terminal makes, the window makes.

## Log

- L1 (2026-12-31): "Can you add a small, user friendly setup UI? so they dont get confused with the terminal."
- Tested in the nest with a stand-in for `systemctl`: installing with the defaults, turning Plasma's shell off with its question and backup, and removing, each with the right calls in the right order, files made and gone, and the window saying how things are after it. The terminal version keeps its texts, but for the menu entry in the last `rm` line.

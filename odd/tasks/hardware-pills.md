# Hardware pills and the island

Three new pills: usage, temperatures, and an island that shows what matters now. The look and the numbers follow [Smooth](https://github.com/fursonek/smooth) (`crates/shell/src/views/bar.rs`: `busy`, `short`, `curve`, `load_color`, and the pill's `Media` and `Timer`).

## Specs

- S1 Room for more pills: `place`, `draw::Geometry` and `organize` name every side pill in a field, a tuple or a bit. They take a list instead, so a pill is one more entry. Nothing else changes: an old config file gives the same places, the same order and the same pixels.
- S2 Data: `org.kde.ksystemstats1`, `/org/kde/ksystemstats1` (session bus, started by D-Bus): `allSensors`, `sensors(as)`, `sensorData(as) -> a(sv)`, `subscribe(as)`, `unsubscribe(as)`, signal `newSensorData(a(sv))` about twice a second. Sensors: `cpu/all/usage`, `cpu/all/averageTemperature`, and for each card `gpu/gpuN/name`, `gpu/gpuN/usage`, `gpu/gpuN/temperature`. A value may be a double or an integer of any kind. A temperature of 0 or less means there is none. One reader for the whole program, not one per screen. Only what a pill shows is subscribed to, because reading a dedicated card keeps it awake; nothing at all with both pills off. If the service goes away, the pills go, and come back with it. Values are taken every 2 s, the last 30 are kept.
- S3 Usage pill: the processor, then the graphics card. For each its icon, its percentage and a curve of the last minute; the curve is in the accent, orange (`warn`) over 80 % and red (`bad`) over 92 %, like Smooth's. The text keeps the width of "100%", so nothing moves when a number changes. "–" while a value is not known.
- S4 Temperatures pill: the same for the temperatures, "62°", the curve over 0 to 100 °C. Fahrenheit where the weather uses it. A card without a temperature is left out.
- S5 Style: `meters`, 0 full (icon, number, curve), 1 ring (the icon in a ring filled as far as the value, number), 2 number only.
- S6 Which card: `gpu` in the config file, a name, not a number, because numbers can change between starts. Empty is automatic: the first card with a temperature, else the first. "all" shows every card. One that is gone falls back to automatic, and the choice is kept.
- S7 Settings: a category "Hardware": Processor usage, Graphics usage, Processor temperature, Graphics temperature (switches, all on; a pill with nothing left is gone), Graphics card (goes through Automatic, each card by name, All cards), Style, Hide usage, Hide temperatures (the three choices the other pills have). A click on either pill opens the settings there (`--settings hardware`).
- S8 Placement like every other pill: Reorganize, hide, covered, joined in groups or in the bar. Defaults: both at the top left, so that no existing pill moves. In a group they come after the system pill, usage first.
- S9 Names of cards come from outside: control characters out, length limited.
- S10 Island pill: shown only while it has something to show, in this order: a timer, running or paused (ring of what is left, the time, "Timer" or "Paused", a button to pause or resume); a file job (its icon, its title, percentage, a ring); media that is playing, or paused for less than 5 minutes (cover, title over artist, a line along the bottom for the position, a sound wave while it plays). Pointing at media puts previous, play or pause and next in the place of the wave, without changing the width.
- S11 The island grows out of a dot when it appears and shrinks back, and its width goes smoothly to what it shows next, with the eases the shell has. No animation where the desktop has them off; the wave moves only while it can be seen and media plays, at no more than 15 frames a second.
- S12 A click on it opens the time panel, where the timer and the player are; for a file job, the notifications.
- S13 While the island shows the timer, the time pill shows the time as usual.
- S14 Settings: a category "Island": Island pill, Media, Timer, File jobs (switches, all on), Hide island. Default place: top right. In Reorganize it is always there, so that it can be placed. In a group it comes last.

## Tasks

- T1: S1 to S9.
- T2: S10 to S14, after T1.

## Log

- L1 (2026-12-31): "Add a two pills that shows info about the hardware (Usage of CPU and GPU, and in second pill, Temperatures of those, fully personalizable so i can select which GPU shows, etc.) If possible, make it as similar as Smooth. And, add a dynamic island as a third pill, where it shows dynamic info (Like a playing video, or the timer if it's playing, etc. the pill should only be shown if something that needs to show info can be used)."
- T1 tested in the nest with the real ksystemstats: both pills in the three styles, both cards, each card by name and "All cards", changed from the settings window and by hand while running, joined to the bar and to the clock's group, and a click opening the settings at Hardware.
- T2 tested in the nest with a stand-in player and a job sent as KIO sends it: media with its cover, position and wave; the keys, with the width held over a song change; a stop between songs without a flicker; a job taking over and giving back; a timer from the time panel on both screens, paused from the island while the time pill kept the time; the island leaving with its player; Reorganize with seven pills. The wave first cost 10 % of a core for two screens and now about 2 %, measured over 8 s. Not tried: a real browser or a real copy in Dolphin.

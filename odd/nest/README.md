# Virtual test session

A nested KWin with two 2560x1440 outputs, its own D-Bus and its own home. Nothing here reaches the real session.

- `(cd tool && cargo build)` once.
- `rm -f home/config/kwinoutputconfig.json; sh start.sh`, and `sh stop.sh` at the end.
- `sh in.sh <command>` runs a command inside. Refuses to run without the nest's own bus.
- `sh in.sh sh kw.sh '<js on the window w>'` moves or minimizes the test window.
- `sh in.sh tool/target/debug/nest-tool shot out.png | move x y [ms] | click x y [ms] | drag x1 y1 x2 y2 ms | scroll x y ms count amount | key codes...`
- The system bus and PulseAudio are off inside on purpose: Bluetooth, Wi-Fi and sound cannot be tested here.

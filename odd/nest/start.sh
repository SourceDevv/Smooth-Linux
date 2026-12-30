#!/bin/sh
# Start the nest; `. ./env.sh` then talks to it. Stop it with ./stop.sh.
N=$(dirname "$(readlink -f "$0")")
mkdir -p "$N/run"; chmod 700 "$N/run"
rm -f "$N/session.env"
env -i PATH="$PATH" HOME="$N/home" XDG_CONFIG_HOME="$N/home/config" XDG_DATA_HOME="$N/home/data" XDG_STATE_HOME="$N/home/state" \
  XDG_RUNTIME_DIR="$N/run" XDG_CURRENT_DESKTOP=KDE XDG_DATA_DIRS=/usr/share LANG=C.UTF-8 \
  DBUS_SYSTEM_BUS_ADDRESS=unix:path=/nonexistent PULSE_SERVER=invalid \
  KWIN_WAYLAND_NO_PERMISSION_CHECKS=1 KWIN_SCREENSHOT_NO_PERMISSION_CHECKS=1 \
  setsid dbus-run-session -- sh -c '
    env | grep -E "^(DBUS_SESSION_BUS_ADDRESS)=" > "$0/session.env"
    exec kwin_wayland --virtual --width 2560 --height 1440 --output-count 2 --socket nest-screens --no-lockscreen' "$N" > "$N/kwin.log" 2>&1 &
echo $! > "$N/nest.pid"
sleep 3

# Source me. Fails closed: without the nest's own bus nothing can reach the real session.
N=$(pwd) # in.sh goes to this folder first
export DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent DBUS_SYSTEM_BUS_ADDRESS=unix:path=/nonexistent PULSE_SERVER=invalid
export WAYLAND_DISPLAY=nest-screens XDG_RUNTIME_DIR="$N/run" XDG_CURRENT_DESKTOP=KDE
export HOME="$N/home" XDG_CONFIG_HOME="$N/home/config" XDG_DATA_HOME="$N/home/data" XDG_STATE_HOME="$N/home/state"
unset DISPLAY XAUTHORITY SESSION_MANAGER
if [ -s "$N/session.env" ]; then export "$(head -n 1 "$N/session.env")"; else echo "no nest running" >&2; exit 1; fi

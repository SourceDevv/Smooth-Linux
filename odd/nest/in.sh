cd "$(dirname "$(readlink -f "$0")")"; . ./env.sh || exit 1
case "$DBUS_SESSION_BUS_ADDRESS" in *"/tmp/dbus-"*) ;; *) echo "not the nest bus"; exit 1;; esac
"$@"

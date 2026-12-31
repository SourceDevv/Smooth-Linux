# Volume and brightness without plasmashell

Step 2 of `odd/next-session.md`. Outcome: no code was needed.

- `/org/kde/osdService` is called on `org.kde.plasmashell`, the name of the whole of plasmashell. Two programs cannot hold it, and `plasma-plasmashell.service` (`Type=dbus`, `BusName=org.kde.plasmashell`) could not start again while the shell held it. So the shell does not take it.
- The bus shows a call to a monitor even when nobody owns the name it is sent to. Checked with dbus-broker on the real session (a made-up interface) and with dbus-daemon in the nest.
- In the nest, with no plasmashell, `volumeChanged 40 100` showed the capsule.
- The volume keys belong to kded6 (`audioshortcutsservice`) and the brightness keys to powerdevil, so both stay without plasmashell. Not checked with real keys and Plasma off.

Risk: none

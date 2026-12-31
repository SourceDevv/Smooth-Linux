# Pill order

Objective: the pills of a group can stand in any order, chosen in Reorganize; the island's hiding is as easy to find as the others'. Branch: `feat/pill-order`, on `feat/setup-window`. Delivery: one PR into `main`. Tests: `cargo test --offline`.

## Specs

- S1: "The dynamic island should also get hidden too, same as a pill, customizable if always-hide, always show, etc." The island follows its "Hide island" choice (Always visible, When covered, Auto-hide) alone, in a group and joined to the bar.
- S2: "letting the user re-organize the pills in a specific order (For example, if i have on the top left the time, system tray, and dynamic island, and i want the dynamic island to sit in the middle of the system tray and hour, i should be able to)." In Reorganize a pill can be dropped between any two pills of a group, or at either end, the taskbar included.
- S3: The order is kept in the config, one rank for each pill. A config without them, or with equal ranks, gives today's order (desktops, clock, taskbar, system, usage, temperatures, island).
- S4: The arrows of the toolbar and the keyboard move one step inside the group first, and to the next spot from its end. Reset brings back the default order; Cancel the order before.
- S5: While a pill is dragged the others make room where it would land.
- S6: Everything that goes by who is beside whom follows the order: the capsules, input and blur regions, hide stagger, panels and menus, sizes and magnification.
- S7: "adding some "grouping" functionality, where i would group pills in different positions (For example, all screen top pills) and modify their behavior (Mouse in top, Show them all at once instead of separating left top, center, and right top)". Each pill has a "Together" toggle in Reorganize, off by default. The ones that have it, on the same edge, show and hide as one group wherever they stand on it.
- S8: While such a group is away, the pointer anywhere along that edge of the screen brings all of it.
- S9: Changing "Auto-hide" of a pill in such a group in Reorganize changes it for the whole group.

## Tasks

- T1 (S2-S6): stored order, layout, Reorganize, tests, README. Route: delegated to `coder` (user's standing rule).
- T2 (S1): try the hiding in the nest, fix what does not work, make the choice easy to find. Route: inline.
- T4 (S7-S9): the group, tests, README. After T1. Route: delegated to `coder`.
- T3 (last): try the order and the group in the nest; install; PR, merge, clean branches.

## Log

- L1 (2026-12-31), the user: "The dynamic island should also get hidden too, same as a pill, customizable if always-hide, always show, etc. Also, could be nice to add a little QoL Change to the reorganization of the screen, by letting the user re-organize the pills in a specific order (For example, if i have on the top left the time, system tray, and dynamic island, and i want the dynamic island to sit in the middle of the system tray and hour, i should be able to). After that, Commit, push it and do all the merges to main, clean branches."
- L2 (2026-12-31), the user: "Also, i was thinking about adding some "grouping" functionality, where i would group pills in different positions (For example, all screen top pills) and modify their behavior (Mouse in top, Show them all at once instead of separating left top, center, and right top)"
- Decision: one group per edge, made of the pills the user marks, not named groups. Assumption: that covers "all screen top pills" and any part of them.
- Evidence: T1 `1b09b84`. T2: the hiding already worked (alone, with the clock, when covered); it was only on the Island page, so every "Hide" row is now on one "Hiding" page. T3, T4 tried in the virtual session: the example of L1 dragged and saved; four pills over the whole top edge called from an empty part of it, crossing to a far pill, a maximized window, a click that frees the edge. Found and fixed there: a pointer unplugged on the edge left the group out.

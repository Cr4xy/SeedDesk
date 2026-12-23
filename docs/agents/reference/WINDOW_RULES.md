# Window rules

Sets initial placement for a program's new top-level windows when identity is known at map time. Rules are `PersistentState.window_rules` (max 32), applied by [`window_rules.rs`](../../../crates/seeddesk-desktop/src/desktop/window_rules.rs), and edited only by Settings' **Window Rules** page.

## A rule

- `program`: [`PinnedProgram`](../../../crates/seeddesk-desktop/src/desktop/menus.rs), the key the bar groups windows by (`window_program`): `{"declared": app_id}` (Wayland `app_id` or X11 `WM_CLASS`) or `{"own": id}` (SeedDesk apps whose windows declare nothing).
- Optional fields (defaults omitted when written): `desktop` (1–10), `display` (broker's stable connector name, e.g. `card0-DP-1`), `placement` (`usual`, `floating`, `maximized`, `left`, `right`, `top-left`, `top-right`, `bottom-left`, `bottom-right`), `keep_above`.
- Invariants: a rule must change something, programs are distinct, and saved desktops with unusable rules are refused by `validate_private_state`.

## When a rule applies

- `settle_window_rules` runs in the per-request migration pass after `settle_arriving_windows` and before `settle_tiling`.
- Decided once on first map and remembered in `GenerationState.ruled_windows` for as long as the window lives: apps setting `app_id`/`WM_CLASS` post-map miss rules permanently (already settled on map). Client minimum sizes or post-map maximize/fullscreen requests can also override initial ruled placement.
- Decided without a rule: dialogs (windows with a parent; follow parent), drop-down terminal and camera inset (placed by their own modules), windows without program identity at map time, and anything while the lock screen stands.
- Missing `ruled_windows` in `GenerationState` (older generation, or none) marks every live window decided so a reload or newly added rule moves no already-open window.
- Applying: `move_window_to_desktop`; connected non-mirroring display re-centres window in its work area unless already there (absent display changes nothing); non-`usual` placement adds window to `GenerationState.floating` on split/scrolling desktops; snap placement uses `place_window_in_slot` on the screen the window stands on; `keep_above` sets the membership flag and restacks.

## The `window_rules` service

Routed only for an authenticated Settings launch (`portal_shell.rs`):

- `{"operation":"query","service":"window_rules","version":1}` -> `{"result":"window_rules","version":1,"rules":[…],"maximum":32,"programs":[{"program","name","open"}],"displays":[{"name","connector","primary"}]}`
- `"operation":"set","rules":[…]` -> same reply, or `{"result":"unavailable","version":1,"reason":…}` with nothing changed.
- `programs`: every program with a mapped top-level window (`open: true`) and every rule-named program, each with its bar name when known.
- `displays`: connected non-mirror displays in desktop order.

## Rule by example, tests, and startup

- Window menu's **Always open this program like this** check row (`toggle_window_rule`): forgets the program's rule if one exists, otherwise saves a rule from the window as it stands: `desktop` (unless on every desktop), `display` (while >1 non-mirror display connected), `maximized`/`floating`/filled snap slot, and `keep_above` (a scratchpad window's own, not the scratchpad's). Moves no window.
- Tests: `crates/seeddesk-desktop/src/tests/window_rules.rs` covers desktop, display, floating, slot, and keep-above placement, applying once, windows open before rules, waiting for a window to map, the service, saved-state validation, and `window_rule_example_tests` (example toggle).
- Settings lists auto-start windows apart from the rules, in **Startup Applications → Startup windows**; see [STARTUP_ARRANGEMENTS.md](STARTUP_ARRANGEMENTS.md).

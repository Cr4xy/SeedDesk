# Desktop and launcher shortcuts

- Settings → Keyboard → **Desktop shortcuts** lists every [desktop action catalogue](DESKTOP_ACTIONS.md) entry, registered app, and installed entry, one line each with its keys, grouped by the row's language-neutral `group` (`commands`, `window`, `desktops`, `capture`, `session`, `desktop-settings`, `places`, `programs`, `bar`, `fixed`).
- Search, **Assigned keys**, and the group filters narrow it; the chosen line's buttons stand in the panel under the list. **Change…** opens the shortcut editor; **Press shortcut** captures a combination, **Save** applies staged choices together, and **Cancel** discards them.
- The fixed `shutdown` row (`session`) carries the `Super+Escape` Ask/Immediate/Off choice. The tab reads its rows again only while a save waits for its receipt; **App shortcuts** polls application status.

## Defaults and binding resolution

- Actions with a default key: Open SeedTerm, `dropdown-terminal`, File Explorer, Mutator, Task Manager, Close window, Lock, Show keyboard shortcuts, `clipboard-history`, `emoji`, `camera-*`, `scratchpad`, `scratchpad-send`, `tab-group`, `next-tab`, `previous-tab`, dictation (`Super+H` held, `Super+Shift+H` to start and finish; [DICTATION.md](DICTATION.md)), Print's capture, `resize`, `float`, `arrangement`, `desktop-N`, `move-desktop-N`, `arrange-*`, `display-*`, `focus-*`, `swap-*`, and `bar-N`; every other catalogue action, place, and saved command starts unbound.
- Defaults keep their physical positions. A rebound window/desktop/bar action runs its declaration's own desktop, direction, or position through the catalogue, never one read from the key. Resize mode's own arrows, Tab, Return, and Escape stay physical keys.
- Captured bindings use base symbols from the accepted XKB layout/group (`Ctrl+Y` follows Y across US/German layouts). Shift is explicit; Caps Lock does not change identity. Physical key capture is unavailable.

## Fixed shortcuts

- Broker-owned (permanent escapes; cannot be rebound or displaced): `Super+W`, `Ctrl+Alt+F1–F12` (where seat VT switching is available), and `Ctrl+Alt+Shift+E`.
- Generation-owned (cannot be rebound in Settings; require a live generation and pause during confirmation or PolicyKit input shields): accessibility, [keyboard capture](SHORTCUT_CAPTURE.md), input method, `Alt+Tab`, `Super+Escape`, `focus-bar`, hardware and media gestures, and the lone `Super` tap (opening the menu; displaced by Sticky Keys). Orca preempts keys it consumes when enabled.

## Launchers, reservations, and state

- Each launcher has one exact registered/installed target and launches once per fresh press, without a portal session or global-shortcut permission. Missing targets stay visible and reserved while enabled, warning instead of choosing another app.
- **Disable** releases keys; **Remove binding** forgets. Arbitrary commands are saved commands (`command-N`), split into argv without a shell; see the catalogue document. Shell snippets are unsupported.
- Enabled desktop and [application assignments](APPLICATION_SHORTCUTS.md) share reservations, including closed apps. **Reassign** stages both sides atomically; cancellation writes neither. Edits refuse to overwrite newer choices; **Restore default** refuses conflicts. Conflicting/layout-unavailable choices remain visible and inactive.
- Live choices apply after **Save**; **saving** remains until the exact durable receipt. Failures/uncertainty stay visible; another binding edit retries the live choices.
- Accepted reload preserves preferences/pending receipts; rejected reload preserves the working generation and clients. Lock/other input owners prevent ordinary dispatch; Lock remains reachable in ordinary modals and cancels capture.

## Start overview and references

- **Super+K** (`keyboard-shortcuts`, rebindable) opens Start's **Keyboard shortcuts** heading, and closes Start when it already stands there, as `Super+V` does for clipboard history. It lists every enabled desktop binding a press reaches now (no conflict, available in the current layout), read from the same cached resolution dispatch uses: catalogue entries in catalogue order, then program launches.
- Each row shows the keys the current layout prints without Settings' "(key position)" note; Enter runs what the keys run. Typing matches names, places, and keys (`super+l`). Bindings whose program is missing, fixed gestures (`Alt+Tab`, the `Super` tap, accessibility, hardware and media keys), and broker shortcuts are not listed, since nothing in a list can run them.
- Start's action search rows show the same keys; on this heading the keys are also part of a row's accessible name. Rows are rebuilt when resolved bindings change, adopted at settlement like saved commands.
- The terminal action opens SeedTerm; folder-specific requests keep their folder and new tabs use SeedTerm's documented folder behavior. See [Default applications](DEFAULT_APPLICATIONS.md) and [binding policy](../../../crates/seeddesk-desktop/src/desktop/desktop_shortcuts.rs).

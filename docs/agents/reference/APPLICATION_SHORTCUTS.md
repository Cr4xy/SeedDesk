# Application global shortcuts

- Compatible apps use `org.freedesktop.portal.GlobalShortcuts` version 2 on their private bus ([portal contract](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.GlobalShortcuts.html), [XDG trigger syntax](https://specifications.freedesktop.org/shortcuts/latest/)).
- New actions start unbound; **Use suggestion**, **Press shortcut**, or **Leave unbound** stage choices, and **Save** applies them together. Capture preserves [permanent desktop shortcuts](DESKTOP_SHORTCUTS.md).
- Settings → Keyboard → **App shortcuts** lists approved application actions: Change, Enable, Disable, and Forget permission work while apps are closed, and Refresh discovers new actions. `ConfigureShortcuts` opens that app's section in existing Settings, starting Settings only when necessary; its `application_shortcuts` service answers Settings alone.
- Enabled assignments reserve keys even while the app is closed; disabling releases them. Reassign atomically disables the old assignment and saves the new one (cancellation saves neither). Fixed desktop reservations cannot be displaced; layout/generation changes revalidate assignments (conflicts and unavailable keys stay visible but inactive; resolved via accepted XKB layout/group, base symbols, case-equivalent names, modifiers, and Num Lock). Global bindings may still interfere with an app's own shortcuts.

## Ownership and lifetime

- The broker and private-bus daemon authenticate helper/caller as the same launch. Saved permission uses application identity plus action ID; installed entries keep their stable launch identity, preventing generic-launcher permission sharing. For an Asset Repository app, saved shortcuts also record the repository's name beside the app ID and count only for that repository's app (another app taking the same ID is asked anew, and saving replaces earlier rows). Equal unique sender names on separate buses confer no ownership.
- One bound session per app owns delivery; competing instances are refused and must register after it closes. Forget/revoke leaves disabled tombstones (registration cannot revive permission; new IDs need approval). Saved assignments never launch apps.
- Owner/session loss or broken/full subscriptions retire live delivery; elapsed time or reconnect cannot prove ownership. Connections and windows survive replacement. Overlapping keyboards yield one first press/last release; input ownership changes end held actions and require a fresh press. Accepted reload carries registrations separately from permissions; a rejected candidate cannot mutate working held state.
- Limits: 8 desktop-wide sessions, 32 actions per registration, 128 saved actions, and 128 queued events, plus packet bounds. Unestablished subscriptions expire; established ones have no inactivity timeout. See [global shortcuts](../../../crates/seeddesk-desktop-input/src/global_shortcuts.rs) and [generation policy](../../../crates/seeddesk-desktop/src/desktop/application_shortcuts.rs).
- [Desktop and launcher shortcuts](DESKTOP_SHORTCUTS.md) share reservations/capture with separate ownership and lifetime.

## Verification

- Deterministic tests cover policy and transport behavior. Run the machine-level smoke test with `make test-vm VM_MODE=desktop VM_CASE=application-shortcuts`; it covers public buses, Settings, keyboard delivery, and VT transitions.

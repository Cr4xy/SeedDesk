# Settings

One window of searchable desktop settings grouped under Personal, Devices, Connections, and System; catalog in [`src/page.rs`](../../../apps/settings/src/page.rs).

**Mouse & Touchpad** — Desktop defaults: pointer acceleration off, neutral pointer speed. **Mouse & Touchpad** enables acceleration per supporting device; explicit choices override the default only for that device and follow its serial, or its connection when the serial is known shared. The desktop records up to 64 shared identities (oldest first) seen across two connected devices; when full, it drops the oldest entry held by no connected device and never refuses any other device. When only that history refuses the selected device, the page replaces **Reset this device** with **Forget device history** (also in the command sheet whenever anything is remembered). Forgetting keeps all choices, clears the full-history mark from an earlier desktop, and re-records only collisions among connected devices.

**Fun** (Personal, beside Appearance) — Form over appearance preferences, read/saved on the newest revision via `pages/saved_appearance.rs` (like Accessibility). Lists `groups()` (`pages/fun/model.rs`) in order, each heading its `Section`s (one effect per section, its rows, and the change a press saves). Add an effect as a group section (Pointer: `pages/fun/pointer/mod.rs`), or a new kind of fun as a new group:
- **Pointer — Swing** (`pointer_swing`): desktop declares `CursorSwing`, played by broker (`crates/seeddesk-desktop/src/desktop/cursor_swing.rs`, `crates/seeddesk-core/src/cursor_swing.rs`). Stilled by Reduce motion, session's screen-effects switch, `ScenePlane::Exclusive`, and credential prompts (while Mutator windows, open cards, Settings pages, sensitive fields, and ordinary shell dialogs leave Swing, Falling asleep, Dizzy, Comet tail, and Companion running).
- **Pointer — Falling asleep** (`pointer_sleep`): desktop declares `CursorSleep` (`crates/seeddesk-desktop/src/desktop/cursor_fun.rs`); broker owns the idle clock and plays sag, tilt, and `"Zzz"` particles (`src/compositor/cursor_fun.rs`, `crates/seeddesk-core/src/cursor_fun.rs`), waking the pointer on any received motion, press, or wheel turn.
- **Pointer — Dizzy** (`pointer_dizzy`): desktop starts `CursorDizzy` when a shake growing the arrow three-quarters of the way (`cursor_policy.rs`) starts shrinking back; broker circles stars around the live tip.
- **Pointer — Comet tail** (`pointer_comet`): desktop declares `CursorComet` burning in the typing sparks' fire; broker draws tail and sparks along positions the pointer actually traversed.
- **Pointer — Companion** (`pointer_companion`: on/off, normal or `1.5x` size): desktop declares `CursorCompanion` seated on the current tip pointer's shoulder (`crates/seeddesk-desktop/src/desktop/cursor_companion.rs`); broker simulates the Sproutling into the live pointer only, never captures (`crates/seeddesk-core/src/cursor_companion/`, `src/compositor/cursor_companion.rs`). Declared only while pointer flair may move (not under high contrast, Reduce motion, Screen effects off, lock screen, or credential prompt).
- **Windows — Hang and swing** (`window_fun`, `WindowFun`) & **Throw**: desktop simulates swing with the same physics, sending broker a turning deformation on the window's track (`crates/seeddesk-desktop/src/desktop/window_physics.rs`). **Throw** runs in that module on fast-drag release (edge snaps, tiles, and camera inset keep their drops), playing a translation track whose `catch` area routes a press on the flying window to the desktop to stop it. Stilled by Reduce motion, Screen effects off (including `Ctrl+Alt+Shift+E`), high contrast, lock screen, and credential prompts.
- **Keyboard — Typing sparks** (`pages/fun/keyboard/`, `typing_sparks`): two switches (streak counter enabled only beside sparks). Desktop emits them from the broker-observed caret after a key moves it (`crates/seeddesk-desktop/src/desktop/typing_sparks.rs`; sources/limits in `MAGNIFICATION_FOLLOW.md`).

**Language & Region** / **Date & Time** — Regional date, time, and number formats; new profiles inherit the [login session's region](TIME_REGION.md#defaults-and-persistence) if supported, else the bar clock keeps `DD.MM.YYYY` and 24-hour time. **Date & Time** controls system clock and time zone; manual entry uses `YYYY-MM-DD HH:MM:SS` regardless of display preferences.

**Executable & crates** — One executable owning shell, catalog, page factory, and background network-warning policy. Private workspace crates: `seeddesk-settings-ui` (`apps/settings/crates/ui`: page contract, forms, tabs, localization); `seeddesk-settings-input` (`apps/settings/crates/input`: keyboard, pointer, tablet, gesture); `seeddesk-settings-connections` (`apps/settings/crates/connections`: network, Bluetooth, network activity, screen sharing). Other pages live in `apps/settings/src/pages/`. Private library mappings retain application window tests alongside their targets; common UI changes also select both page-family suites.

**Protected pages & host card** — `PageId::protected` marks pages handling credentials, access, privacy, trusted software, or system administration. Protected pages and every close/navigation question apply embedded Original appearance to the entire window (sidebar, keyboard focus, command menus, inspection, pointer targets), including hidden protected pages laying out on backend answers. Explicit font/contrast preferences carry through; a sound switch edits the actual preference snapshot so it cannot save the temporary style as chosen theme. Settings supplies local page/question identity in `Application::host_card`; the shell reads it after dispatching queued input, dismisses prior-page menus, sends only decision presence over Wayland, and submits it with a complete buffer (keeping the old identity during a selection hold or failed redraw). Frames use the window buffer without an independent scene. Settings ignores activations until submitted identity matches its current decision.

**Native controls & workers** — App-only shared crates under `crates/apps/` (`seeddesk-app-bluetooth`, `seeddesk-app-obex`, `seeddesk-app-network-manager`) own service observations, native clients, and admitted work without Settings presentation dependencies. Service messages cross as unrendered `seeddesk-locale::message_value` descriptors bound to Settings' catalog. Pages hold completion receivers with an injected window wake so hidden pages drain via the shell's existing poll. `RunWorkers` lives outside the window and finishes retained work after it returns. OBEX helper dispatch runs before ordinary window/private-bus startup using the same executable image.

**Other window pages**
- **Accessibility** & **Asset Repositories** (forms like Language & Region): Asset Repositories lists configured repos with status (cloning, ready, failed clone/fetch), adds by address + optional branch, and removes entries. New repos default to **External** (hermetic clone; nothing builds or runs until the person reviews permissions and explicitly approves a commit); **My development repository** (`CoDev`) consents to automatic build/run. List: `~/.config/seeddesk/app-repositories.json`; clones maintained by running Mutator (`docs/agents/reference/ASSET_REPOSITORIES.md`).
- **Fingerprints**: form over installed fingerprint service and reader; lists every finger, marks account-enrolled ones, enrolls a chosen finger (reporting each reader prompt), deletes one, cancels enrolment. Service keeps fingerprints; page changes nothing about computer sign-in.
- **Account & Keyrings**: Account changes signed-in display name/picture via AccountsService and Unix password via installed `passwd`. Keyrings manages items without ever requesting or sending a keyring password ([Account settings](ACCOUNT_SETTINGS.md)).
- **Graphics**: selects whether the broker draws with the fastest adapter (default) or power-saving one via `seeddesk/graphics.json` in config dir; applies on next SeedDesk start (single-adapter computers note no effect; [GPU_SELECTION.md](GPU_SELECTION.md#power-saving)).
- **Firmware**: form over system-bus `fwupd` showing updatable devices, installed firmware, newest catalogue update (notes, size), and last outcome. **Check for updates** runs `fwupdmgr refresh --force` and **Update to …** runs `fwupdmgr update <device>`, both with `--json` (no terminal prompts); `fwupd` downloads, checks signatures, and asks polkit for the password. Re-checks `fwupd`'s offered release version immediately before invoking `fwupdmgr update <device>` and refuses if changed (`fwupdmgr update` is not atomically version-pinned against concurrent metadata refresh). Shows `fwupd` progress and D-Bus device prompts while running, then reports when restart/shutdown finishes the update. Settings never downloads anything.

Every page opens lazily on first display (skipping sound server, NetworkManager, BlueZ, CUPS, and keyring connections at startup) and keeps state while another is shown.

## Opened on a page

Triggered by bar buttons (network, Bluetooth, sound, microphone, keyboard), **Change background**, clock panel's **Date and time...**, GlobalShortcuts portal shortcut-config requests, and clicks on this app's warnings. Brings existing Settings window to front (switching virtual desktop or restoring from put-away); launches only if none exists.

Target section arrives via desktop `app_activation` (`docs/agents/reference/SYSTEM_STATUS.md`), subscribed by `apps/settings/src/activation.rs` while open:
- catalog page/tab section in [`src/page.rs`](../../../apps/settings/src/page.rs);
- `network-activity` (Network **Network activity** tab) vs `network` (**Connections** tab);
- `outputs` / `inputs` (Sound tabs) with sound server sink/source name to reveal;
- `shortcuts` (Keyboard application shortcuts) at the requested application identity.

Shows the page, clears half-typed search, and focuses the page. Unknown sections are no-ops; absent sound devices are not selected.

## Network configuration

**Network → Connections → Profiles and settings** manages saved profiles, new connections, WireGuard import, and proxy preferences; **Back to connections** returns to device view keeping drafts.

Uses system NetworkManager. Saved profiles appear separately from devices and active connections, including profiles unreadable by this account. Selecting edits that exact profile (never creates a replacement from the device's current address summary).

Supported edits: name, automatic connection, IPv4/IPv6 automatic/manual/disabled addressing, multiple CIDR addresses, gateway, DNS servers/search domains, automatic DNS, routes, route metrics, default-route preference. Saving writes the profile; reconnecting the selected profile is a separate action applying saved config; both require system authorization. Requires NetworkManager 1.44+ with profile version checks; external changes require reload. Unsupported addressing methods/representations stay read-only; unedited fields are retained.

New profiles: Ethernet, hidden/visible personal Wi-Fi, native WireGuard, secured hotspots on AP-capable Wi-Fi devices. WireGuard import accepts the supported subset and refuses executable hooks and unsupported options. No OpenVPN import (use `nm-connection-editor` or `nmcli connection import type openvpn file FILE`; saved profiles appear normally), no VPN username/password field, and no VPN password prompt answers (set both in `nm-connection-editor`). Existing VPN profiles use NetworkManager's own plugin support. New profiles start with automatic connection disabled and must be started explicitly. Starting a hotspot asks about disrupting Wi-Fi on the same radio. Stopping targets that exact active connection.

IP-only edits read no saved secrets and keep authentication sections and credential flags intact. Enterprise authentication keeps its existing editor. New connection credentials stay in dedicated forms and NetworkManager; errors never print them. Failed edits retain drafts. Interrupted operations may have succeeded, so Settings keeps known receipts and requires review/refresh rather than auto-retrying writes or claiming rollback. Switching pages/tabs or closing Settings with unsaved work prompts save/discard/keep editing; an admitted save must finish before leaving.

Proxy preferences are per-account and independent of NetworkManager (normally `~/.config/seeddesk/proxy.json`):
- **Environment** keeps existing env proxy behavior; **Direct** ignores it; **Manual** sets separate HTTP/HTTPS proxies and optional host/IP/CIDR bypass rules.
- Endpoints are credential-free `http://host:port`; HTTPS uses CONNECT then destination TLS. Blank endpoints connect directly; loopback always bypasses manual proxies.
- Supported SeedDesk apps snapshot on HTTP client creation (reopen app for existing connections); browsers and system services keep their own preferences.
- Unsupported: PAC/WPAD, SOCKS, proxy passwords, TLS to proxy itself.

## Network activity

**Connections** controls NetworkManager; **Network activity** offers independent switches for desktop automatic update and security checks (each off until enabled), stating contacted services, cadence, credential usage, and Mutator's separate provider usage choices. Saved per desktop account with every switch recorded; takes effect at next scheduled check (already-started check may finish). See [Network activity](NETWORK_ACTIVITY.md).

## Bluetooth pairing

See [Interactive Bluetooth pairing](APP_SETTINGS_BLUETOOTH.md) for pairing, connecting, discovery, and validation boundaries. **Forget** asks before removing a device.

## Finding a character

See [Character reference model](APP_SETTINGS_CHARACTERS.md) for Keyboard's **Find a character** model, interface boundary, and Copy.

## The background half

Manifest `background = true` keeps one `settings --seeddesk-background` running all session (window or not, opening no window). Watches NetworkManager on the Network page's thread (`apps/settings/src/pages/network/watch.rs`) and writes networking state to `~/.local/state/seeddesk/warnings/settings.json` (`apps/settings/src/pages/network/warn.rs`):

| Key | Raised when | Standing after |
| --- | --- | --- |
| `no-manager` | NetworkManager not answering | 60 s |
| `offline` | Machine on no network | 180 s |
| `portal` | Network wants sign-in | 120 s |

`offline` detail: *Open Network in Settings to connect one*. Every row names `network` so clicking opens Network. Single-instance lock: `${XDG_STATE_HOME:-~/.local/state}/seeddesk-settings/half.lock` (a second instance exits immediately).

## A picture to make the background

Manifest `open_path = true` accepts one optional picture path. File Explorer's **Set as desktop background** and **Open with...** pass it; Appearance imports and applies it as desktop background.

## Keyboard

- Ordinary launch focuses search: type a setting name; **Up**/**Down** walk results; **Enter** opens highlighted; **Escape** clears search then focuses page; **Tab** focuses page immediately.
- **Ctrl+F**: focus search.
- **Ctrl+Page Up** / **Ctrl+Page Down**: previous / next page.
- **Ctrl+Tab** / **Ctrl+Shift+Tab**: next / previous tab of multi-tab pages (e.g., Network).

## Structure

[`crates/ui/src/page.rs`](../../../apps/settings/crates/ui/src/page.rs) (page interface), [`src/page.rs`](../../../apps/settings/src/page.rs) (catalog), [`src/pages/mod.rs`](../../../apps/settings/src/pages/mod.rs) (page construction).

Sound page draws every device a driver offers over the device-controls channel beside the sound card on the same USB device (`src/pages/sound/hardware.rs`, [DEVICE_CONTROLS.md](DEVICE_CONTROLS.md)); knows no device-specific protocol.

## Tests

From the app directory, `make test` (`make test-all` alias) runs formatting, Clippy, and declared unit targets including private page libraries; `make build` builds the release payload separately. Native Bluetooth, OBEX, and NetworkManager libraries have separate shared test jobs and locked workspaces.

Fixtures: Date & Time keeps its private D-Bus fixture under this app's `tests/`; Network uses [the native fixture](../../../crates/apps/seeddesk-app-network-manager/tests/nm_fixture.py); Sound page device-controls tests run their own driver over a socket in a scratch directory.

`performance.json` declares `settings.mouse-frame` and `settings.mouse-motion`: retained binary's `input_performance` wrappers call [`crates/input/src/mouse/performance.rs`](../../../apps/settings/crates/input/src/mouse/performance.rs). List with `python3 scripts/performance.py list settings`; execution in [PERFORMANCE_HARNESS.md](PERFORMANCE_HARNESS.md).

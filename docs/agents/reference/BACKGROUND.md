# Background requests and login startup

Supported applications can request background approval, report status and ask to start at the next SeedDesk login. Inspect or withdraw choices in Settings → **Startup Applications**.

## Supported callers

Requests require the broker's registered principal: exact retained executable in its verified launch domain, live caller incarnation and private-bus owner. Names, parent handles and matching executables outside that launch confer no authority. Unattested installed-native, terminal-descendant, Flatpak and nested sandbox callers are refused without an instance-only fallback. `X-Flatpak` metadata does not attest a live sandbox, and a registered native domain does not imply sandbox confinement.

## Public interface and decisions

- [`org.freedesktop.portal.Background` version 2](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.Background.html) provides `RequestBackground(parent, options)` with a standard owner-bound Request. Its directed Response reports background approval and effective login startup separately; approval alone never confirms startup registration.
- `SetStatus` replaces that live owner's untrusted status (single-line, max 96 Unicode characters); request reasons have a 256-character single-line limit. Neither text is interpreted as a command or proves process health/lifetime.
- `Request.Close` ends without Response; caller/bus loss withdraws pending interaction and status. Cancellation before write submission changes no saved choice; after submission, the save may complete and is preserved. Saved startup succeeds only after the exact tagged durable receipt. Version 2 does not promise general sandbox compatibility or enforcement of windowless-process lifetime.
- Remembered background choices govern the verified principal; per-run choices belong to the live owner. Denial/revocation removes permission and status without killing or freezing an unrestricted native program.
- Startup approval updates only that principal's portal-owned desktop preference using its approved parameterless default launch recipe. Unsupported command lines or D-Bus recipes leave startup false independently of background approval. Approval never launches immediately and creates no desktop file/icon. Changing an existing registration needs local confirmation and its own durable receipt; a changed recipe cannot silently inherit different launch approval.
- Disabling startup affects only that principal's portal record; ordinary XDG entry toggles, other desktops and running processes remain separate.

## Startup behavior and lifetime limits

Records use the existing [startup machinery](AUTOSTART.md) (XDG precedence/conflicts, duplicate evidence, once-per-real-session accounting). New approval takes effect next actual session; refresh, rescan and either kind of generation reload never repeat startup, and manual start is separate.

When executable evidence cannot establish duplicates, use **Start a separate instance at next login** to approve that explicit choice; confirmation saves the managed recipe and separate-instance mode together. Known XDG conflicts still veto launch; names/artifact metadata cannot identify arbitrary aliases.

Generation replacement preserves applications and windows. Leader exit does not prove descendants ended, and last-window closure does not kill processes. Manifest background halves/jobs are separate features and must not become a second startup loop or permission supervisor. Full sandbox lifetime enforcement needs separately approved policy and exact contained-domain observation/control.

## Retained state and validation

Choices/recipes use the atomic desktop store (within the 64 KiB desktop document); status, reasons and owners are transient, and status/input/observation writes no preferences. Original 120-second request deadlines survive queuing, and bounded owner-loss fences prevent stale calls restoring revoked authority. With no pending work there is no timer or process scan; completion polling runs only while work is outstanding.

Policy admits 16 pending app calls, 4 Settings confirmations and 32 remembered principals. Further owner, queue and fence bounds live in [background policy](../../../crates/seeddesk-portal-policy/src/background_policy.rs) and [public transport](../../../crates/seeddesk-portal-service/src/portal_dbus/background.rs). These are design bounds, not measured CPU/memory/latency.

Deterministic Rust, private-bus, HeadlessSession and Settings tests cover caller scope, cancellation, recipes, writes, duplicate accounting and reload.

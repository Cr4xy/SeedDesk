# Application startup and Startup Applications

Settings → **Startup Applications** shows selected entries, commands, results, and duplicate evidence. Each has three SeedDesk-only choices:
- **Start once across my desktops** (default): skip an identified running instance, launch a supported command when none is found, and leave uncertainty for a decision.
- **Start separately in SeedDesk**: attempt one launch next session even when observed elsewhere; the application's own singleton behavior still applies.
- **Disabled in SeedDesk**: skip here without changing another desktop or process.

**Desktop tool** marks a bar, dock, launcher, or screen recorder so it starts able to list windows, draw panels/overlays, and copy the screen without asking. Every other entry (however found or started) asks the first time it reaches for one of those tools, keeping the answer for the entry (`PersistentState.autostart_tools`) across launches and logins. The question and screen-copy indicator name the entry. Indicator Stop revokes screen copy for the running launch (marked or not) and forgets any kept prompt answer for an unmarked entry so it asks again; **Desktop tool** entries stay pre-approved on future launches and logins until unchecked in Settings. A terminal entry gets no more than its terminal. Settings saves the mark with the version 3 `tools` request against the entry incarnation it showed.

**Start now…** requires confirmation and requests another launch even for disabled or uncertain entries, without activating companion windows; D-Bus launches use a fresh private bus. Session-specific windows/tray features may require a separate instance; a shared service's presence does not prove all features work here.

**Refresh** normally rereads results; **Rescan** also observes entries, processes, and services. Once the initial startup decision is made, later scans do not start newly discovered entries, and changing a choice does not itself launch an entry. Successful/rejected reloads, previews, and command exit preserve once-per-session attempts (no restart loop); if desktop-worker failure loses that ledger, automatic startup stays suppressed for the remaining login, including separate entries (**Start now…** remains available).

[Background portal](BACKGROUND.md) approvals use this machinery with separate records; ordinary entry choices do not create/remove them. Policy lives in the generation; the broker owns processes/windows and supplies bounded authenticated read-only process facts (broker contract changes require landing and Restart SeedDesk). See [autostart policy](../../../crates/seeddesk-desktop/src/desktop/autostart.rs).

## XDG entries

Discovery follows [XDG Autostart](https://specifications.freedesktop.org/autostart/latest/) and [Desktop Entry launching](https://specifications.freedesktop.org/desktop-entry/latest/exec-variables.html). User files precede ordered system files. Case-sensitive filename precedence includes unreadable/Hidden overrides; NoDisplay does not suppress startup; OnlyShowIn/NotShowIn use exactly `SeedDesk` (malformed/contradictory lists refuse); TryExec must resolve. Launch supports quoting, field codes, Path, Terminal through the configured terminal, and standard DBusActivatable identity; removable-media autorun is absent.

Defaults are `~/.config/autostart` and `/etc/xdg/autostart`. Broker `XDG_CONFIG_HOME` and `XDG_CONFIG_DIRS` values are forwarded without borrowing another desktop's environment. Discovery uses only absolute paths in directory order; executable lookup includes `~/.local/bin`.

## Duplicate evidence and limits

Observation reads the current user's processes and conventional/observed/private buses, querying daemon names/ownership only and never calling or activating apps. Missing optional companions are normal; unreadable records or unreachable observed buses are unknown, never absence.

D-Bus matching uses the exact desktop service identity. Native command matching requires executable device/inode, name, and complete arguments; replaced binaries still running make absence uncertain. Exact scripts/arguments may match positively; relative scripts, inline code/module names, and changed arguments remain uncertain. Explicit differing `--profile`, `--user-data-dir`, or `-P` values distinguish profiles; names and window titles alone cannot identify applications.

Reliable negative process evidence is limited to direct native executables whose identity remains in their executable/arguments; scripts/wrappers without an owned bus identity need separate-instance approval or manual start. Process-title or executable transitions, profile aliases, abstract/remote buses, unrelated singleton protocols, and companion startup races remain outside detection; systemd unit names are not inferred. See [observation](../../../crates/seeddesk-desktop-applications/src/autostart_observation.rs).

Bounded worker reads keep failures visible. Session-runtime result files survive generation replacement and preserve daemonized children through the normal holder. Command success means command completion, not GUI/application readiness.

## Verification

Deterministic desktop/Settings tests cover discovery, identity, incomplete evidence, manual confirmation, persistence, and migration. The approved process-boundary case runs with `make test-vm VM_MODE=desktop VM_CASE=autostart` and checks launch environment and isolated D-Bus activation.

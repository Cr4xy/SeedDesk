# Sleep as the desktop account

Suspend, Hibernate and Suspend then hibernate are the desktop account's own logind requests (no SeedDesk root service, PolicyKit grant or root-broker route), so host policy decides them—respecting distributions or administrators that disable hibernation or reserve sleep for an administrator. [Rootless power](ROOTLESS_POWER.md) covers shutdown/reboot, brightness and inhibitors.

## Requests and capabilities

`src/compositor/hardware/power_service.rs` asks on its system-bus connection, opened by the broker in its adopted login:

| Mode | Capability | Action |
| --- | --- | --- |
| Suspend | `CanSuspend` | `SuspendWithFlags(1)` |
| Hibernate | `CanHibernate` | `HibernateWithFlags(1)` |
| Suspend then hibernate | `CanSuspendThenHibernate` | `SuspendThenHibernateWithFlags(1)` |

A mode is offered only while its capability answers `yes` and logind introspection lists its action method; `no`, `challenge`, `na`, errors and older logind withhold it with no fallback. Capabilities are asked on the existing five-second poll. Actions are never interactive: no password prompt, no caller-selected target, timer, swap or resume configuration. Flag 1 is `SD_LOGIND_ROOT_CHECK_INHIBITORS`; logind accepts it from the account and already checks other accounts' inhibitors for it.

## Admission, inhibitors and the active login

Before asking, the broker requires the active seat, its held sleep delay and a known inhibitor inventory; any `block`/`block-weak` `sleep` lock outside SeedDesk's own acquisition processes (including the same account's) refuses as inhibited. PolicyKit evaluates the request for the broker's process, so its active local login gets the host's active-session answer. logind checks other accounts' inhibitors and logins against that policy; systemd 255 ignores the calling account's own locks, so a same-account lock taken after the inventory and before the call retains a check-to-call race. Nothing overrides an inhibitor.

`BlockedByInhibitorLock`, `AccessDenied` and `InteractiveAuthorizationRequired` map to inhibited; `UnknownMethod`/`NotSupported` map to unavailable; other errors map to failed. A reply may wait behind other programs' delays: `PrepareForSleep` renews its deadline, and a lost connection fails pending requests and retains the sleep delay while awaiting session protection.

## Broker behavior

Nonblocking replies coexist with `PrepareForSleep` monitoring. All modes retain session/capture/focus protection, delay release, resume renewal and wake-input handling, including while a reply is pending. Bounded queues deliver concurrent results individually. Refusal keeps the lock and programs running.

## Retired root operations

The service does not serve privileged operations 50–55; an installed older broker that still sends them receives the typed refusal for unknown operations, so its sleep requests report failure and its capabilities report unavailable.

## Evidence, costs and installation

Deterministic HeadlessSession tests run the broker against a logind stand-in: refused, failed and deferred requests, every mode's capability, hibernation withheld by `na` and by a `challenge` policy, and protection while a reply is pending. Root fixtures prove 50–55 are refused. No VM case proves the host's live PolicyKit answer or physical resume; existing power VM/headless tests cover their stated paths.

Each poll makes one capability request per mode; each action issues one request on the account connection. Stable broker changes have no Try preview: **Merge untested**, then **Restart SeedDesk** after landing. Run `sudo make run-fast` when host-package work is due. Ordinary builds, automatic merges and Restart never install root components.

Sources: [logind admission](https://github.com/systemd/systemd/blob/v255/src/login/logind-dbus.c), [inhibitor filtering](https://github.com/systemd/systemd/blob/v255/src/login/logind-inhibit.c).

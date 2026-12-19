# Interactive Bluetooth pairing

Settings uses system BlueZ for discovery, pairing, connection, and trust. It installs no privileged helper and stores no pairing codes in config, history, or logs.

Primary BlueZ contracts: [Agent](https://github.com/bluez/bluez/blob/master/doc/org.bluez.Agent.rst), [Adapter](https://github.com/bluez/bluez/blob/master/doc/org.bluez.Adapter.rst), [AgentManager](https://github.com/bluez/bluez/blob/master/doc/org.bluez.AgentManager.rst), and [Device](https://github.com/bluez/bluez/blob/master/doc/org.bluez.Device.rst).

## Supported scope

- A temporary `KeyboardDisplay` agent handles only pairing started on the Bluetooth page — **Pair** (the main button beside an unpaired device) or **Remember**: PIN/passkey input, keyboard-code display, and numeric comparison. Neither action auto-confirms a comparison. **Pair** tries to connect after pairing and trust succeed; **Remember** requests no connection.
- Main device button: **Disconnect** (connected), **Cancel** (connecting); otherwise **Pair** (unpaired) or **Connect** (paired).
- PINs accept 1–16 UTF-8 bytes without control characters; passkeys accept 1–6 ASCII digits (including leading zeros) and return BlueZ's unsigned integer. Displayed codes have 6 digits; keyboard progress updates in the same dialog. Codes/drafts expire with the request; language refresh preserves the current request/draft.
- Incoming pairing and service-permission requests refuse. Settings never asks to replace the default agent, though BlueZ can pick the first agent when none exists; unrelated requests still refuse and closing this connection removes it. This is not a system-wide pairing UI.
- After **Pair** succeeds, Settings rechecks that the attempt's device is still paired on the same powered adapter before setting `Trusted`; an error reply to the trust write reports paired but automatic reconnection unavailable. Cancellation never deliberately unpairs an already-completed device.

## Ownership and responsiveness

- Each attempt owns a fresh authenticated connection, unique agent, and operation identity. Prompts must come from the pinned BlueZ unique owner for the exact selected device; answers also match the current request. Reused paths, new attempts, and replacement daemons inherit no old authority.
- The separate pairing worker dispatches Cancel/Release/replies while waiting on bus/UI/cancellation readiness; displays acknowledge promptly. Revocation retracts wholly unsent frames, or ends the connection after a partial frame. Discovery and status stay responsive, with no polling timer for human answers or writable-socket watch with no output.
- Page departure, a close attempt (including its close question), closing Settings, local cancel/reject, adapter/device loss, disconnect, or daemon loss revoke authority and erase drafts. Losing window focus does not: the dialog and draft stay, an arriving question waits in it, and only answering needs keyboard focus on the Settings window (**Cancel** works either way).
- `CancelPairing` is queued only while this connection's Pair is outstanding; late success grants no trust. Cleanup has a bounded worker deadline and never waits in the live UI loop; retained workers join after it exits. BlueZ may finish Pair or a trust write already in flight during cancellation. Once the worker observes revocation, it removes pending state changes; cancellation promises neither remote forgetting nor undo.

## Connecting

- **Connect**, **Disconnect**, and **Cancel** (offered while connecting; calls `Device1.Disconnect` to request cancellation of the pending Connect) each use a temporary thread and connection with bounded D-Bus calls. Waiting on a device never blocks the status thread or UI.
- Every status-thread call is bounded. Timed polling pauses while the page is hidden; explicit requests and calls already in flight can still cause reads.
- Recognized `br-connection-*`, `le-connection-*`, and `ConnectionAttemptFailed` failures get plain-language messages for Connect, Pair, and Remember, with advice where available; unrecognized failures get generic wording. Refusal logs include BlueZ's error name and text, device address, and object path.

## Radio selection and ordinary controls

- The selected adapter keeps its path and observed service/bus identity through hotplug. Losing it leaves an unavailable selection; another radio is chosen only explicitly, even when just one remains. A selected device must belong to that adapter; reappearance never restores a removed device selection.
- Power, discovery, trust, and forgetting share one worker per open page whose readiness-driven connection opens on demand, separate from the status reader and Connect carriers. It retains 4 calls in flight and bounded pending controls, replacing only an unsent wish for the same control. Replies match their exact serial, owner, and request identity. Setup and calls have deadlines; no click creates another ordinary worker or waits on the window thread.
- Only a successful `StartDiscovery` on that connection grants its adapter lease. Aggregate `Discovering` never makes another window's session stoppable here, and a failed `StopDiscovery` keeps the lease rather than claiming success. Page hide, or `SEARCH_LIMIT` (two minutes) after a successful Start, stops every owned search (including a Start answered late); failed cleanup, timeout, service loss, or closing releases leases by closing the connection. Adapter/session loss signals revoke local ownership. A later explicit action may open a new connection but never replays the old queue.

## Costs and validation boundary

- Pairing uses a worker thread, a connection, and a bounded reply queue; each Connect, Disconnect, or Cancel request uses a worker thread and a temporary system-bus connection. These are source costs, not measured CPU, memory, latency, or hardware support.
- Rust transport/model/fragmented-frame and `TestWindow` tests cover validation, explicit confirmation, reply types, stale/foreign rejection, cancellation, and GUI behavior; they do not prove physical pairing/firmware and add no VM assertion. Physical validation should exercise PIN/passkey entry, keyboard display/progress, numeric mismatch/cancel, daemon/radio loss, and same-device retry with late callbacks.

# Bluetooth OBEX provider contract and cost evidence

SeedDesk's maintainer adopted the installed BlueZ `obexd` for on-request sending and explicitly consented receiving through native Settings: one exclusively owned daemon on a private bus for both directions, with no foreign-app compatibility, permanent idle agent, host installation, new production dependency, or account-bus fallback. Disposable lab setup is recorded with its observations. This is the source contract only: native checks and synthetic fixtures alone establish no runtime readiness, and virtual controllers prove no physical interoperability. See [the Settings boundary](OBEX_SETTINGS_HANDOFF.md) and [the diagnostic procedure](OBEX_COST_DIAGNOSTIC.md).

## Installed provider and activation

The installed session-bus service launches `obexd` as `org.bluez.obex`; the system-bus `org.bluez` service is separate. The helper checks `/usr/libexec/bluetooth/obexd` (Debian/Ubuntu/Fedora) then `/usr/lib/bluetooth/obexd` (Arch), runs installed-image checks on the first that exists (a refused image never falls through to the next), and launches that exact image; if neither exists, it tells the person to install `bluez-obex` (`bluez-obexd` on Ubuntu/Fedora).

Default activation disables auto-accept: without an agent, incoming object push is rejected before opening its file, though activation can still register listening Bluetooth profiles. Unregistering the agent does not stop `obexd`, and its main loop has no sessionless idle-exit timer—never stop a shared service merely because SeedDesk activated it. Stock activation files describe the stock route, which the selected private-bus route does not use. Refs: [defaults and launch](https://github.com/bluez/bluez/blob/5.72/obexd/src/main.c), [OPP admission](https://github.com/bluez/bluez/blob/5.72/obexd/plugins/opp.c), [profile registration](https://github.com/bluez/bluez/blob/5.72/obexd/plugins/bluetooth.c).

## Existing SeedDesk D-Bus surface and lifetime boundary

The retained Settings helper ([helper.rs](../../../crates/apps/seeddesk-app-obex/src/helper.rs), [owned_provider.rs](../../../crates/apps/seeddesk-app-obex/src/owned_provider.rs)) owns provider connections, `Agent1` callbacks, pending authorizations, source descriptors, staging, and destination leases. Closing or hiding its window, navigating, or reloading the desktop must not destroy admitted work or its accounting. Consent and presentation remain outside the retained transport, and the private application bus is not an account-bus relay.

Using the shared [D-Bus implementation](../../../crates/apps/seeddesk-app-services/src/dbus.rs), the actor must continue dispatching authorization, cancellation, and owner loss while work waits (a synchronous reply wait is insufficient). Subscribe before reconciling initial state, correlate reply serials, and bind calls/events to the authenticated provider unique name and bus epoch; restarted providers and reused paths never inherit old consent, cancellation, or completion.

## D-Bus methods used by this slice

| Interface | Contract that matters here |
| --- | --- |
| [AgentManager1](https://github.com/bluez/bluez/blob/5.72/doc/org.bluez.obex.AgentManager.rst) | One server agent. Export/dispatch before `RegisterAgent`. Unregister with the original sender/path. |
| [Agent1](https://github.com/bluez/bluez/blob/5.72/doc/org.bluez.obex.Agent.rst) | `AuthorizePush` returns a pathname string, never an FD. `Cancel` ends pending authorization, not an active transfer. `Release` is not a reliable sole cleanup signal. |
| [Client1](https://github.com/bluez/bluez/blob/5.72/doc/org.bluez.obex.Client.rst) | `CreateSession` selects remote address, local `Source`, and `Target="opp"`. `RemoveSession` aborts that client's queued work; it cannot remove server sessions. |
| [Session1](https://github.com/bluez/bluez/blob/5.72/doc/org.bluez.obex.Session.rst) | Verify actual adapter/device identities, not labels. Server properties may omit client fields; OPP capabilities may be unsupported. |
| [ObjectPush1](https://github.com/bluez/bluez/blob/5.72/doc/org.bluez.obex.ObjectPush.rst) | `SendFile` takes one pathname; returned transfer/properties prove admission, not success. No name or FD parameter exists. Business-card methods are outside scope. |
| [Transfer1](https://github.com/bluez/bluez/blob/5.72/doc/org.bluez.obex.Transfer.rst) | Observe exact-owner `Properties`/`ObjectManager` events. Absent size or progress does not reset prior observations. `Cancel` acknowledgement is not writer closure. `Suspend`/`Resume` are outside scope. |

## Sending an exact chosen file without a content copy

`obexd` opens `SendFile`'s path read-only, retains its FD, and streams it; the path's basename becomes the outgoing name. The alias is a private symlink with the approved basename targeting `/proc/<provider-visible-helper-pid>/fd/<held-fd>` (`/proc/self/fd` would name `obexd`'s descriptors). Keep the helper, source FD, and alias through terminal accounting, then remove the exact client session (`RemoveSession`) and release them. Client owner loss ends its sessions; reconnecting is not continuity.

Admission holds an already opened readable regular file, its device/inode, and approved representable name; reject devices, pipes, and endless sources. Never resolve the proc link to reopen the original pathname: rename, unlink, or path replacement must not redirect the transfer. A held FD does **not** freeze bytes (another writer can modify its inode); metadata checks are not a coherent snapshot, and no hidden content copy or immutable-file guarantee is adopted. Large files must not be rejected merely because OBEX omits its length header at `UINT32_MAX`.

Native admission checks process identity, credentials, and namespaces; deliberate `SendFile` after `CreateSession` determines whether the provider can open the approved alias. Same UID or a readable helper FD alone does not prove access; failure refuses that operation, and a sessionless diagnostic cannot prove it. Refs: [client file handling](https://github.com/bluez/bluez/blob/5.72/obexd/client/transfer.c), [OPP name](https://github.com/bluez/bluez/blob/5.72/obexd/client/opp.c), [proc-FD access](https://man7.org/linux/man-pages/man5/proc_pid_fd.5.html).

## Incoming paths, staging and publication

The inspected receive driver opens with `O_WRONLY|O_CREAT|O_TRUNC`, mode `0600`, without `O_EXCL`, **before** rejecting an outside-root path (Ubuntu's GLib path patch does not fix that ordering). Never authorize a final destination, proc path, or directory shorthand; use a complete absolute stage filename inside the actual owned provider root. For each authorization:

1. Bind consent, provider epoch, device, original remote name, and attempt to the selected held destination-directory FD and approved leaf. Remote names, `Type`, and `Size` are untrusted: reject empty/dot/separator/unrepresentable names and approve no leaf starting with a dot; retain the original name before the provider substitutes the stage basename.
2. Reserve private unique staging beneath held directory identities. The peer chooses neither directory nor leaf; `Filename` may be absent before admission.
3. Prove writer closure and inspect the exact held regular payload. Progress, declared length, disappearance, `Cancel` acknowledgement, and stock `complete` status do not establish completeness; retain ambiguous bytes as **completeness unconfirmed**, requiring deliberate **Save received data**.
4. Publish directory-relatively with `renameat2(RENAME_NOREPLACE)`. For `EXDEV`, stream through a unique stage on the chosen filesystem, then commit without replacement. Bound buffers, not content size; report exhausted storage. Never reopen an old destination path or use overwrite-only publication.
5. Order `Stop` against commit: an earlier cancellation prevents automatic publication; an actual commit wins a later `Stop`. Existing entries, including symlinks, survive collisions; publication failures retain data for retry.

The provider closes streams before completion emission, but crashes need independent local cleanup/accounting. An incoming transfer path can represent successive pushes: bind admission to the authorization sender/serial and a local attempt generation as well as provider/session/path so late events cannot settle its replacement. Refs: [receive/reset](https://github.com/bluez/bluez/blob/5.72/obexd/src/obex.c), [filesystem open](https://github.com/bluez/bluez/blob/5.72/obexd/plugins/filesystem.c), [no-replace publication](https://man7.org/linux/man-pages/man2/rename.2.html).

## Consent and cancellation limits requiring a lifecycle decision

Only `Error.Rejected` reliably rejects pending pushes; `Error.Canceled`, malformed replies, and `NoReply` can permit a default-root write. Always answer declined, expired, or canceled authorization with explicit `Rejected`. Keep the agent while admitted receives need cancellation; after receive mode ends, reject new requests while settling old ones, then unregister. Do not replace the singleton during pending authorization.

Agent disappearance after approval does not stop a stream, and server `Cancel` sets an aborted flag without forcing socket closure. A shorter helper timer cannot make a stalled process fail closed. The selected owned-daemon route supplies containment and forced writer teardown; shared-daemon fencing alone does not finish the adopted receive work.

Stock reset can report `complete` after unknown-length abort/disconnect/error, and even known-size data matching declared length can follow that ambiguous path. Allow either size and show observed progress, retaining closed bytes as unconfirmed until independent successful-finalization evidence exists. Explicit Save publishes those bytes without claiming a complete transfer; absence of an error log is not completeness evidence. Refs: [authorization and cancellation](https://github.com/bluez/bluez/blob/5.72/obexd/src/manager.c), [abort/reset accounting](https://github.com/bluez/bluez/blob/5.72/obexd/src/obex.c).

### Exclusively owned installed daemon: checked runtime admission

Starts the installed `obexd` on a helper-owned private bus via the checked launch recipe in [owned_provider.rs](../../../crates/apps/seeddesk-app-obex/src/owned_provider.rs), with no stock activation, privileged credentials, shared daemon takeover, or fallback. `OwnedChild` guards retain both exact children; shutdown reaps `obexd` before its reader/bus and before empty-scaffold cleanup. Partial launch acquisition and cleanup failures remain owned and retryable.

Root stays mode `0500` containing only a mode-`0700` staging directory with private writable descendants (no regular file or symlink directly below root); the provider rejects slash, dot, missing, and empty fallback names before opening, denying default-root fallback without a daemon patch. Recorded native fixtures exercised the guard, held bytes, and owned daemon death in their guest context; they establish no universal DAC/ACL, namespace, label, or timeout guarantee. Stopping the owned provider invalidates all transfers (including concurrent sends, whose failures need final accounting) and never authorizes deleting data.

Checked admission ([implementation](../../../crates/apps/seeddesk-app-obex/src/owned_provider.rs)) authenticates native child/process incarnations, private bus and provider owners, installed images, unchanged unprivileged credentials and namespaces, zero capabilities, and the actual storage guard. Installed images and their no-symlink parent walks must be protected from untrusted writes, set-id execution, and file capabilities; unknown observations refuse. They preserve the parent-death contract and do not defend against hostile root.

D-Bus name ownership or `Profile1` introspection is insufficient readiness: BlueZ rejects a second local OPP UUID across owners, possibly asynchronously without `obexd` exiting. The supported-version foreground debug receipt is narrowly parsed and tied to the exact retained child and subscribed BlueZ GUID/unique owner; missing, malformed, overlong, ended, or failed evidence refuses, and owner monitoring continues during work. Every real collision refuses; never stop an unrelated service or register a speculative probe profile.

Closure requires exact owned-child reap or terminal status from the pinned provider after its exact admitted authorization; BlueZ can coalesce `active` away. The supported owned BlueZ/libdbus connection uses increasing nonzero serials for authorization and property signals: reject property signals at or before authorization, including zero/ambiguous half-range wrap ordering (this implementation's contract, not a general D-Bus ordering guarantee). Reused paths and stale offer/incarnation identities grant no closure authority; inconclusive ordering requires owned teardown.

A terminal BlueZ reset can report `Transferred=0` after earlier progress: preserve the last observation without inventing bytes; other progress decreases still refuse. Close evidence seals that attempt's progress; neither receipt proves completeness. If `obexd` unlinked a stage, its held FD retains bytes and Save/Keep needs a streamed copy even on the same filesystem; Discard checks the held inode, never a replacement name. Native `shutdown` closes writers; successful `settle` also requires verified scaffold cleanup or an accepted recovery handoff. Successful cleanup/kept-data adoption retires its parent lease so later provider reap must not reopen finished callback accounting; unfinished cleanup still needs its exact callback. Drop is only a fallback. Refs: [libdbus serial allocation](https://dbus.freedesktop.org/doc/api/html/group__DBusConnectionInternals.html), [BlueZ authorization](https://github.com/bluez/bluez/blob/5.72/obexd/src/manager.c#L634), [reset ordering](https://github.com/bluez/bluez/blob/5.72/obexd/src/obex.c#L111), [property getter](https://github.com/bluez/bluez/blob/5.72/obexd/src/manager.c#L412).

### Profile removal: ordered software dispatch and pending controller work

BlueZ normally removes external profile registry, SDP records, and channels inline when the system-bus profile owner disappears. An ordered owner-loss then `Peer.Ping` reply from the pinned BlueZ connection can demonstrate dispatch order under inspected BlueZ 5.72/D-Bus 1.14.10, but cannot prove the disappearance watch was installed (`RegisterProfile` ignores watch-setup failure), and stock `obexd` sends no graceful `UnregisterProfile` acknowledgement. Reap, EOF, `Ping`, or later successful registration therefore cannot certify prior profile removal. Controller UUID removal is asynchronous as well; software ordering proves neither controller advertisement nor physical interoperability.

SeedDesk's maintainer adopted **Unconfirmed** external profile finalization after any daemon launch attempt (`NotAcquired` needs actual no-attempt or explicit-refusal evidence). Once owned native/storage resources finalize, that warning does not keep an idle actor alive. A later requested registration may succeed; every fresh collision still refuses without takeover. No extra privileged query or signal infrastructure is justified by this gap. Refs: [BlueZ profile lifecycle](https://github.com/bluez/bluez/blob/5.72/src/profile.c), [owner watches](https://github.com/bluez/bluez/blob/5.72/gdbus/watch.c), [obexd local unregister](https://github.com/bluez/bluez/blob/5.72/obexd/plugins/bluetooth.c), [controller queue](https://github.com/bluez/bluez/blob/5.72/src/shared/mgmt.c).

## Retained receive custody and recovery boundary

Before granting a filename, the worker durably writes an owner-only versioned record (exact offer, approved destination, held payload/directory identities) under the exclusively leased Settings state scope, syncing payload, directories, and metadata before authorization. Late work rechecks offer, destination, and approval deadline; stale/failed preparations keep their actual capabilities for cleanup. No content or file-count cap is added.

Closed stages retain actual descriptors and a close/reap witness. Ambiguous bytes, including zero bytes after `Stop`, remain available for Save, Discard, or Keep. Named data needs no retention copy; unlinked data is copied from its held FD in bounded worker steps. Keep completes only after a synced receipt and explicit Controller custody adoption; worker completion, an error string, or a per-file receipt cannot replace global finalization.

Publication commit and metadata replacement are separate. Cache the irreversible publication receipt: later sync/metadata/cleanup failure remains `Published` with cleanup pending, retains the exact directory, and must not republish or delete the original before its durability barrier. A crash between commits needs explicit reconciliation; metadata alone proves no publication. Preserve foreign, unknown, mismatched, and incomplete records rather than deleting recursively.

Recovery takes the exclusive scope lease and opens private nofollow entries, checking held identities. Historical destinations/PIDs grant no consent, directory authority, or writer-closure proof. Admitted orphans without a persisted close witness are `ClosureUnproven` and quarantined; closed records can recover unconfirmed bytes. An interrupted copy is only an unconfirmed prefix, and Save needs a fresh held chosen directory and fresh recovery row identity.

Global handoff requires every retained attempt accounted for, synced named closed bytes, no unknown private entries or outstanding storage jobs, and actual provider/bus reap. Scan release verifies the complete retained-row set while holding all undisposed files, finishes dispositions/jobs, then drops locks and anchors for exact actor acceptance. Replaced/unlinked payloads, missing original objects, and failed batches retain custody for retry; no scope lock, displayed path, missing acknowledgement, or helper death substitutes for these receipts. Cleanup assumes trusted same-account code and does not prevent hostile concurrent name replacement. See [recovery.rs](../../../crates/apps/seeddesk-app-obex/src/recovery.rs) and [receive.rs](../../../crates/apps/seeddesk-app-obex/src/receive.rs).

## Cost evidence and no-radio measurement

Sending uses an alias rather than a SeedDesk content copy. Receiving writes staging; cross-mount publication or retaining an unlinked inode adds a streamed write and temporary disk use, and unpublished data can occupy storage until explicit disposition. Use [the sessionless diagnostic](OBEX_COST_DIAGNOSTIC.md) for bounded reject-only, no-radio measurement under ordinary concurrent load; it samples the diagnostic helper/bus/provider, not the full Settings exchange actor. Do not turn missing evidence into estimates or require quiet-host retries.

### Source-accounted ownership costs, not runtime measurements

Worker `Ready` does not release ownership before actor acceptance. Transport frames, encoded output queues, log framing, and copy buffers are bounded independently of content size. Revocation retracts wholly unsent replies; a partial frame ends the Agent stream, with owned teardown and retained-data accounting still required. `NO_REPLY_EXPECTED` cannot authorize a file. These source bounds establish neither RSS/PSS nor measured CPU, power, wakeup, or latency costs, and permit no permanent idle agent or polling loop.

## Remaining capability decisions

- Establish physical/provider interoperability with evidence separate from virtual controllers and source tests.
- Validate crash durability, storage faults, full scaffold retirement, and live collision/cancellation boundaries without claiming more than observed.
- Measure remaining complete feature costs separately from the scoped samples.

This is original analysis of public interfaces and source control flow: BlueZ's `GPL-2.0-or-later` source was read, not copied or linked into SeedDesk, and no third-party fixture is incorporated. A different provider, daemon patch/installation, or shared-service policy change needs a separate decision.

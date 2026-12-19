# Settings Bluetooth file exchange interface

Retained Controller/UI contract: the Bluetooth **File transfers** pane permits deliberate attempts while it retains a `Controller` and has no window-close preparation outstanding. Native eligibility only permits an attempt; actual process, storage, profile, and file-open checks can refuse it. See [the provider contract](OBEX_PROVIDER_CONTRACT.md).

## Owning files and state

- Implementation: [the `seeddesk-app-obex` worker](../../../crates/apps/seeddesk-app-obex/src/worker.rs) (Settings imports the crate as `obex`), [Bluetooth exchange pane](../../../apps/settings/crates/connections/src/pages/bluetooth/exchange.rs), and [protocol/domain](../../../crates/seeddesk-service-wire/src/obex_protocol.rs) (identities and descriptive state; native helper/receive/recovery/destination modules own capabilities).
- The page retains one `Controller` through navigation and desktop reload; one `RunWorkers` owner surrounds the window run and is joined on every return, including errors. Hiding a pane does not cancel admitted work.
- `Availability::for_controller` permits requests separately from native readiness. Construction, page opening, and inspection start no provider and grant no receive consent. New send, receive enable, Approve, recovery discovery, and new recovery Save/Discard are guarded before chooser/helper calls; exact Stop, Refuse, receive disable, cleanup/release retries, acknowledgement, and disposition of already-owned live data remain usable.
- **Check file access…** (`Controller::inspect_selected`) is a separate deliberate inspection that starts no provider and grants no consent. See [the procedure](OBEX_COST_DIAGNOSTIC.md).
- Actions recheck the displayed device against the current backend binding and again when a chooser answers. Pass actual opened objects; never reopen displayed paths on the UI thread. Back withdraws an unanswered file question while retaining the `Controller`; Close withdraws the question before stopping work.
- `StableList` keeps asynchronous row/action positions stable while protective disabling uses current observations. `Tab`/`Shift+Tab` follow focus identity, `Enter`/`Space` activate only the explicitly focused button, and `Escape` returns to devices. New offers steal no focus. Shared layout drives painting, hit testing, and inspection; pairing dialogs own radio-page input while open.
- Construction allocates a wake descriptor but starts no helper, agent, service, timer, or worker thread; use the existing run's workers. Native completion wakes the existing Settings loop after the model accepts the result.
- Allocate distinct nonzero owner labels with `obex::next_owner()`; overflow refuses. They are correlation, never authentication. Use the backend's same-snapshot `exchange_context()`/`exchange_device()` observations for actual binding/device identity; reconnect or unknown binding invalidates old labels, and the helper still checks real bus GUID, unique owner, and native objects.
- Use `Question::ask_selected()` and `SelectedFiles::into_opened()`, passing each `SelectionReceipt` with its corresponding owned `File`. Chooser handoff and helper acquisition are separate custody boundaries: keep the parent pin until exact acquisition ACK or exact helper reap, even after cancellation or a terminal row. Never reopen the original path after rename/unlink. Folder labels and serialized snapshots grant no capability; the UI owns no raw provider connection or helper pipes.

## Observations

- `View` exposes the domain snapshot, pending preparation, notices, separate send/receive/recovery availability, and exact cleanup identities. Pending source, directory, or recovery preparation is neither a transfer nor receive consent; stopping it targets its `RequestId`, and a late `Prepared` result cannot authorize Save. An absent unavailable message permits an attempt, not startup or readiness. Only the exact `receive_ready` observation means the agent registered.
- Keep complete request/provider/device/incarnation identities; paths and row positions can recur. Derive retries only from actual actor-present cleanup observations, never warning text or a `Kept` outcome; a lost actor cannot be replaced to retry its old work. Recovery availability is independently established.

| Phase | Meaning |
| --- | --- |
| Starting (or a `View.pending*` preparation) | Admission preparation; exact `StopStarting` remains available. |
| AwaitingApproval | The complete current offer needs explicit `Approve` or `Refuse`. |
| Transferring / Stopping | Observed progress / cancellation requested, not settled. |
| Publishing | Publication in progress; an actual commit wins a later `Stop`. |
| Retaining / Retained | Settling a stage / closed data awaiting Save, Keep, or Discard. |
| Keeping / Cleaning | Custody or cleanup still needs its exact receipt/retry. |
| Finished | Per-file outcome final; actor cleanup or helper reap can remain. |

- `busy()` is the close barrier for actual helper, worker, preparation, and custody work: a terminal row/warning alone is not busy, and per-file success cannot hide actor cleanup failure. Missing total means unknown, never zero or an invented percentage. Keep advertised size, observed bytes, and receive-size contradictions separate from closed-data receipts.

## Actions and receive consent

| Deliberate action | Exact call/request |
| --- | --- |
| Send chooser-held file | `send_selected`, with captured native device/binding and approved basename |
| Start / stop receiving | `receive_selected` with a directory `File` and fresh incoming owner / `DisableReceive { consent }` |
| Approve / refuse | `Approve { offer, destination }` / `Refuse { offer }` |
| Stop preparation / transfer | `StopStarting { request }` / `Stop { transfer }` |
| Save / discard / keep closed data | `SaveReceivedData { transfer, stage, destination }` / `DiscardReceivedData { transfer, stage }` / `KeepReceivedData { transfer, stage }` |
| Retry cleanup | `RetryCleanup { request }` / `RetryReceiveCleanup { consent }` |
| Dismiss final result | `Acknowledge { request }` / `AcknowledgeProvider { actor, provider }` |

- Receive mode needs deliberate consent and **each offer** needs approval. A snapshot arrival invokes nothing. Remote names suggest a leaf, not a path or permission: reject invalid syntax/invisible controls and never silently alter an approved name. A received file never gets a hidden name: the suggested name leaves out leading dots, and Approve, Save, and recovered Save refuse a name starting with a dot. Receive and recovered-save folder questions open in the Downloads folder. Disabling receive revokes new/pending offers while admitted data continues through accounting.
- Known- and unknown-size closed data remains `Completeness::Unconfirmed`. Never show Received complete or auto-publish from status/size equality. Explicit Save publishes actual bytes without a full-transfer claim. Stop/provider loss retain admitted bytes after writer closure, including zero bytes; an uncertain approval reply does not prove no admission.

## Close and reopen

- `prepare_close` calls `stop_for_close` before `preclose`, which reports Saving while actual work remains; `Page::closing` is too late to start cancellation. Settings checks again after another page's Don't save action; hidden pages and tabs participate.
- Close revokes consent, stops preparation/operations, and retains the owner until received bytes have explicit custody and native finalization/reap is accounted for; a visual row, helper kill, or helper reap cannot substitute for storage or provider receipts. `cancel_close` withdraws only the close attempt: cleanup controls remain, new admission waits for settlement, old consent/hardware never restarts automatically, and failures stay visible/retryable.
- Helper loss without storage release/adoption leaves accounting unconfirmed and can leave the close barrier unresolved. A replacement actor or fresh recovery scan cannot authenticate the missing acknowledgement; expose that limitation (another close press is not a promised remedy).

## Recovery interface boundary

- Recovery uses the same finite helper slot without launching an OBEX provider. Discovery creates fresh scan/row identities and reopens actual custody under an exclusive scope lease; historical offers, destinations, stages, and PIDs are labels only. Save needs a fresh chosen-directory `File`. New discovery and dispositions use the same current Controller/window admission guard.

| Action | Entry point/request |
| --- | --- |
| Discover / save / discard | `discover_recovered`, `save_recovered_selected`, `discard_recovered` |
| Stop / retry operation cleanup | `Recovery(Stop { operation })` / `Recovery(RetryCleanup { operation })` |
| Finish / retry release / dismiss | `Recovery(Release { scan })` / `Recovery(RetryRelease { scan })` / `Recovery(Acknowledge { scan })` |

- `Scanning` is not a complete empty inventory. Ready rows distinguish `Available`, `Quarantined`, `Working`, and `Disposed`; `Releasing` can fail retryably, and only `Released` settles custody. Operation `Cleaning` retains a provisional outcome until exact cleanup; an actual publication commit remains `Saved` after Stop.
- Exchange work drains before discovery; new sends/receive modes refuse while review owns the slot. Exact Stop/release/retry need not wait behind future choices. Empty actual inventories release automatically; notices retain no idle helper. This is custody ordering, not a file-count limit.
- `ClosureUnproven` rows are quarantined with no Save/Discard. Only a typed no-helper/no-scanner constructor refusal can retire a pure pending scan without release; partial launch, reap, or missing result cannot.

## Presentation

Use shared Settings controls, focus, inspection, and translation catalogs. Keep errors/uncertainty separate from success; private paths, PIDs, and protocol identifiers are diagnostics. The pane adds descriptive metadata and actions, not payload buffers or native owners.

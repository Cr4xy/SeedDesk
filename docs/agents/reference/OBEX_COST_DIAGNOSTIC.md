# OBEX activated cost diagnostic

## Normal Settings source acquisition

Launch Settings normally → **Bluetooth → File transfers → Check file access…**. The chooser hands an actual File/SelectionReceipt to the retained Controller. The same installed Settings image starts its inspection helper and uses the ordinary parent-descriptor acquisition ACK/reap boundary; rename, unlink, or replacement never makes the old pathname authority again.

This deliberate action starts no provider, bus, alias, session, agent, or transfer and grants no transfer readiness or receive consent. It closes the duplicate and reports success only after final accounting/reap; the parent pin remains until exact acquisition or helper reap. One content-free `settings: obex-file-access` JSON record captures request/build identities and held Settings/helper process identity, credentials, namespaces, and unavailable observations; it records no chosen name/path/bytes and runs no recurring sampler.

An accepted exact revision and authorized normal-app run are needed. This check proves only selected-file acquisition — not alias access, obexd containment, transfer readiness/interoperability, durability, or complete feature cost. Retain source, payload, and launch identities with the evidence.

## Sessionless provider cost

`settings --obex-cost-diagnostic` is an explicit measurement entry, never normal startup. The same-image child owns its private bus and installed obexd through `OwnedChild`; it installs nothing, activates no shared account service, and exports only a reject-all Agent. It performs no discovery, pairing, remote session, SendFile, or approved receive.

After acceptance produces the **exact** Settings payload, run:

```sh
mkdir -p .artifacts/obex-cost
target/seeddesk-app-targets/settings/release/settings --obex-cost-diagnostic \
  > .artifacts/obex-cost/sessionless.json \
  2> .artifacts/obex-cost/sessionless.log
```

This builds nothing; gate acceptance alone may not have produced the executable. Record payload build identity and source revision. Use ordinary concurrent Test Job load; no quiet-host retry or fixed latency threshold is implied.

- **Context check**: Launch SeedTerm normally and use the accepted payload's absolute path there; also launch Settings normally from that revision. Compare Settings' held proc identity/start ticks, UID/GID vectors, capabilities, mount/PID/PID-for-children/user namespaces, and security label before and after against the helper's recorded context. Agent/build sandbox runs measure that sandbox. Per-app private `/tmp` may explain differing mount namespaces, but a terminal run remains distinct from Settings. Missing/changed identity or different context leaves the normal Settings context unproven; never mount more host paths or join another bus to manufacture a match.
- **Scope limits**: Even matching context does not exercise the Controller, chooser, or exact parent-descriptor ACK. Normal selected-file evidence and rename/replacement, stale-ACK, and refusal fixtures remain separate. Omits GUI, normal exchange framing queues, and selected-file leases; results cannot stand for complete feature incremental memory/CPU or operational readiness. Measures neither throughput, active-copy memory, nor physical radios; the package's 687 KiB Installed-Size is not activated memory.
- **Sampling**: The worker records a helper baseline, starts its owned children, checks actual provider credentials/capabilities/namespaces, registers the reject-only Agent, and samples **15 seconds registered and 15 seconds after unregistering**. An external OPP collision is failed-start evidence, never permission to stop or replace its owner. Agent registration and profile-log candidates do not prove working transfers. Sampling runs inside the helper, so its CPU/FD totals include collection; each sample records collection time. Three proc anchors and at most 32 metadata sets add diagnostic cost; context switches are not exact wakeups.
- **Final JSON**:
  - Monotonic name-binding, registration, unregistration, and reap/empty-cleanup times, including queue/load delay.
  - Held proc/start-tick identities; RSS/PSS/private KiB, raw CPU ticks and actual tick frequency, faults, threads, open FDs, I/O, and context switches.
  - Credentials, security labels, namespaces, load, pressure, and available memory (missing counters stay unavailable, never zero).
  - Launch/root identities, private-bus GetId/provider observations, the profile-log observation taken before teardown, and explicit cleanup Result/reap/empty-scaffold observations. External profile release remains unproven.
- **Cleanup & reporting**: Success or refusal gets one cleanup attempt for the exact daemon, bus, reader, and verified empty scaffolding, retaining the owner through reporting. Only an actual successful receipt completes that phase; cleanup error fails the diagnostic (Drop requests cleanup but proves none). The launcher waits once for its child; polling cannot replace a terminal receipt error, and there is no timed/interactive retry. Interrupted or missing final records leave cleanup unconfirmed. These one-shot rules never discard received data or replace the normal exchange's custody and retry barriers. Keep raw JSON/logs and report observed ranges, phase CPU/I/O deltas, timings, context, and missing evidence; source fixtures supply no runtime observation.

# VM observation timing

The light observer runs in every acceptance VM scenario, including focused diagnostics, retaining span hierarchy, summary, numeric `journal-observations.json`, and before/after host provenance under `.artifacts/vm-observations/<run>/` even after successful rich artifact cleanup (enclosing job logs/results: `.artifacts/test-jobs/runs/<job>/`). Private-clone diagnostics keep these only for failed runs under `run-records/` of the retained failure because the clone leaves with its session. Timing is separate from acceptance proof.

Command purpose, caller `purpose_id`, and bytecode `call_site_id` use fixed code identity—never arguments, locals, output, paths, or journal/user content. Call ordinals are revision-specific; compare recorded source identities.

## `causal_timing` schema version 1

| Boundary | Meaning |
| --- | --- |
| `host_request_ns`, `host_response_ns` | Host monotonic request/reply; retries retain first request and last reply. |
| `guest_started_ns`, `guest_finished_ns` | Last timed shell attempt, guest `CLOCK_BOOTTIME`, 10 ms resolution including suspend. |
| `guest_operation_ns`, `host_round_trip_ns` | Accumulated durations in their separate clock domains. |
| `guest_frontier_journal_ns`, `guest_frontier_relay_ns` | Current-boot journal receipt, then relay encode/flush boundary (receipt is not application start). |
| `host_frontier_arrival_ns`, `host_frontier_visible_ns` | Complete line available to Python, then decoded under the follower lock. |
| `host_match_ns`, `host_predicate_ns` | Match boundary and accumulated predicate execution. |
| `initial_sequence`, `frontier_sequence` | Local record ordinals before waiting and at snapshot frontier. |
| `host_barrier_arrival_ns`, `guest_barrier_*_ns` | Corresponding internal-barrier boundaries. |

## Counters, caps, and journal reconciliation

- `0` means unavailable/no occurrence; a timed zero-duration reply is below resolution. Counters distinguish missing replies, timeouts, retries, wakeups, predicates, and recovery.
- Follower-backed negative waits retain the whole `requested_window_ns`; an unmatched required negative window is evidence. Fallback and initial-snapshot results stay distinct.
- Numeric record metadata has a 200,000-record cap with explicit omissions. The follower's payload buffer has no 200,000-record metadata cap and performs best-effort cursor-anchored reconciliation over the newest `JOURNAL_RECONCILE_RECORDS` (4,096) whole records on stalled waits/barriers (entries can still be lost to `systemd-journald` rate-limiting/rotation, unanchored >4,096-record bursts, non-stalled out-of-order reads, or skipped malformed JSON lines), with no payloads/cursors in diagnostic records.
- A forward journal stream can miss records published late behind its cursor. While a wait remains unanswered after its stall barrier, the follower repeatedly reads the newest `JOURNAL_RECONCILE_RECORDS` whole records, ordered by surrounding cursors, every stall envelope; in-flight duplicates retire when streamed. `journal_reconciliations`, `journal_reconciled_records`, and failures report this recovery.
- Barrier arrival alone cannot prove earlier-event delivery. A missing snapshot barrier first triggers reopening, then repeated whole-read searches; only a read containing it and sharing a retained cursor proves the preceding records were taken in. `journal_reconciled_barriers` counts recovery; deadlines still apply.

## Clock rules, timing boundaries, and snapshots

- Never subtract absolute readings or durations across host monotonic, guest journal monotonic, and guest boot-time clocks; virtual clocks drift and boot time includes suspend.
- Journal-to-relay includes publication/scheduling/pipe delay; host arrival includes buffering/reader scheduling. A snapshot frontier need not be the event satisfying its predicate. `command_role` distinguishes requested, journal-barrier, and recovery RPCs; a timed barrier is not the product operation.
- Shell timing preserves output/status and strips only its nonce-framed reply. Host round trips also include SSH, draining, and observer overhead. Missing timers on session exit stay missing. One-way delivery and application-to-journald time are unmeasured.
- Command timeout budgets include host-pressure allowance (compare `command_timeouts` with that run's provenance); journal windows are unstretched. `barrier_stream_after_reply_seconds` is same-host delay after the barrier reply, zero if arrival was earlier, and makes no wire-latency claim.
- Snapshot string caching requires unchanged record sequence; delayed/recovered records invalidate it. Predicates still evaluate current state and synchronized snapshots cross barriers. Build/reuse counters and `host_snapshot_build_ns` measure copying, with no change to geometry, waits, or product behavior.

## Comparing runs

Compare identical case chains/source identities: from a host terminal run `make job ID=<vm job>`; inside Mutator run `make test-vm VM_MODE=<mode> VM_CASE=<case>` with its prerequisite closure. Record cache reuse, observer level, and before/after load/pressure (preparation can warm uncontrolled shared caches). Do not sum nested spans into claimed gate savings.

# Build timings

## Cold run-fast compilation

Measure controller bootstrap and complete runtime compilation separately via `make focused`, wrapping the repository wrappers with `/usr/bin/time -v`:

```sh
./scripts/cargo.sh --build-id REVISION \
  build --release --locked --no-default-features --bin seeddeskctl
sh ./scripts/canonical-runtime.sh --build-id REVISION
```

Use a disposable checkout with empty `target/`, an empty absolute `SEEDDESK_COMPONENT_STORE`, and `SEEDDESK_APP_DEPENDENCY_CACHE=disabled` (which also bypasses compiler-cache reuse); retain source/CPU/cache provenance. The launch pipeline uses `SEEDDESK_RESOURCE_CLASS=foreground`.

This scope includes wrapper checks/scheduling and excludes installation, launch, lint, tests, and VM acceptance. Existing toolchains/downloaded sources/packages, public-record caches, and uncontrolled page cache prevent calling it a fresh-machine installation measurement. Sampled disk allocation is a lower bound (count each inode once, state the cadence/observer cost); use `scripts/cargo_disk_usage.py` for final `target` breakdown. Configured free-space admission is not consumption.

## Mutator build wait timings

- Run `python3 scripts/build_timing.py report` for the latest broker timing record; it joins three bounded `.artifacts/build-timings/latest-*.json` leaves (preserve the script leaf before another request replaces it; broker/client history retains up to 512 records per role).
- Broker also emits `mutator_build_timing`; each job retains log/result under `.artifacts/test-jobs/runs/<job>/`.
- Contended diagnostic writes skip rather than wait; these atomic leaves are not durable receipts. Join only matching attempt/revision identities; dirty diagnostic source is explicit.

## Boundaries

- Client wait covers host monotonic nanoseconds from environment lookup/connection through final status consumption, excluding Make/shell startup and the record write (`/usr/bin/time -p make check` supplies an independent outer lifetime).
- The report partitions client wait into queue/connect/setup, nested `test-all`, and active time outside it. Connection return can race server admission; their subtraction is not a queue measure. Admission includes reading/authentication; duplicate requests are refused.
- Broker stages cover preparation, sandbox setup/execution (retention nests inside; optional VM composition follows it), drain, validation, app composition, proof, response, and history. Script markers bound source checks and `test-all`. Spawn/setup can overlap; history may outlive the reply. Inclusive/nested spans and parallel job seconds are never additive; observer overhead remains included.
- Pool waits lie inside the gate, not an extra partition. Read queued status and `.artifacts/gate-progress/<attempt>/` for job planning/start/end.

## Outcomes and limits

- Unreached stages are skipped with null stamps. Abrupt termination/death can leave unfinished evidence or lose final evidence. Stale leaves cannot fill gaps.
- Cancellation creates no successful duration history; unclassified, duplicate, or ancestry-refused requests create no classified record; invalid client clocks suppress the client record.
- Markdown acceptance may run no jobs and retain no runtime artifact. Successful authoritative gates record duration history after proof persistence and completion when complete timing evidence is available.
- Records retain fixed stages/outcomes, revision/correlation, numeric clocks, and bounded load/target provenance, without credentials, raw paths, commands, or user content. Load/target presence establishes neither cache temperature nor isolation; use equivalent repeated paired runs before claiming speedup.

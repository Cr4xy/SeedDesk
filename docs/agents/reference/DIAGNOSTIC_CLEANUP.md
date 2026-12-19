# Lossless diagnostic storage

Maintenance compresses proven-quiescent evidence without deleting content or substituting summaries, except 30-day expiry of old raw VM traces below. Transcripts/attachments, archived chats, provider history/resumable state (`mutator-provider-state`), databases, Git, and unknown stores are outside scope: a chat's conversation is never deleted, expired, or put at risk. Development includes no manual pass over live stores.

## Schedule and ownership

- Merge Manager's minute tick runs `scripts/background_maintenance.py`, which runs `scripts/diagnostic_cleanup.py --apply` daily on the persisted schedule in [CACHE_MAINTENANCE.md](CACHE_MAINTENANCE.md). Passes use reduced CPU/idle I/O, nonblocking leases, 2-minute bounds, and separate 100-file component/VM limits, starting archives only in the first 90 s. The whole pass and every collector `scripts/background_maintenance.py` runs start in SeedDesk's background group via the installed controller's `run-background` where the session offers it, and at niceness 10 either way (`run_managed_background_command_with_timeout`).
- **Component logs**: stderr attempts rotation at 16 MiB in 8 KiB chunks; failed rotation keeps writing the existing segment. UUID segments have durable `.writer.json` provenance (`component`, `stream`, `sequence`, `predecessor`, raw inode) and a writer lease acquired before the contract; normal rotation syncs the old segment before releasing its lease, and only exclusive acquisition proves quiescence. Logs without a writer record compress once heuristically quiescent: last-write and status-change timestamps predate `/proc/stat` `btime` (assuming no forward wall-clock jump since writing) and a best-effort same-UID `/proc/*/fd` scan finds no visible matching path open (missing root, other-UID, `PR_SET_DUMPABLE=0`, other-namespace, symlink or `mmap` holders, and brief open races). Current-boot logs stay raw. Passes take largest logs first; logs whose compression saves no space are remembered with their exact signature in the store's `component-uncompressible.json` and not compressed again while unchanged. Component logs may start compressions in the first half (45 s) of the 90 s window; one whose compression and verification would not finish before the pass bound (at an assumed 64 MiB/s) waits for a pass with more time left, while one no pass could finish (>~6.9 GiB) stays raw.
- **VM runs**: publish inode-bound `diagnostic_lifetime.py` producer contracts before writers; readers and pins acquire their own records. Owners record actual outcomes after observers, guests, and cleanup finish; if readers delay sealing, the durable actual outcome survives recovery. Without an outcome, recovery needs the exact free producer lease/raw lock and records **interrupted**, never success, releasing no pin; missing/mismatched ownership remains protected. Older sealed successful traces (`sealed_raw_trace_v1`) stay raw for 3 days, as do the newest 100 per mode, 5 per scenario (counts over runs <30 days old), and any <1 MiB; new terminal runs can archive regardless of those filters, even failed runs. Summaries/provenance/margins/receipts/failure artifacts stay intact.
- **Expiry of old raw VM traces** (decided by SeedDesk's maintainer): `vm-observations.jsonl` is removed when every run file (margins included) was last modified and last changed >30 days ago, none of the three surveyed sources (retained/archived chats, gate logs, and tracked `*.md` in the main checkout, omitting commit messages and open linked worktrees) names the run, its directory holds only its own evidence (no pin, reader, archive under way, or unknown file), no VM job holds its artifacts, its raw inode lock is free, and any run with a producer contract is sealed with its producer lease free (runs predating that contract, sealed or not, have no producer lease to check: age decides). Final reference survey and unlink hold `diagnostic-references.lock` together (serializing only Mutator transcript and gate-log writes, not external editors or git commits); a durable `vm-observations.jsonl.expired.json` receipt names what went and why. Summaries, provenance, margins, completion, and outcome receipts stay. Expiry runs before compression and shares the 100-file VM limit.

## References, readers and durable holds

- Stable inventories survey three sources for UUID/segment references: retained/archived chats, gate logs, and tracked `*.md` in the main checkout (omitting commit messages and open linked worktrees), streaming/rechecking signatures, membership, and directories. Compression is outside `diagnostic-references.lock`; final survey and raw retirement hold it together, serializing only Mutator transcript and gate-log writes (not external editors or git commits). Incomplete surveys retain originals. Completion, later passing gates, archival, closure, access time, or writer death never makes evidence disposable; compression promises no ceiling.
- Gate log files stay raw and survive workspace reclamation. Focused logs stay raw in the worktree and are removed with it unless a child declares them in `report_to_coordinator.diagnostics`; declared logs, bounded measurement JSON, and their hashed manifest are durably copied to the retained-output store before the report enables archival, exposed in the read-only chat-history view, and kept under the same lossless policy as gate logs. Neither log writer prunes files by count or size; capture itself is bounded.
- VM readers use `diagnostic_lifetime.consume_trace(run_directory)` through the whole read, raw or archived, under its reader lock. Crashed `.reader-*` records need investigation, not PID cleanup. Pins never expire; only matching tokens release them:

```sh
python3 scripts/diagnostic_cleanup.py --root "$CHECKOUT" --pin "$RUN"
python3 scripts/diagnostic_cleanup.py --root "$CHECKOUT" --unpin "$RUN" "$TOKEN"
python3 scripts/evidence_archive.py hold "$LOG"
python3 scripts/evidence_archive.py release "$LOG" "$TOKEN"
```

- A hold before compression retains raw; after compression it binds the archive. Holds, pins, unknown siblings, and busy readers/writers conservatively retain originals.

## Stable read and search access

Original paths remain logical evidence identities:

```sh
python3 scripts/evidence_archive.py read "$LOG"
python3 scripts/evidence_archive.py search "$LOG" 'exact failure text'
```

`read` streams all bytes, including invalid UTF-8/NUL. Literal-byte `search` gives line numbers and bounded fragments above 1 MiB, preserving boundary matches. Code uses `evidence_archive.read_evidence(path)`; VM readers retain `consume_trace`. Direct `cat`/`rg` cannot read a retired raw file; gate logs remain directly searchable.

## Publication, recovery and measurement

- Under exclusive raw-inode ownership, immutable synced intent binds source identity and temp/final archive names. Bounded-memory gzip is decoded and compared byte-for-byte against unchanged raw; SHA-256/count, synced archive/directory, and immutable receipt precede final ownership/reference/pin/directory checks and raw retirement, which syncs the directory. No summary substitutes for verification.
- Interrupted encoding restarts only against its unchanged source; published encoding is reverified before raw retirement. Corrupt/replaced/mismatched/unknown state retains evidence; a killed process supplies no verdict. Compression that increases allocation discards only its verified duplicate, retaining raw. Uncertain partial publications remain for recovery. Receipts, not audit tails, prove readable evidence; missing raw after crash is `absent_unconfirmed`, never invented savings.
- Reports separate logical/candidate bytes and actual `saved_allocated_bytes` after retirement, including archive/receipt overhead. Raw hardlinks refuse archival; inodes never count twice. `component_logs` is separate; VM `archived_files` counts originals. Only expiry counts in `removed_files`/`removed_allocated_bytes`, and its `removed` events carry `expired`; compression's `removed` labels carry `raw_retirement_only` and the archive result. Plan/events/recovery journals remain.
- Dry runs neither recover producers nor archive, but still lock, reconcile, journal, and write a report. `--root` must name the main checkout; linked worktrees are refused (this also applies to `--pin`/`--unpin`):

```sh
python3 scripts/diagnostic_cleanup.py --root "$CHECKOUT"
python3 scripts/diagnostic_cleanup.py --root "$CHECKOUT" --apply
```

- A reviewed plan (`--reviewed-plan PLAN.json`) restricts VM candidates and expiries to unchanged rows and leaves components in dry-run; it never widens evidence policy or authorizes visits/removal of provider state, worktrees, databases, transcripts, attachments, Git, or archives.

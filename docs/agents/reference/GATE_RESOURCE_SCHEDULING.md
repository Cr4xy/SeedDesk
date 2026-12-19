# The Test Worker Pool (SDScheduler)

Every Test Job, required Flake Gate repetition, Flake Hunt and manual build/test
runs through the native C++17 `SDScheduler` service (`sdscheduler/`, client
`scripts/sdscheduler_client.py`, on-demand launcher
`scripts/sdscheduler-ensure.sh`). One host service
(`sdscheduler --service --repo <canonical>`) owns fleet queues, job selection,
resource forecasting, placement and execution across the local host and SSH
runners (`gate-runner-servers.json`).

Desktop comes first; unused capacity goes to workers. Measured resources and
forecasts govern admission, never fixed slot counts. Local CPU target defaults
to 80% of all processors (person-adjustable 10–100%), measured on whole-machine
busy time so desktop and other processes count against it. Servers keep their
own whole-host targets; never impose the local default.

Per-job resource history is plain CSV under
`<common Git directory>/seeddesk/sdscheduler/history/` (clean runs precede
dirty; dirty is fallback only when no clean run exists). Memory counts RAM +
swap. Only `vm` jobs set `MemorySwapMax=0`; non-VM `memory.max` caps resident
RAM only, so runaway builds/tests can swap past their ceiling
(`effectiveJobMemoryLimit`: declared `memory_mib`, else 16 GiB) and pressure the
host. Such peaks never set estimates (`exceedsJobMemoryCeiling`): `SDScheduler`
logs one line naming job and peak and records the run without memory figures;
history estimates, `job-stats` and `make update-job-estimates` skip any such
existing row. Ad-hoc `run` commands record no history by default; repeatable
workloads may opt in via `history_key` (`adhoc_history_v1`), stored in the
disjoint `adhoc:<key>` namespace so they never collide with declared catalog
jobs while feeding both scheduler estimates and the Test Jobs running view.

With no history for a job, `SDScheduler` falls back to optional
`estimated_ram_mib` / `estimated_disk_mib` reference-host baselines in
`TestJobDefinitions.json` (or `app_job_template` / `asset_job_template`),
applying **+50% safety margin** (`ceil(bytes * 1.5)`, capped at `memory_mib` /
16 GiB before adding `private_scratch_mib`) plus neutral non-exclusive CPU and
duration placeholders for parallel cold scheduling (actual peak RAM varies with
host core count and toolchain, so baselines are reference-host fallbacks, not
hardware-independent). Any recorded history disables this fallback completely.
Without history or `estimated_ram_mib`, `vm` and unknown-kind jobs run
exclusively on an idle runner; `format`, `check`, `tests` and `build` get
conservative kind-based estimates. Both estimate fields are excluded from job
identity and proof keys; refresh from local history via
`make update-job-estimates` (`scripts/update_job_resource_estimates.py`).

`SDScheduler` schedules purely by `(queue, priority)` (variable-length signed
`int64` tuples, 0-padded lexicographic, higher wins) with fair virtual
core-second sharing across contending queues. Mutator atomically publishes live
chat standings (queue + full priority tuple including coordinator ancestor paths
and wait-graph loans) to each chat's read-only sandbox standing file
(`SEEDDESK_SDSCHEDULER_STANDING_FILE`) and pushes `prioritize` updates to
active/waiting requests.

Source-level or stand-in fixture evidence establishes neither deployed operation
nor acceptance: host installation, real boot/PAM/SSH behaviour and KVM guests
require their own evidence; this document authorizes no new VM coverage.

## Rust compile feedback

`make quick-check` selects affected packages' existing Clippy and production
checks (including dirty edits) with diagnostic logs, cancellation and parking.
Checks retain their requesting environment's class, chat-list position and
queue: internal ready-job preferences may speed feedback inside that environment
only, never ahead of another chat, and no separate compile lane bypasses fleet
admission, memory safety or protected higher work. Commands, proof keys,
checked-build recipes and independent Flake Gate repetitions keep their
contracts. Read [early compile feedback](TESTING.md#early-rust-compile-feedback).

## The background group

Background work spans two cgroup hierarchies with distinct enforced limits:

1. **`seeddesk-background-work.service`** (when SeedDesk's background endpoint
   is available): top-level sibling of `user.slice` and `system.slice` for
   Mutator chats, sandboxes and brokered drivers. Fixed privileged unit
   (`root/package/spawner/system-seeddesk-background-work.service`; CPU/memory
   policy in `root/spawner/background_policy.rs`) enforces `AllowedCPUs` desktop
   core reservation, Task Manager **Dedicated cores**, top-level `IOWeight=10`,
   aggregate `MemoryHigh` and root-locked `OOMScoreAdjust=1000`. Extra chats or
   children add no aggregate share.
2. **`SDScheduler` pool jobs (`sdsjobs*.slice` under `systemd --user`)**:
   transient user units for scheduled builds, tests and VM jobs with `CPUQuota`
   at target, best-effort `CPUWeight=1`, `IOWeight=10`, per-unit `MemoryMax`
   (`MemorySwapMax=0` for `vm` only) and unprivileged `OOMScoreAdjust=1000`.
   Under `user.slice`, they do not inherit `AllowedCPUs`, Dedicated cores,
   aggregate `MemoryHigh` or root-locked OOM score adjustment.

- **CPU (`seeddesk-background-work.service` vs `sdsjobs*.slice`):** In
  `seeddesk-background-work.service`, `CPUWeight=idle` serves runnable desktop
  work first where CPU delegation is active; `AllowedCPUs` reserves
  `ceil(cores/4)` physical cores (capped at half) from one last-level cache
  domain where possible, preferring the largest (1-core hosts rely on idle
  scheduling). Task Manager **Dedicated cores** removes whole cores from
  `seeddesk-background-work.service` before creating a kernel cpuset partition
  and returns them on exit, shifting the reserve on overlap; <=half of cores may
  be dedicated (keeping the reserve and >=1 worker core); dedications are not
  saved for later launches. `sdsjobs*.slice` uses `CPUQuota` and best-effort
  `CPUWeight=1`, avoiding `CPUWeight=idle` (`cpu.idle=1` delayed wakeups on job
  CPUs by tens of ms, dropping desktop frames).
- **Disk:** Weights split capacity among active siblings on drives with I/O cost
  control: fixed holder `10` vs `user.slice` default `100`. Under
  `user-<uid>.slice`, SeedDesk's login scope weighs `>=1000` vs
  `user@<uid>.service` default `100` (protecting against all manager jobs,
  including multiple schedulers); the host package delegates I/O to that
  manager. Default pools request `10` for `sdsjobs*.slice`, with ordinary jobs
  at `100` and VM units at `1000` (intra-pool VM precedence without enlarging
  pool share). Login logs `login_io_weights` or
  `login_io_protection_unavailable`. Startup-only
  `machines[].slice_io_weight_at_start`: `verified_10` needs readable kernel
  `io.stat` and `io.weight` including overrides at the actual slice;
  `controller_unavailable`, `request_failed` and `weight_mismatch` leave jobs
  usable; `not_requested` means opt-out. Remote runners need delegation on their
  own host; check `io.cost.qos` per drive. Host package configures NVMe queues
  at boot/arrival for 5 ms P95 latency (kernel cost model,
  `config/host-kernel-settings.json`, floor `min=100.00`—no host-wide throttling
  below modelled throughput; idle desktop capacity stays available to workers).
  Install requires effective protection; login only warns when missing. Stopping
  SeedDesk leaves it active; uninstall removes boot/arrival policy and reboot
  clears live settings. Repair: [Install footprint](INSTALL_FOOTPRINT.md).
- **Memory (`seeddesk-background-work.service`):** `MemoryHigh` sets
  reclaim/throttle at total memory minus 16 GiB (or half below 32 GiB). The
  privileged service locks `OOMScoreAdjust=1000` (strongly favouring background
  processes as OOM victims) so processes cannot lower it.
- **No swap for guests:** VM units set `MemorySwapMax=0` before running; non-VM
  swap stays uncapped (resident-RAM-only `memory.max`, risking runaway swap past
  ceiling and host pressure). Guests stalled 12-20 s on a loaded server under
  memory pressure (established), likely while the host read swapped-out memory
  back (inferred, never proven), while SeedDesk's own limits ran on inside them.
  Guest RAM counts whole against free memory at start (below); nothing in the
  kernel reserves it afterwards (`memory.min` is root's on both machines).
- **Test groups:** `tests` units delegate memory to `<unit>/main`
  (`DelegateSubgroup=main`) and pass `SEEDDESK_TEST_JOB_CGROUP`. Rust test
  processes get sibling `test-<n>` cgroups (`memory.peak` counts all descendants
  once; tests do not inherit that variable). If division fails, the job runs and
  is measured whole without per-test peaks; cleanup removes empty leaves.
- **Ceilings:** With delegated memory control, Test Jobs get `memory.max=16 GiB`
  (`JOB_MEMORY_CEILING_BYTES`) unless declaring smaller positive `memory_mib`
  (enters recipe identity, bounds initial RAM forecast, lowers enforced
  whole-job and delivery-scope ceilings; cannot raise standing ceiling). Rust
  tests get 2 GiB (`TEST_MEMORY_CEILING_BYTES`) and `memory.oom.group`. Reclaim
  precedes kill (outside `vm`, uncapped swap means `memory.max` limits resident
  RAM only). Justified test exceptions go in `TEST_MEMORY_CEILINGS` after
  inspecting use; agents must not raise ceilings. Ceiling kills fail that
  job/test in every consumer even if descendants continue; logs/results name the
  ceiling, kernel-ended process(es) in that unit's cgroup (when host kernel log
  retains them) and active build/execution step from progress events or log
  tail. Kills unexplained by local ceilings attribute as host OOM via
  `/proc/vmstat` (approximate: subtracts only
  `seeddesk-background-work.service` kills, not `sdsjobs*.slice` or
  `systemd-oomd`). Hand-run `--memory-mib` sets the whole subtree's admission
  requirement and kernel ceiling (default: 16 GiB ceiling, 4 GiB admission
  estimate). Sealed-test admission delegates its own ceiling to the kernel via
  `SEEDDESK_TEST_OWN_CGROUP` rather than demanding 4 GiB headroom inside 2 GiB.
- **Guests before compilers:** VM groups weigh 1000, other jobs 100 (guests need
  prompt CPU for interaction tests even when admitted compilers burst over
  target). The `work` leaf (chat agents, tool commands, gate drivers) weighs 500
  (`BACKGROUND_WORK_LEAF_CPU_WEIGHT` in `root/spawner/background_policy.rs`, set
  by root holder at provisioning) and counts toward the CPU target. Without CPU
  delegation, jobs stay unweighted.

Enrollment uses the fixed privileged service and kernel peer identity before
fork/exec (`run-background`, `SEEDDESK_BACKGROUND_WORK_SOCKET`) for Mutator
sandboxes, brokered builds, manager validations, terminal jobs and hunt work;
visible Mutator, broker and ordinary apps stay outside. Broker validates
`cpu.idle`, effective CPUs and uncapped `cpu.max` before advertising the
endpoint; VM checks also verify I/O weight, memory high and OOM adjustment.

## The scheduler's own group

No separate group is created. Mutator's guardian runs `SDScheduler` as a child
in its own group (`PR_SET_PDEATHSIG` ends it with the guardian);
`scripts/sdscheduler-ensure.sh` starts a transient systemd user unit when none
runs. In the canonical checkout, it incrementally updates
`target/sdscheduler-build` on every call (compiling nothing when unchanged) and
replaces an idle service running an older build so pulled changes reach the next
`make run` without manual restart.

## What an admitted job holds

`SDScheduler` (`leaseHolder`, `sdscheduler/src/host.cpp`) creates one OFD-locked
immutable-token file per actual run (no fixed worker-slot table), preserving the
seal's path/record/byte/token contract in `SEEDDESK_TEST_WORKER_LEASE`.
`seeddesk_test_seal::admission::Lease` verifies lock liveness via `F_OFD_GETLK`
on an independent descriptor and identity via the token, refusing
stale/mismatched values. Each execution gets its own lease; nested tools use
only the verified assigned boundary and never forge grants from inherited env
vars. Descriptor inheritance alone never proves whole-tree cleanup (descendants
may close descriptors).

Sealed tests verify admission before starting; runner and Cargo wrapper pass the
lease to sealed copies. Copy 1 starts; later copies require expected footprint
(512 MiB or process's largest observed copy) + running-copy growth + 4 GiB
headroom within `MemAvailable` and applicable cgroup ceilings. See
[the seal](TESTING.md).

**No test runs beside the pool.** Use `./scripts/cargo.sh test`, the gate, or
`make job ID=<job> ONLY=<tests> REPEAT=<n>`. Each repetition and concurrent
flake-load lane gets separate admission. Never run test executables or busy
loops directly, or set/copy/forge a lease to bypass refusal.

## Queue order

`SDScheduler` has no SeedDesk-specific priority categories. Requests carry a
`queue` name and bounded signed `int64` `priority` tuple (<=32 elements; single
int -> `[n]`, empty -> `[0]`). Within a queue, tuples compare lexicographically
with implicit trailing zeros (`[a, b] == [a, b, 0]`, higher wins); ties break by
earlier submission time, then lower request ID.

Client-side tuple convention (opaque to `SDScheduler`):

- **Slot 0 (app tier):** `0` for Mutator and SeedDesk gates (other apps may pick
  positive/negative tiers relative to `0`).
- **Slot 1 (Mutator tier):**
  - `+100` (`TIER_HIGH_PRIORITY`): Priority work, `--high-priority` / Priority chats.
  - `+50` (`TIER_MERGE_MANAGER`): Merge Manager validations, its current repair chat, new-commit asset repo builds.
  - `0` (`TIER_NORMAL`): Normal chats.
  - `-50` (`TIER_APP_REBUILD`): auto-rebuild of unchanged asset repo after canonical SeedDesk moved.
  - `-150` (`TIER_RELEASE_GATE`): person-started Release Gate checks (request kind `release_gate`; [RELEASE_GATE.md](RELEASE_GATE.md)).
  - `-200` (`TIER_FLAKE_HUNT`): background Flake Hunt.
- **Slot 2+ (sidebar order & coordinator nesting):** 0-based sidebar row `r` ->
  `-(r + 1)` (`row 0 -> -1`, `row 18 -> -19`; unlisted `-1_000_000_000`).
  Standalone: `[0, tier, -(row + 1)]`. Coordinator tree:
  `[0, tier, -root, -child, -grandchild, ...]`; implicit trailing zeros let a
  parent's shorter prefix outrank its children while keeping the subtree ahead
  of lower rows. External parked-chat donations via `park_until_landed` prepend
  donor's `(tier, row_rank)` before the borrower tree's row path.

Required Flake Gates are their chat's work, not hunt. New app-commit
install/builds use `TIER_MERGE_MANAGER` (`[0, 50]`); automatic SeedDesk rebuilds
use `TIER_APP_REBUILD` (`[0, -50]`); both run in `queue = "main"`,
`request_kind = "app_build"`, preserving asset-repo attribution via `attempt_id`
(`asset-build:<repo>:<app>`). See
[repository builds](ASSET_REPOSITORIES.md#building-a-repositorys-apps).

Within a tier, chat-list order precedes all job heuristics; unlisted requesters
follow listed ones by explicit arrival, then stable identity. Optimize ready
jobs *inside* the selected request; critical path, successor count, VM duration
and nearest verdict cannot reorder competing requests. Queue order governs new
starts only—never killing running jobs or changing the person's mark, row or
queue.

Coordinator members inherit root's effective tier, row prefix and queue, keeping
member order via full ancestor path. Canonical-dependency waits lend standing
transitively without altering visible choices or recipient tree's queue.
Removing/taking over a child breaks that parent link; turning Coordinator off
keeps existing links. Mutator atomically writes effective `(queue, priority)` to
private `mutator-chat-standings/<chat_id>/standing.json`, bind-mounted read-only
into only that chat's gate sandbox (`SEEDDESK_SDSCHEDULER_STANDING_FILE`) so
multi-submit gates (Flake Gate repetitions, hand-over builds) read fresh
standing per submit, and pushes live `prioritize` updates to active/waiting
requests (matching `chat_id` only). Claimed
priority from a branch/frontend grants no authority.

`make build` and Restart SeedDesk's runtime build submit `build-runtime` at
`[0, 100]` in `main` via client subcommand `build-runtime`, never via
`SDScheduler` executable flags (which follow executable age, not the running
service's).

### Renamed queue fields

Before the rename the queues were called canals: requests, replies and
standing files named a request's queue `canal` (status: `canals`,
`canalCpu`). Until nothing older is left, both names travel, so no request,
gate or chat loses its queue or priority while old and new parts coexist:

- `SDScheduler` reads submit/run/prioritize queue from `queue`, else the old
  field (`kLegacyQueueField`, `sdscheduler/src/service.hpp`), answering `queue`
  only.
- `scripts/sdscheduler_client.py` sends both on submit/run/prioritize
  (`with_legacy_queue`) for pre-rename services and reads standing files and
  request summaries (`request_queue`) under either name.
  `SEEDDESK_SDSCHEDULER_QUEUE` needs no old name (older Mutators export it only
  beside a standing file, which decides, or as default `main`).
- Mutator IPC (`crates/seeddesk-workflow/src/sdscheduler_ipc.rs`) sends both in
  `prioritize` and renames legacy status fields on read
  (`adopt_legacy_queue_fields`). `standing.json` carries both keys because gates
  run their branch's client (pre-rename branches read only the old key and would
  ignore the file).

Nothing persisted keeps the old name: queue and Priority mark are sidecar bytes
(`S`, `1`), `standing.json` rewrites on every change, and fair-share accounts
are in-memory. Once SeedDesk has restarted with the rename (Guardian replaces an
older service once idle; `status` reports installed binary's `binary_sha256`)
and no open chat branch predates it, remove the old constant, its uses in all
three places, their lines in `TRANSITION` of `scripts/forbidden_text_check.py`
and this section.

### Fair queues and credit-based draining

Only Priority and Normal **chat** environments may use `side`. Merge Manager,
automatic app rebuilds (`app_build`) and Flake Hunt (`flake_hunt`) always run in
`main` with lower tuples so background work never claims a separate fair queue
share. Required Flake Gates follow their chat's queue. Only the person's
controls move chats between queues.

Queues get independent fair CPU shares regardless of cross-queue priority
differences (e.g. Priority in `main` cannot starve Normal in `side`). While >=2
queues contend (active, waiting or running work), `SDScheduler` tracks virtual
core-seconds per contending queue (`spent_core_seconds`, normalized to the
minimum contending queue and reset when <=1 queue is active so idle history is
never hoarded). Each pass awards the next start to the contending queue with
lowest `vruntime + live_cpu`, then highest priority tuple within it.

When a large/exclusive job cannot fit on a shared runner used by another queue,
the waiting queue accrues fair-share credit (wait code `queue_fairness`). Once
credit covers its proportional share of the runner's drain cost (bounded, with
runner-bound fallback for single-runner jobs), it claims `runnerDrainOwner` and
a `BackfillReservation` (short jobs still backfill before drain deadline), runs,
gets charged those core-seconds, and lets the other queue catch up. If no other
queue contends on that runner, draining is immediate.

## Active requests

Only active requests plan jobs. Up to `max-active-requests` (default 3) are
active; a waiting request outranking an active one in its queue activates
immediately. Further waiting requests activate (up to `2 * max-active-requests`)
while an online machine is mostly idle and no active request can start anything
there—planner refuses every queued job for build group, extra build for another
machine, missing capability, missing dependency/outputs elsewhere or a
standing-in proof (`StartRules`, `sdscheduler/src/planner.hpp`, shared by
planner and `Service::activate`). Per queue, the highest-ranked waiting request
that can start there activates even below others that cannot (using a machine
unusable by higher requests delays none; see Overtaking). Activation admits
nothing itself; every start requires measured room on its machine.

## Gate attempts

`SDScheduler` keeps each running gate's full progress in one attempt record
(`sdscheduler/src/attempts.hpp`), read directly by every display: Mutator
window's single `subscribe` stream (chat status line, Flake Gate panel, merge
manager line, Test Jobs page), `inspect_gate` and closing notice. No host or
daemon relays progress.

- Gates (`scripts/test_job_gate.py`, `scripts/flake_gate.py` via
  `sdscheduler_client.AttemptReporter`) hold open an `attempt` connection with
  attempt identity, request kind, chat, worktree and start
  (`SEEDDESK_GATE_ATTEMPT_STARTED_UNIX_MS`, from launcher). Each line sends the
  complete latest report: phase, followed request, earlier-gate proved jobs,
  passes later judged failed, forecast while taking newer code, gate's own
  finish estimate (shown only where the request cannot estimate), repetitions
  and outcome. Whole reports restore state across `SDScheduler`/gate restarts;
  reopening the same attempt preserves its first start and supersedes the
  earlier connection.
- Connection = lease: closing before outcome -> `detached`; outcome -> `ended`.
- `SDScheduler` joins report with followed request (same attempt only): job
  counts, queue standing, workspace prep, finish estimate, failed checks and
  running repetition. Holder phase other than `running`/`queued` displays as-is;
  otherwise the request decides.
- `status`/`subscribe` list held attempts, those released within 10 min and
  those ended within 1 min in `attempts` (`attempt_progress_v1`). A live request
  with no opened attempt (focused diagnostic) stands as its own attempt.
  `attempt-status` answers one attempt (ended or not) from the 256 newest unheld
  records or its newest in-memory request.
- Chat host snapshots name only the running build's attempt (no progress) and,
  for Flake Gate, only its own record (checks, which are established, the one
  repeated); window adds progress from the attempt. Merge manager snapshots name
  only the Flake Gate stage attempt (`live_gate::manager_stage_attempt`) and no
  validation progress; window derives validation's attempt
  (`live_gate::manager_attempt`) from its phase.
- A running gate naming no followed request (planning) counts nothing; one ended
  without one counts planned never-submitted jobs as pending beside earlier
  proofs.
- SDScheduler derives a sandboxed caller's `chat_id`, `request_kind`, and
  `attempt_id` from the outer sandbox process's starting environment (walking
  from peer pidfd up `/proc` parents to the ancestor in SDScheduler's PID
  namespace, reading `SEEDDESK_SDSCHEDULER_CHAT_ID`,
  `SEEDDESK_SDSCHEDULER_REQUEST_KIND`, and `SEEDDESK_GATE_ATTEMPT_ID`). Host
  callers outside sandboxes (same PID/user namespace) keep declared fields.
  Sandboxed `submit`/`run` take the sandbox's `chat_id`/`request_kind` (and
  `attempt_id` when named, leaving omitted attempts empty for runtime builds);
  `attempt` succeeds only when the sandbox has an attempt matching that exact
  id. Any new sandbox kind reaching the socket must have its own PID namespace
  and set its chat/kind on its outer process (else `attempt` is refused and
  requests get `request_kind: "unconfirmed"`).
- Pre-attempt services (until Guardian replaces them once idle after Restart
  SeedDesk) list none; Rust reader exposes live requests as implicit attempts
  (`sdscheduler_ipc::adopt_requests_as_attempts`). Remove once no installed
  service lacks `attempt_progress_v1`.

## Early occurrences

`after_occurrences` orders occurrences in one `job_specs` request (each waits
for named ones to pass). Optional `early_occurrences_over` (a priority) lets
occurrences skip waiting for ones they only follow while no other active or
waiting request in any queue at or above that priority has an unstarted job.
`Service::allowEarlyStarts` re-evaluates before every activation and planning
pass (never at submission): a later qualifying request holds back further early
starts while already-started ones continue. Other dependencies, planner rules
and measured room still apply, and lower passes rank first; without the field,
order is strict (unaware services ignore it).

Flake Gate sets `sdscheduler_client.EARLY_OCCURRENCES_FLOOR` above background
work so automatic app rebuilds and Flake Hunt never hold its runs back. Early
starts appear in the `Starting … early` line, `job_started` event and `status`
entry (`early`) so retained gate logs track frequency.

## Overtaking

A lower job starts only if it fits now without delaying the planned start of the
first higher job waiting for room on that machine (finishes before that start or
fits beside it). Forecasts never satisfy real dependency edges; a runnable
higher job is never bypassed for a lower one.

Model running reservations, finite remaining duration/growth, releases and
retained output allocation across all relevant bottlenecks, protecting the other
queue's entitlement and relevant future work. Stale/unknown observations retain
uncertainty; explicitly incompatible/infeasible work must be explained without
holding unrelated feasible work hostage. No hidden starvation override may
defeat class/list order. Numerical no-delay under stated forecasts promises
neither real completion times nor global optimality.

Disk forecasts refer to actual backing filesystems. Collection cannot clear
checkout outputs or the person's caches as an admission workaround; cumulative
bytes written, age or free space alone never reduce a live allocation
obligation. Component and checked-output publishers serialize each namespace and
check actual free bytes and inodes as chunks are written; LRU targets control
retention only (automatic collection may keep the newest complete oversized
entry), so they are not publication bounds and do not justify shared
reservations.

## One run serves every requester of a key

A queued job that may reuse a proof, is not a build, is not narrowed to specific
tests and is not needed by a waiting dependent waits for the proof of any
running proof-recording run of the same job key across any request
(`inFlightProofKeys`, `sdscheduler/src/planner.cpp`).

Without keep-going (`stop_on_failure`, `scripts/sdscheduler_client.py`), a
request drops queued jobs and admits nothing more after its first failed
non-extra job (running jobs finish). Asset repository builds submit each app as
its own such request so failure stops only that app's jobs. Independent test
occurrences and required Flake Gate repetitions remain independent executions;
Hunt intentionally repeats without proofs.
## Checked test builds restored from another checkout

Every checked test build (`scripts/test_job_rust.py build`) checks the store first ([`checked_test_reuse.Session.run`](TESTING.md#checked-test-builds-kept-for-other-checkouts)):
- Exact stored outputs: restore without compiling.
- Another checkout holds that key's producer lease: wait, then restore what it kept or compile.
- No entry: compile and keep outputs for other checkouts.

Store exposure (`sdscheduler/src/host.cpp`):
- Writable (`SEEDDESK_COMPONENT_STORE`, `shouldExposeComponentStore`): clean, non-ad-hoc build jobs only.
- Read-only (`SEEDDESK_COMPONENT_STORE_READ_ONLY`, `shouldExposeComponentStoreReadOnly`): ad-hoc runs (focused commands, footage recordings) and uncommitted-change builds; restores exact entries or compiles without a producer lease and keeps nothing (cannot plant entries).
- Neither: builds continuing past a known security advisory, and all tests.

Under a small declaration, `make footage` runs builds first as separate job requests to keep outputs, which its ad-hoc recording only restores (`docs/agents/reference/FOOTAGE.md`).

## Job selection, keying and proofs

`SDScheduler` selects and keys every job (`sdscheduler/src/selection.cpp`) from committed trees and the proof files it alone writes ([the proof store](TESTING.md#the-proof-store)). Under `selection_authority_v1`, the service answers selection whole:
- `plan` (read-only): pending jobs in run order — definition order, with the prior gate's `failed` jobs and pending jobs they depend on first. Each carries its key, `reasons` (`new`, `definition`, `host-needs`, `compiler`, `dependency`, `file` + group, `pulled`, `canonical`, `every-job`; read by check history), and `unkeyed` when a dirty asset repo reaches it (runs with that repo's working tree; reads/writes no proof). `base` `""` plans with no base (all unproven jobs and live checks pending). `key_jobs` adds exact keys and environment docs for named jobs whether pending or not; `head_tree` + `asset_trees` (`selection_authority_v2`) key them against a replacement tree (e.g. a trial merge).
- `submit` (`mode: "pending"`): selects identically and returns the `plan` of the exact queued jobs, so one selection decides and explains.
- `flake-plan`: per test job and changed flagged file it names, returns proof key, passes held, `standing`, and owed run numbers (after passes held); refuses dirty asset repos; applies merge manager's `SEEDDESK_GATE_REPAIRS` (refused unless naming the exact range; merge repairs count only resolution-edited files); plans pending clippy/format checks those files name, with reasons.
- `proof-status`: whether each key is proven. `flake-status`: passes held per flake key. `repository-acceptance`: which named apps a gate accepted at an exact SeedDesk and repo commit.
- Clean runs of defined jobs receive `SEEDDESK_JOB_KEY` and `SEEDDESK_JOB_ENVIRONMENT`.

**Git boundaries and safety:** SDScheduler runs Git only on SeedDesk's `--repo` tree and its linked worktrees, plus clones directly in `~/.local/share/seeddesk/app-repositories/<name>/.git` and their linked worktrees. `PlannedTree::open` reads `.git` directly without following links: a linked worktree pointer must target `<common>/worktrees/<leaf>` of an allowed repo, and that private dir must point back to the same tree. Repos with `extensions.worktreeConfig` enabled refuse linked worktrees. Any other tree refuses with `"SDScheduler plans only SeedDesk's own repository, its worktrees, and the app repositories' clones and their worktrees; <path> is none of these."` (plus `"This gate's scripts are older than SDScheduler: merge canon into the chat and run the gate again."` under `target/app-repository-snapshots/`). Every Git command uses `treeGit`: sets `GIT_DIR`, always `GIT_COMMON_DIR`, and `GIT_WORK_TREE` (`status` only); strips inherited `GIT_*`; reads no system/global config or personal ignore files (`core.excludesFile` empty, so personally ignored files count as untracked in every planned tree including SeedDesk and fail clean checks — use `.git/info/exclude`); sets every program-starting config key to start none; runs `status --ignore-submodules=dirty` (dirty nested repos stay clean, moved nested commits do not). Workspaces clone from the resolved common Git dir (never Git discovery). Job sandboxes see only that dir's `objects`, never `objects/info/alternates` (writable by chats); repos borrowing objects fail in-job Git commands with Git's own message until made self-contained (`git repack -a -d -k`, then delete `objects/info/alternates`). SDScheduler aborts checkout Git commands at 90 s, local workspace prep at 10 minutes, and both on stop (plain error); opens checkout/job-output files non-blocking; takes job exit status only from a regular file; and pauses/retries the listener on descriptor/memory exhaustion until stop. Tests and manual chaos soak whitelist repos via `SDSCHEDULER_TRUSTED_GIT_DIRS_FOR_TESTS` (never set by SeedDesk).

**Pinned commits and `run`:**
- `pinned_asset_commits_v1`: an `assets` entry may set `commit` (full object name), reading that commit from its `checkout` clone — never as a working tree (no clean check or dirty overlay, even in dirty requests); `asset_trees` still takes precedence. Missing commits refuse: `"Asset repository <name>: commit <commit> is not in <checkout>."` Gates send pinned repos via `pinned_clones` and snapshot commit (`asset_entries` in `scripts/sdscheduler_client.py`); older services receive snapshots.
- `run` walks up from its working folder to the nearest `.git`; outside planned trees (e.g. a repo inside a worktree), it runs as plain files without Git.
- `run_commit_v1`: `run` may set `commit` (full object name) on a planned tree, checking out that commit with Git data and never reading the working tree (no dirty overlay; dirty commit runs and missing commits refuse). `sdscheduler_client.py run --commit <commit>` sends it (never inside jobs; older services submit nothing and ask for Restart SeedDesk); `make test-vm VM_REVISION=…` places a revision's harness this way.

**CLI, probes, broker routing, and proofs:**
- Standalone parity without the service: `sdscheduler plan`, `sdscheduler flake-plan`, `sdscheduler dry-submit` (occurrence key, flake targets, whether a pass records a proof), `sdscheduler proofs <op>` (same proof reads/writes as the service).
- `tests/vm/pool_host_stand_in.py` takes all selection, keying, and records from the checkout's built binary, so Python test jobs using it depend on `build-sdscheduler`.
- Checkout-only harness state (guest recipe, VM image identity, capability skip contexts) comes from `scripts/sdscheduler_env_probe.py` (keys nothing): run as checkout code with no network, empty `/run`, only `keptHostPaths`, and only if each checkout is still the folder SDScheduler opened.
- Gate scripts carry no selection/keying/proof logic: `scripts/gate_plan.py` reads service answers for `make check`, `make flake-gate`, `make gate-info`, `make quick-check`, and the asset repo builder, refusing with `"Restart SeedDesk"` without `selection_authority_v2`.
- Chat sandboxes cannot reach SDScheduler sockets: `scripts/sdscheduler_client.py` sends read-only queries (`status`, `plan`, `flake-plan`, `proof-status`, `flake-status`, `repository-acceptance`, `first-build`) through the build broker (`--seeddesk-mutator-sdscheduler-query-client`), limited to checkouts in the chat's dir or Asset Repositories store (so `make gate-info` and `make flake-gate-info` work as on host). Focused runs on a gate runner server reach neither.
- Neither Python nor Mutator writes proofs: SDScheduler records passes; trusted host processes record repo acceptance, first builds, or a person's flake sign-offs via the admin socket (`accept-repository`, `record-first-build`, `sign-off-flake`, `sign-off-flake-run`).

**Export and fetch confinement:** Sandboxed callers may export into or fetch to only a folder they see writable at the same path as the same folder (`callerFolderFor`, checked in caller's view on arrival; unsandboxed callers skip view checks, fetches placed identically). Below that folder SDScheduler sees only its own view, where replacing a sandbox-protected mount entry drops the mount; thus any export (any caller) names only `target`, `.artifacts`, or subpaths thereof, and sandboxed fetches require a non-existent name. Every SeedDesk sandbox holding the socket binds its checkout writable at its own path and protects nothing with a mount at/below `target/`, `.artifacts/`, or any plain folder that the program or another sandbox of the same chat could rename to them.

## The Test Jobs overview

Mutator's **Test Jobs** sidebar button opens a read-only overview refreshing every 2 s from the window's latest scheduler-feed status — matching running gate lines ([Gate attempts](#gate-attempts)). Server gates name each job's running/waiting machine, including actual artifact delivery. Queue reasons distinguish preparation, admission, dependency/delivery, uncertain custody, and missing telemetry. Machines show actual whole-host observations with field-specific freshness (unknown/stale omitted). Never add an operation aggregate to admitted children or call missing CPU idle. Explain intentional idle time with current/forecast arithmetic, estimate source, limiting resource, and protected higher work.

Six pages:
- **Running:** running jobs under their owner in scheduler order (machine, elapsed vs. typical duration, current usage). Running/Queue tabs show counts, blank while scheduler status is unreadable.
- **Queue:** one card per waiting owner in scheduler service order: plain-word wait reason for ready jobs plus each waiting job.
- **All jobs:** declared jobs with sortable mean/largest duration, CPU, peak memory, and throughput from `SDScheduler`'s CSV run history (no machine column; aggregates across all machines while runners keep per-machine histories; wrapped header notes coverage). Expanding plots runs (24-hour, 7-day, 30-day, all-time; one point per run at end) with outcome/machine filters, zoom, pan, fixed-point selection, and baseline compare. Count/mean/min/max use all runs; median/P95 use streaming estimates; display uses a bounded extrema envelope; Export writes each matching run's row. Run details show only its own figures (no in-run samples/checks); missing data stays missing.
- **Files:** tracked canonical files ranked by pending jobs under actual mappings/dependency expansion; expand to definitions. Definition/mapping files have no fixed count (only changed entries affect jobs); unmapped files say so; exact proof reuse may still skip pending jobs.
- **Definitions:** SeedDesk/app job purpose, mapping counts/groups, proof reuse, dependency links; navigation preserves scroll and highlights destination.
- **Scheduler:** fleet scheduler publications, record by record.

Invariants and UI mechanics:
- Owner links open chat or Merge Manager; hunt/outside work and app builds have labels, no chat link. Diagnostic work (focused commands, focused VM cases, VM builds) appears in Running and Queue as SDScheduler requests.
- Catalog reads run off the window thread using tracked canonical files. Queue observations must match authenticated session and durable revision; page/stream large queues and disclose unavailable observations (never silently truncate or treat missing publication as empty). Read-only observation cannot change decisions.
- Never-started dispatches are not actual job executions; interrupted actual work is a run with explicit incomplete measurements. Record execution machine only — never forwarding-client CPU, I/O, memory, or log-delivery duration. UI aggregation and export preserve missing fields.
- Queries use one cancellable worker; only the latest request replaces data. Closed details release graph data; closing cancels without joining. Arrivals keep controls stable under pointer/press.
- Export runs on a worker via shared Save as dialog, streams to a temp file, publishes only on success, and replaces only with dialog consent. Broker runners write; agents see read-only history.

## Work outside a gate

```sh
python3 scripts/sdscheduler_client.py run --kind KIND --label LABEL -- COMMAND
```

Optional flags before `--` include `--memory-mib MiB`, `--root CHECKOUT`, `--cache NAME`, and `--local-only`, followed by exact argv. Inside a scheduler job, runs `COMMAND` directly.

### Named persistent caches

`--cache NAME` (or `run_adhoc(..., cache=NAME)`) gives an ad-hoc request a shared cache and per-disk cache parts across configured disks (`persistentCachePartsFor`, `sdscheduler/src/host.cpp`):
- **Shared cache (`SDSCHEDULER_CACHE_DIR`):** mounted at `/mnt/sds/cache/<name>` from `<stateDir>/caches/<name>` (local runner) or `<remoteBase>/caches/<name>` (server) for shared read-mostly inputs (e.g. ISO/base images).
- **Per-disk parts (`SDSCHEDULER_CACHE_PARTS_DIR`, `SDSCHEDULER_CACHE_DISK_DIR`):** each configured disk gets a private `0700` part beside `workspaces` — `<parent>/cache-parts/<name>` (`<storageDir>/.seeddesk-private/sdscheduler/cache-parts/<name>` for verified Worktree storage bases, `<stateDir>/cache-parts/<name>` for fallback local disk, `<parent>/cache-parts/<name>` for remote disks, or `<disk>/cache-parts/<name>` when a custom path does not end in `workspaces`). Available parts bind-mount at `/mnt/sds/cache-parts/<name>/<id>`, where `<id>` is the first 16 hex chars of SHA-256 of the normalized disk base path (stable across runs and Settings reordering, never a list index). `SDSCHEDULER_CACHE_PARTS_DIR` is `/mnt/sds/cache-parts/<name>` (cross-disk lookup/cleanup); `SDSCHEDULER_CACHE_DISK_DIR` is the chosen disk's part (most free space). Unmounted non-chosen disks are skipped without creating dirs on unmounted mount points; symlinks and foreign-owned dirs are refused. All three vars are reserved in `validExtraEnvName` and cannot be overridden via `--env`.

### Source capture and planning continuations

Mutator Full Repository diagnostics with a capture projection separate source capture, the unadmitted planner, and per-job scheduling:
- **Capture & manifest:** One admitted, proof-free capture freezes the trusted complete SeedDesk/repo inventory into private detached Git roots with complete reachable objects and no borrowed refs/alternates. Bind its completed manifest to the successful run and original publisher before planning; movement or incomplete inventory refuses. The installed immutable capture program keeps its inherited shared lease through actual exit and initial close acknowledgement.
- **Checkouts:** Frozen source is read-only; `.artifacts`/`target` project only authenticated output dirs. Each registration's build chain keeps its own writable checkout without a build lock while queued or repeating tests. Dirty Full Repository/`make job` planning uses the captured inventory and per-job scheduling, not one outer grant for all later work. Already-admitted direct leaves verify their actual lease.
- **Planning cache:** Publication passes original host dir descriptor and device/inode binding. Source and Hosts independently probe the actual host/cache; env hints, frontend paths, and guessed worker caches grant nothing. Creating an empty dir publishes metadata, not image preparation/admission. The planner sees the cache read-only; required guest/image metadata preparation is an independent proof-free DAG node on that authenticated host/cache.
- **Continuations:** Cross-native continuations bind original session/occurrence/job/run custody, source, and completion evidence. Metadata predecessors provide ordering only — never a proof, output key, or invented completion. Repetitions keep independent identities. Resolve native keys after real preparation; missing inputs stay explicitly unavailable.
- **Custody & cleanup:** Capture CPU can end before storage custody; initial, graph, queued/running, and result-consumer holds stay independent. Channel closure, planner death, and release intent alone prove no cleanup. Keep source/program pins for actual obligations; physical cleanup requires independently verified evidence. The QuickCheck direct-leaf contract alone does not prove broader dirty routes' projection, continuation, cancellation, or close paths end to end.

## The CPU target

Mutator Settings sets `cpu_target_percent` (10–100% of **worker** CPUs, default 80) in `<common>/seeddesk/mutator-settings.json`. Workers are reread each sample as Dedicated cores changes them; a changed CPU set resets measurement. Unreadable or out-of-range values keep the default without stopping work. SDScheduler watches the file, applying changes to new starts and its job slice's CPU quota (worker CPUs × target); lowering stops no running job.

## Causal test boundaries

`tests/vm/vm_acceptance/causal_wait.py` separates observer setup, one action, and completion: observations may repeat, actions do not; exceptions propagate; unmet predicates fail at their actual boundary with last evidence. Test clocks and event streams test ordering independently of host speed.

A queued pool wait is not a stuck test. After admission, use readiness predicates and bounded observers — never an overall gate timeout, assertion retries until green, removed oracles, or contention counted as passing:
- **Timeouts:** Scenario outcomes use `ACTION_OUTCOME_TIMEOUT` (30 s) or longer; negative observation windows keep their written duration (loaded guests/journald may deliver valid results seconds late).
- **Frames & input:** `settle_frame` requires a matching image; use `settle_frame_or_evidence` when the caller reports failure. Fixed sleep + one screenshot proves no readiness. Pointer crossings keep baselines before movement; modal chooser retirement waits for helper and surface. Activation waits independently for fresh canonical mapping, not client-ready markers.
- **Window walks:** Alt+Tab uses `keyboard.walk_switcher_to` (synchronized baseline, one press, its record, then another). Unrequested-window walks use `seeddeskctl observe-desktop` arrival ids and keyboard position; positive waits must neither expect events that legitimately never occur nor outlive their fixture.
- **Recovery & prompts:** Explicit device recovery stays bounded; final frames must match; transport errors never trigger recovery. PolicyKit waits for prompt or command exit before deciding whether to retype.
- **Native fixtures:** Use bounded, fixture-specific waits (`tests_prelude::test_budget`/`test_deadline` in Mutator, including completion upper bounds). Never widen production liveness deadlines for fixtures; inject a seam instead.
- **Supervision:** Shared `process_scope` owns launch, cancellation, profiling/progress, and descendant cleanup for jobs, outside commands, and test runtime (reaping adopted orphans while the principal runs). Cleanup assertions check `/proc` liveness, not signal-zero group probes that count zombies. Focused Cargo commands share this child boundary ([Test execution and interaction contracts](TEST_RUNTIME.md)).

## Shared compiler stores

Jobs of a workspace's root checkout share its repo's compiler store on the execution machine: `<common Git directory>/seeddesk/compiler-cache` (on servers, inside SDScheduler's bare push repo `repositories/seeddesk.git`), bound into every job sandbox as `SEEDDESK_COMPILER_CACHE`; sibling `component-outputs` goes to build jobs only. Nothing else collects server stores, which otherwise grow up to ~200 GB/day on busy servers.

SDScheduler collects every store (`CompilerStoreCollection`, `collectCompilerStore`, `sdscheduler/src/host.cpp`):
- **Discovery & trigger:** Workspace prep records machine, store, root checkout commit (newest first), and workspace folders (all configured disks + workspace disk, kept together across preps). Every minute, a dedicated thread (outside job slots, slices, and pool) inspects each store's machine: reads its non-monotonic wall clock (`date +%s`), reads the store's folders from `SDScheduler`'s in-memory folder history at that moment, and lists every `<folder>/sds-execution-*/data/target` and running run's `data/runs/<run>/app-targets` there (whichever SDScheduler created it) by symlink-resolved path. Within the 300 s clock margin (assuming no backward NTP step >300 s), folders recorded after the clock hold workspaces whose references are retained anyway. Starts an objects pass when `collection.json` says one is due (missing/unreadable = now) and `collection.lock` is unheld (tested without waiting or creating it).
- **Collector pinning:** Runs that commit's own collector (never SDScheduler's copy): `cache_maintenance.py --compiler-cache --workspaces-listed-at <clock>` ([shared compiler objects](CACHE_MAINTENANCE.md#shared-compiler-objects)), exported with `scripts/` via `git archive` from the store's repo into a private sibling `compiler-cache-collector.*` dir. Revisions supporting `--workspaces-listed-at` are pinned by `refs/seeddesk/compiler-cache-collector` in the store's repo (preventing GC after request refs drop and surviving restarts); older bases run the pinned one so old revisions don't block collection. Nothing pinned means no pass starts.
- **Sandbox & risks:** Runs detached in its own session (`nice 19`, idle I/O priority) in bubblewrap: fixed read-only root (`/usr`, `/etc`, and `/bin`, `/sbin`, `/lib*` links; `/` remounted read-only so host isn't listable), job namespaces + own network, private `/tmp`, `/var/tmp`, `/run`, only the store writable. Mounts only listed `data/target` and `app-targets` read-only at resolved paths (matching links named by `SEEDDESK_HOST_TARGET_DIRECTORY` and `SEEDDESK_HOST_APP_TARGETS_DIRECTORY`, resolved alike from workspace prep's `HOST_TARGET`); no chat sources, homes, or logs. Destinations through a sandbox-visible symlink make bubblewrap refuse. Workspaces on disks/working dirs absent from `SDScheduler`'s in-memory folder history — or active across a backward NTP step >300 s, a server working-dir change, or an `SDScheduler` restart — aren't mounted, so collection can prematurely retire references and unlink libraries used by running jobs. Removes its collector dir on exit; next start cleans any >1 hour old.
- **Pacing, overrides & failures:** `collection.json` paces passes: hourly, 1 minute after exhausting its time budget, 15 minutes after a busy pass. Stores whose repo has a maintenance tick (sibling `seeddesk/maintenance/objects.json` — canonical's, on the Merge Manager machine) defer to that tick, which also sees checkouts' links. Failures log to service output and retry next minute; no job waits on or fails from collection. After restart, the service knows stores/workspace folders only from post-restart preps (losing prior in-memory history while older workspaces may still run); a departed machine is forgotten until its next prep.

`component-outputs` is bounded by per-publication collectors on the publishing machine: LRU within 8 GiB for runtime component entries (`component_store.BUDGET_BYTES`) and 16 GiB in `checked-tests/` for checked test builds (`checked_test_store.BUDGET_BYTES`), each keeping its newest complete entry and entries being read.

## Evidence and diagnosis

Per-job diagnostic artifacts live in `.artifacts/test-jobs/runs/<job>/<run>/` (`output.log`, `result.json`, `progress/`); retain the 5 newest runs per job. Results retain verdict, exit status, check count, execution duration, and CPU seconds. Build timing retains 512 broker and 512 client records; VM causal progress retains a 256-entry/512 KiB ring and 8 completed failures per mode. These stores do not define a complete statistical cohort. Missing end timestamp means unfinished, never success. After kernel proof that an orphan lease is free, the janitor removes bulky inputs, preserves diagnostic evidence, and attempts an unfinished summary; running and pre-lease legacy dirs stay protected.

Use `inspect_gate` for the exact attempt's phase, process tree, waits, CPU/I/O deltas, and output. A heartbeat proves only a live connection. Cancel only with repeated fault evidence, then wait for descendant cleanup before rebuilding ([Investigating a gate](../mutator.md#investigating-a-gate)).

## Establishing the reliability target

Target: <1% unsuccessful first attempts of representative whole gates on a known-good unchanged revision under sustained contention. Count originals, retries, cancellations, and missing results. Product defects are not automatically flakes; one pass establishes no rate.

Summarize exact-revision outcomes with a one-sided 95% exact binomial bound: 0 failures in 8 runs leaves an upper bound >30%; 0 in 299 independent representative attempts is the first zero-failure sample <1%. Predeclare revision, load, cohort, and stopping rule; export before rolling retention loses members. Correlated runs need more care than independent-repeat counting.

Card-approved Full Repository soaks stay bounded to 1–8 runs per operation. Chat text cannot press **Start soak**.

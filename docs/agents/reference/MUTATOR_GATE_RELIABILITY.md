# Mutator gate reliability and recovery

Parallel chats own separate attempts, worktrees, private targets, and process trees;
`.git/objects/`, `compiler-cache`, and shared build/dependency caches are shared cooperatively
(not hard write-isolated). Contention may delay gates; cleanup must not invalidate another
chat's live files or signal its processes. Follow the
[agent recovery procedure](../validation.md#recover-a-chat-gate-from-its-recorded-state) before
choosing a recovery action.

## Investigating an active gate

`inspect_gate` and `cancel_gate` use this chat's host portal, need no VM lab, and stay
available while its worker runs. The broker refuses a second build in the same chat;
independent chats run concurrently.

1. `inspect_gate({})` default summary: exact attempt, committed revision, operation, offer,
   phase, queue status, elapsed time, recent output, retained log path, host pressure,
   `SDScheduler` requests/runs (`remote_runs`), and local wrapper process activity.
   `failure_diagnostics` adds bounded failed-test excerpts; `shared_vm_provisioning` reports an
   applicable shared-image builder; `view: "processes"` expands the local wrapper tree and full
   `remote_runs` list.
2. Compare repeated observations at a work-appropriate interval. Queueing and workspace
   preparation are not stalls. Heartbeats prove a live connection only; elapsed time or silence
   alone proves neither progress nor deadlock.
3. Pass a reported local `process_id` for threads, wait channels, and available syscalls.
   Heavyweight builds, tests, and VMs execute under `SDScheduler` (outside the broker wrapper
   PID tree); observe via inspection's `remote_runs` and the `remote_runs` /
   `search_remote_log` tools.
4. Once repeated evidence establishes a stuck test or failed helper, call `cancel_gate` with
   that inspection's `attempt_id`. Cancels only that supervised sandbox and matching
   `SDScheduler` requests, preserves source, and cannot publish acceptance. Stale attempts
   cannot cancel replacements; cancellation is refused once final publication begins.
5. Wait for cleanup, repair the demonstrated cause, commit, and run `make check`. Investigate
   recovery before calling a transient connection failure or resource wait permanently blocked.

See [Investigating a gate](../mutator.md#investigating-a-gate) for required scheduling and
attribution checks.

## Reading the retained acceptance

### Automatic parent and canonical merges through publication

A gate may finish on a commit different from its starting revision. When a clean canonical or
parent-branch merge changes job inputs, the broker updates expected acceptance and handoff
revision and re-enters the merged tree's `test-all.sh` before planning. Attempt, pinned app
inputs, and reusable passed proofs remain; planner, mappings, Flake Gate, and host/storage
checks refresh before merged jobs run. An offered tree the old interpreter cannot key
conservatively changes every planned job; a newly needed flake proof can still refuse
acceptance.

Publication requires clean HEAD; `scripts/test_job_gate.py merged` confirms the broker's
expected revision and that HEAD contains the starting commit. Staged edits, untracked source,
or an unrelated HEAD move refuse publication. Closing result, wake, and offer name the final
accepted merge. Supported merges need no second `make check`; passed jobs alone never prove
publication succeeded. Inspect retained acceptance before retrying an older attempt that
rejected a source change (`scripts/check.sh`, `gate::tests::publication`).

### Inspect the exact accepted revision

Pass an exact 40-character `commit` to `inspect_gate`. `retained_acceptance` reports proof
presence, accepted source/runtime commits, preview, verdict, and `stands_for_requested_commit`
(including `active: false`). Inactive gates cannot distinguish accepted, unfinished, cancelled,
or never-started work; absent proof does not mean a failed gate.

Inspection is read-only—cannot offer, refresh, or force Try or Merge (those require the
broker's durable exact-commit acceptance). Read the actual offer from that result or
`make gate-info GATE_INFO_FORMAT=json`.

## Reading a gate's retained output

`failure_diagnostics` retains up to 8 KiB of failed Rust/Python test excerpts (names,
locations, per-job log paths) apart from the ordinary tail; it can show a running job's first
cause without changing verdict or scheduling. Wakes retain excerpts across recovery; overflow
directs to the full log ([Failed-test diagnostics](TESTING.md#what-a-gate-does-at-a-failure)).

On log-creation success, authoritative and Flake Gate attempts write
`$SEEDDESK_MUTATOR_CHAT_LOGS/<chat>.gate-<attempt>.log` (linked beside the chat transcript;
readable while running, after parking, and after restart). Paths appear in `make check` /
`make flake-gate`, `inspect_gate` (`output_log`, or `latest_output_log` when idle), and parked
continuations (`Output (complete, retained):`). Do not rely on reaped-client redirection,
resumed `/tmp`, or in-memory tails.

- `SEEDDESK_GATE_LOG {…}`: chat, attempt, exact commit, operation, preview, actual offer,
  worktree, timing record, start time.
- `SEEDDESK_GATE_LOG_END {…}`: result, process status, elapsed time, produced/retained byte
  counts (missing footer supplies no terminal verdict).

| Result | Meaning |
| --- | --- |
| `passed` | Passed; proof retained. A Flake Gate proof is not acceptance. |
| `failed` | Failed, or publication rejected nominal success; read reason, including exact canonical commit to merge. |
| `host_unusable` | Host condition blocked validation with no candidate failure; passed proofs remain, candidate unjudged. |
| `cancelled` | Exact-attempt cancellation or Stop ended the attempt. |
| `interrupted` | Broker stopped it; `ended_by` identifies client departure without parking or host shutdown. |
| `error` | Broker could not complete the attempt. |

Logs retain both output streams and broker messages as UTF-8 (invalid bytes and NUL -> U+FFFD),
keeping the first 16 MiB and last 1 MiB with an explicit omitted-byte count; raw, unpruned by
count or size.

- **Diagnostics & write errors**: Source-preparation refusals leave no log. Brokered
  diagnostics write `.artifacts/diagnostic-output/<attempt>.log` (header/footer markers,
  operation/command), named in inspection and wakes. Children may declare completed attempts
  and bounded measurement JSON in `report_to_coordinator.diagnostics`; host preserves them
  before reporting and returns `evidence_manifest` (delivered to coordinator, exposed in
  `fleet_status`) for post-reclamation review
  ([child reports](MUTATOR_WORKSPACES.md#coordinator-chats)). Shell-local `make job` and soak
  members create no such log. Unwritable logs are reported; disk exhaustion detected while
  retaining output is a host condition even if verdict cannot be saved; other diagnostic-write
  failures do not judge source.
- **Attribution & isolation**: Before attributing a failure, search all retained gate logs for
  its exact line (“Has another commit met this failure?” in [TESTING.md](TESTING.md)). Logs are
  transcript-class build outputs (not private sidecars or content-free performance records);
  brokered builds receive neither logs nor their view. Inspection pins process start
  identities, checks ancestry, and reads only regular-file log tails without consuming pipes or
  moving writer offsets, under bounded process, descriptor, output, and time budgets.
- **Cleanup diagnostics**: Post-build fresh-install and VM-input cleanup drains stdout and
  stderr concurrently, keeping the last 64 KiB each in memory; earlier bytes become an explicit
  omitted-byte marker before the broker stores the diagnostic in the attempt log. Inherited
  pipes still open after helper exit get an unfinished-stream marker after bounded nonblocking
  drain. Applies only to cleanup log text—never machine replies, Test Job facts, proofs, or
  receipts. Cleanup stops its process group before reaping the leader; new
  cancellation/host-stop requests end it via the ordinary tree reaper. Already-cancelled builds
  still run cleanup to reclaim stopped inputs.

## A gate waiting for the shared provisioned VM image

VM jobs reuse sealed images matching recipe and cache identity; cache misses serialize on a
global builder lock whose acquisition budget equals the holding builder's full budget
(`CACHE_PROVISIONING_SECONDS` + `CACHE_BUILD_FINISHING_SECONDS` in
`tests/vm/vm_acceptance/configuration.py`).

Read `shared_vm_provisioning` in `inspect_gate` or periodic “Waiting for the provisioned VM
cache” lines. Shown only for attempts that may boot this image—authoritative gates,
`make test-vm`, `make test-all-profile`, and unclassified attempts—not Flake Gates, focused
commands, VM lab builds, or fresh installs.

Records contain image identity, phase, terminal failure category, package-store counters,
origin failures/attempts, last progress, deadline, and acquisition provenance (no paths, origin
URLs, commands, or guest output; unobserved counters are `null`). Read `record_age_seconds`,
`last_progress_age_seconds`, `publisher_process_live`, and `past_deadline` together: records
can lag or outlive publishers, and rising origin failures without completed downloads suggest a
mirror problem. Replacement builders publish their own records; publishing is best effort and
cannot fail a build. **Only the kernel lock establishes exclusion**, not advisory claims. Chats
read `builder-status/` in read-only `$SEEDDESK_SHARED_VM_CACHE` (writer:
`tests/vm/vm_acceptance/builder_status.py`; broker reader:
`crates/seeddesk-mutator-backend/src/gate/broker/shared_vm.rs`).

## Waiting for the tree-check scan slot

On cache miss, checks sharing a writable store serialize scans. While waiting on that exact
lock, `inspect_gate` (either view) shows `tree_check_scan_slot`: state `queued`, waiting PID,
acquisition time/age, and holding scan's chat and attempt when published (non-chat scans can
also own the slot).

`scripts/tree_check_memo.py` publishes fork provenance in `tree-checks/.scan.lock` and ties
optional `.scan.gate` identifiers to that acquisition by nonce. `gate/broker/scan_slot.rs`
matches host kernel flock and waiter by device, inode, and process identity (publisher PID is
sandbox-local). Stale publications or waits on other files never establish a scan wait; missing
evidence leaves ordinary process checks in force.

While queued here, the observer tracks CPU and I/O counters of the scan and forked workers. New
acquisitions start a fresh observation window; elapsed time gives no progress credit. Repeated
no-progress samples or a dead acquiring process can wake the waiting chat, naming the scan for
investigation without cancelling the waiter. Short successful park confirmation still skips the
process walk.

## Park the provider during a healthy gate

Start the required gate, finish independent work, stop unrelated background tasks, then call
`inspect_gate({"park": true})` once when healthy broker-owned work is all that remains. Parks
the exact current attempt, including planning or sandbox preparation once committed source is
known (no job process, classified preview, VM lab, or consent card needed; do not wait-loop
through preparation). `park_gate` remains available for an exact `attempt_id` already in hand.

- **Success**: starts “Parked.”, confirming `parked: true`, attempt, revision, operation,
  phase, queue status, elapsed time, log, up to 3 final nonempty output lines, and offer
  (~1 KiB; no process walk). Write needed status and end the turn **without another tool
  call**. Mutator owns observation: no periodic commentary, polling, or overall gate timeout
  applies while parked.
- **Refusal**: starts “Nothing was parked.”, returning `parked: false`, reason, and requested
  inspection. Prevented by absent attempt, unknown source, cancellation, publication, unsaved
  conversation, pending agent work, or working background subagents. Working background
  subagents refuse *every* park (including landing, restart, and timed parks), naming count and
  up to 3 descriptions (parking ends them with the provider). Subagent = any reported
  background task except shell commands (`local_bash`) or monitors (`monitor_*`)—counting
  unknown kinds and tasks beyond the described prefix—plus Codex collaboration threads
  (`ConversationCore::background_subagents`, `background_subagents_refuse_parking` in
  `parked_turn.rs`).
- **Handoff & invariants**: `parked: null` means unconfirmed handoff—inspect before acting.
  Admission rechecks the exact attempt under lock and never follows replacements. Preparation
  refusals wake once with exact result and create no proof. Parking starts/retries no gate and
  changes no validation arguments.
- **Host ownership & notices**: Before adopting the connection, the host saves attempt,
  revision, model, and continuation identity; after the asking turn ends, it drains complete
  provider output and usage, then reaps provider and tool watchers while the sandbox continues.
  An unparked build client that disconnects (e.g., on a shell timeout or terminated background
  shell) also hands its wait to the broker rather than cancelling the attempt: output pumps keep
  draining into the retained log, acceptance or diagnostic completion records normally, and a
  non-cancelled non-preview attempt finishing before the turn ends is held as an owed
  completion. Unless already acknowledged via `inspect_gate`, `mark_done`, a newer attempt, or
  Stop, the host delivers it once at turn-end and refuses detached retirement while either an
  active wait or an owed completion remains (retirement is not Stop). Stopping an unparked
  attempt therefore requires `cancel_gate`, explicit Stop, host shutdown, or an unexpected
  provider exit (each cancelling active non-preview attempts explicitly rather than relying on
  the build socket closing). Progress notices go directly to the person outside model input:
  authoritative headers show counts and any ETA; Flake Gates show the changed test and current
  run of 5, with no overall deadline.
- **Observer sampling**: 1 sample per 30 s of behaviour time across re-parks; gate activity
  (output, phase changes, completion) triggers non-counted checks reporting verdicts or
  failures only. Counted samples evaluate `SDScheduler` first (`remote_runs.requests`,
  `remote_runs.runs`). Requests in `waiting`, `queued`, or `preparing_workspace` with no active
  runs reset the observation window, raise neither stall nor coverage wakes regardless of wait
  time, and restart counters once running. Active runs progress via `started_runs`,
  `finished_runs`, per-run log/CPU progress, completed jobs, or gate output; speculative
  `extra` builds without detail entries never trigger coverage-loss warnings. Purely local
  broker commands (`make fmt`, `make tree-check`, pre-submit planning) fall back to local
  leaf-process CPU/I/O/wait inspection.
- **Coverage, finishing & stalls**: Progress resets suspicion. Preparation without a sandbox
  and post-sandbox finishing phases (`cleaning stopped VM inputs`, `validating output`,
  `finalizing`; `GATE_FINISHING_PHASES` in `gate/broker/state.rs`) never count as missing
  process coverage: no gate process exists while the broker records the result and the verdict
  wake follows, so missing processes and failure evidence raise no wake there; only a result
  still unrecorded after 20 samples (10 min) wakes once, stating no result was found and no
  success is inferred (retained log footer writes late here, so it cannot tell finishing from
  lost). Changed failed-job counts, failed checks, or retained failure excerpts wake
  independently of progress after a 5 s hold (immediate failure+exit wakes once with verdict
  and excerpts instead of failure evidence plus a verdict lookup). Four consecutive samples
  with incomplete coverage and no positive progress raise a coverage warning (coalesced across
  re-parks until positive work rearms it). Stall wakes fire once per unchanged evidence
  snapshot across re-parks for that broker lifetime (restart starts afresh). Unchanged-wait
  evidence never proves a hang; the observer never cancels or accepts work.
- **Regression fixtures**: `gate/broker/parking_coverage_tests.rs` models `SDScheduler`
  waiting/queued/preparing phases, speculative extra runs, successive run starts/finishes,
  advancing jobs/output, mixed readable/unreadable logs, unchanged work, re-parks, local
  leaf-process stalls, end-of-gate activity bursts, bounded wait, and held failure.
- **Test signals & CPU**: `scripts/rust_test_runtime.py` signal reports include test name,
  signal, elapsed time, and accounted `wait4` CPU instead of claiming an assertion failure.
  Queueing, locks, dependencies, compilers, linkers, and another requester's work have no
  started-test attribution; observing a compiler, linker, or VM child disables it for that
  test's lifetime. VM cases keep scenario deadlines; shared-process Rust fallback selections
  and Python tests remain uncovered. CPU evidence changes neither exit nor cancellation
  handling; re-parking keeps the high-water mark, and another CPU wake requires 2× last
  reported CPU. Repair chats use the same observer without manager escalation.
- **Completion, wakes & Stop**: Completion/failure is detected after cleanup within 1 sampling
  interval plus bounded inspection cost. Wakes name exact attempt, commit, verdict, retained
  output, and any available offer; canonical conflicts name the exact merge and colliding files
  while preserving passed proofs. New input ends the park while the gate continues; the durable
  continuation precedes that input in the same turn, including mixed-model chats (waiting model
  resumes and owns the turn). Every wake ends the park: inspect evidence, report existing
  acceptance, resume unfinished work, or re-park the active attempt; never poll reaped handles
  or duplicate a gate. A Flake Gate pass requires `make check`; interruption resumes with
  ordinary `make flake-gate`. Stop cancels both parked and unparked active non-preview
  attempts, clears any owed detached completion, and retires a parked subscription without
  auto-restarting the provider; finished/publishing attempts cannot make Stop cancel a newer
  one, and person-triggered preview builds are unaffected.

### A parking turn ends with the agent's answer

All park calls answer while the asking turn runs. The agent reads confirmation, writes its
answer, and ends the turn; only then is its provider reaped (the saved wait already prevents
replacement or resumption). Parked notices and sidebar threads appear after reaping, below that
answer; a second park in the same turn is refused.

A turn ends when its provider rests with no events still being read. Background tasks do not
extend it and are reaped too; working background subagents refused the park, and the armed tool
guard prevents starting one. `mutator.parked_turn_finish` watchdog triggers forced cleanup
10 min after park confirmation, draining output and charging usage before reaping (shared
implementation: `crates/seeddesk-mutator-backend/src/host/runtime/parked_turn.rs`).

### A turn that ends with its gate unparked

Safety net: the host adopts and parks an idle live provider's running gate or brokered
diagnostic when no wait, message, question, card, handover, recovery, or subordinate work
remains (notice says Mutator parked on the agent's behalf). Working background subagents hold
it off (often waiting on that attempt): the CLI wakes the agent as each finishes, and the first
turn ending with none working parks if the attempt still runs (`mutator_background_tasks` marks
the spell; `mutator_gate_wait_implicit` marks the ending park). Background shell commands and
monitors do not hold it off: even if the provider stops a shell client at its background time
limit, the broker keeps the attempt alive, adopts it into a parked wait if still running at
turn-end, or delivers its owed result once at turn-end if it already finished while the turn
continued. Idle `inspect_gate` also exposes `last_attempt` (outcome, elapsed time, tail, and
retained output log) and acknowledges any matching owed completion. Continuation states the
provider was reaped with those commands and subagents never are. Reports only the attempt's
end, not diagnostic wakes (repeated evidence must not become model polling). Stop and restart
follow ordinary parked semantics; a deliberately stopped provider cancels unparked non-preview
work, and an unexpected provider exit cancels any active unparked non-preview attempt before
ordinary recovery runs.

- **Recovery order**: Recovered authoritative-gate waits choose evidence in order: (1)
  attempt's recorded verdict, (2) durable exact-commit acceptance, (3) neither.
  `Rerun required: yes/no` matches that classification. Accepted work reports its actual offer
  and must not be gated again.
- **Auto-restart on interruption**: If an interrupted authoritative or Flake Gate keeps the
  same clean HEAD and chat stage permits, the host restarts the ordinary command itself, keeps
  the agent parked, persists the replacement attempt, and names the interrupted one in the
  eventual continuation (passed jobs/repetitions retain proofs). Changed HEAD, dirty source, or
  refused start wakes the agent with the ordinary recovery command. Results held for the merge
  stage also go to an agent receiving deliberate input.
- **Retirement & outbox**: On observed retirement, the host persists the verdict before
  delivery; a missing verdict falls back only to exact-commit durable proof (the wake itself is
  never proof). The host fences predecessor processes before recovery and recovers any unspent
  provider outbox without inventing restart messages. Capacity, consent, and uncertain-delivery
  holds remain; Stop retires the outbox, and archived chats never auto-start for one.
- **Merge-stage gating**: Once reported merge stage is **Merged**, a gate wake retires without
  resuming the agent (writing to the chat can resume it). Other reported stages, including
  Conflict, permit normal recovery. Until the host learns the stage or receives deliberate
  input, it persists and holds the result, preventing auto-recovery from reviving
  already-merged work.

## Saved wait ownership and recovery

Each host has one private suspension owner handling admission, handoff, and cancellation for
gate, landing, restart (timed parks are restart waits), and Release Gate waits. Existing
sidecar versions, transcript, outbox, proofs, and kernel locks keep authority; a saved wait
never proves live process ownership.

- **Durability fencing**: Publication/removal distinguishes uncommitted operations from
  committed rename/unlink with a complete or pending directory durability fence. Exact
  wait/continuation identities persist until fenced. Retries fence committed changes without
  recreating removed records; failures use bounded recovery backoff instead of per-tick
  filesystem writes.
- **Admission & failures**: Admission saves and fences before acknowledging or adopting a gate.
  Failed adoption keeps ownership until cleanup is fenced. Storage failure cannot pretend the
  asking turn ended; successful retry still permits its answer. Child-wake retries reuse
  already-committed instruction text. Failed Stop cleanup retains cancellation identity, blocks
  automatic wake/dispatch, and allows explicit retry rather than silently resuming.
- **Sidecar recovery**: Recovery reads every wait sidecar. I/O-only read failures retry;
  invalid or conflicting records block automatic continuation without deleting evidence or
  choosing a winner (history, snapshots, and drafts remain available; deliberate input can
  retry repaired records). Recovering host's Stop can cancel conflicting readable waits,
  cancelling only a gate's exact saved attempt; unreadable records make that host refuse
  cancellation rather than guess. Other chats remain independent.

## Parking a focused command or another diagnostic

Run commands that may queue via `make focused CMD='<command line>'`. The broker runs it from
the worktree in the local build sandbox (read-only proof/component stores) or on a gate runner
server from a worktree snapshot; both have private `/tmp` and no VM hardware. Queued
shell-local commands rely on their tool client to retain the wait and report results;
requeueing uses the chat's current priority but starts a new wait.

`inspect_gate` identifies the diagnostic, bounded command/VM case, and queue status;
`inspect_gate({"park": true})` parks once source is known, including preparation. Queue waits
produce no diagnostic wake; running diagnostics use the same evidence observer as gates.
Completion resumes once with result and retained output—**never acceptance**—and recovery never
substitutes an old acceptance proof for a diagnostic result.

After interruption without a recorded result, a parked focused command can restart unattended
if HEAD is unchanged and the broker admits it (dirty source, allowed by diagnostics, does not
prevent it); other diagnostics report unfinished because staged client settings may not be
reconstructible. While a diagnostic runs, the broker refuses other brokered builds and
diagnostics for this chat, including `make check`; `cancel_gate` targets its exact attempt. Use
`make test-vm` for a focused VM case (`make job` cannot provide KVM here). See
[Focused diagnostic entry points](../validation.md#focused-diagnostic-entry-points).
## Park until other chats' work has landed

Finish independent work, stop unrelated tasks, then call `park_until_landed`:

```json
{"chats": ["<exact 32-character chat identity>"], "wake_on": "all"}
```

Accepts 1–16 known chat identities; refuses a running own gate/diagnostic (park
an active gate first), pending agent work, or a trusted card (refusals begin
“Nothing was parked.”). Waiting on other chats hides your own offers—do not use
while your accepted offer still needs the person's press; the
[self-landing wait](#waiting-for-this-chats-own-submission) preserves its exact
submission's offers. `wake_on` defaults to `all` (every target lands; early wake
if one cannot proceed); `any` ends at the first target with either final
standing. Already-satisfied waits answer without parking. Every wake ends the
wait; call again if needed.

### Waiting for this chat's own submission

Call `park_until_landed` with only this chat's identity and `until: "landed"` to
land part of a task before continuing. The host refreshes worktrees and requires
exact final clean-commit acceptance; self waits forbid other chats and
`until: "done"`. Coordinator children, merge-repair chats, and chats carrying
delegated conflicts use their existing handoff paths instead.

Saved `submission` pins accepted SeedDesk and asset-repository commits (app
commits distinguish submissions sharing a SeedDesk commit);
`ManagerLandingRecord` must echo that identity (general markers and delayed
earlier reports cannot end the wait). Under the lifecycle claim, the storage
worker retains an exact source-commit-keyed landing marker via atomic sidecar
writes so different windows cannot overwrite another submission's marker;
recovery works after proposal archival without Git polling.

After the parking turn ends and its provider is reaped, manual and automatic
merge offers remain for that exact accepted submission (changed worktrees lose
them; other parks suppress offers). Self waits grant no approval, start no
merge, change no acceptance/automatic-merge policy, and add no inter-chat wait
edge—landing proceeds without the provider, including while waiting for the
person's merge press. Matching landing answers immediately or wakes once naming
canonical and asset-repository landing commits; withdrawal, blocking, or repair
awaiting the person wakes early with its reason. Input, Stop, durable
publication, recovery, and delivery retain ordinary landing-wait semantics.
Landing does not mean code is running; use `park_until_restarted` afterwards
when the next step needs the new host.

### Waiting until a chat is done

Use `until: "done"` with `all` or `any` when incremental landings are
insufficient (omitted `until` or `"landed"` uses the ordinary landing rule). An
agent's done mark fills once nothing remains to land; the person's row mark
fills immediately. Retains ordinary blocked/repair reasons plus archive/deletion
before completion. Resting without a filled mark and nothing on its way cannot
finish without action (reason names a missing mark or unfinished work); work
awaiting the person's merge press remains on its way. Notices and continuations
say “done”.

### Waiting for a coordinator's children

`park_until_children({})` follows current direct children (including newly
started; excluding archived, deleted, or taken-over). Wakes once on unhanded
reports, resting without reporting, unrequested archive of unintegrated work,
takeover, or input (integration alone does not wake). Implementation reports
carry commit, summary, verification, risks, acceptance, and app commits,
receipted before ordinary report messages can repeat them. Everything ready from
several children at that moment arrives in the same wake.

Admission needs a controlled child able to bring news on its own: an unhanded
report, or work since its latest handed final report/rest (interim report or
non-informational coordinator follow-up). Open children with handed news do not
count until a follow-up rejoins them to watched chats (later rest wakes once,
after the message was taken). Empty waits are refused; saved waits resume once
(including after restart, unhanded news first), survive restart, use queue
lending and deadlock checks, and preserve parent-only child integration.
Children waiting for instructions use `park_until_coordinator`.

### Waiting for a coordinator message

`park_until_coordinator({})` resolves the child's parent from its stored
relationship. Only a message, loss of that relationship, or a closed wait ring
ends it—a parent's report, integration, done mark, or landing is not a reply.
Shares durable admission, cleanup, restart recovery, and one-time delivery;
replaces no gate.

Child-news dependency lists hold exactly the counted children (unhanded reports
and working children, including followed-up ones), omitting children with handed
news so open integrated children do not appear to block the coordinator.

### A wake while the provider has no usage

While provider usage is exhausted, a wake stays one durable instruction: retires
the park without starting a model turn or discarding the capacity wait; existing
account refresh delivers queued work once usable capacity returns (no person
message or model polling needed).

`Landed`/`Active` badges do not hold queued wakes or generic continuations.
Merge handover retires the provider wait then standing, with a notice that it
will not continue automatically; work taken up afterwards can wait for capacity
and resume normally. Unapproved loaded previews hold generic continuations
(preserving the revision being judged), but specific wakes proceed. `Unknown`,
`Queued`, and `Merged` manager states stay fenced; `Conflict` returns work to
the agent. Restart and account handover use the same rule; eligible waits stay
the host's responsibility.

Usable capacity requires existing account/usage evidence (model/period limits,
quota failures)—a ready CLI alone is insufficient. Provider login needs a newer
successful reading below the relevant limit or a CLI-named reset; credential and
model capacity holds keep their own login/retry rules.

### What landed means

Merge manager proposal records and the chat store decide standing (no Git
polling). Windows report the newest landed proposal, progressing approved work,
and blockers for exactly the chats a host waits for; the chat store supplies
archive/deletion and a durable landing marker after old manager records retire.

A chat is **landed** when a proposal landed and no approved proposal remains
queued, integrating, in conflict/repair, or waiting to land; new unapproved work
does not undo an earlier landing (use `until: "done"` for completion). It
**cannot land without action** if its latest proposal is blocked with nothing
progressing, a repair awaits the person, it was archived/deleted without
landing, or its agent stopped with nothing on its way. Approved work can still
land after archive; a returned conflict stays pending until blocked; awaiting a
first merge approval is ordinary progress, not an early-wake reason.

Coordinator children land through their parent: unhanded commit report =
**reported**, commit in the parent branch = **integrated**; both end `all`/`any`
waits. Handed reports do not satisfy another wait for that child; an archived
child whose report was integrated stays integrated.

### The wait

The window reports immediately on target or manager-record changes regardless of
selection/list rotation. Satisfied `all`/`any` waits answer with standings and
ending reason; otherwise host saves `<identity>.landing-wait-v1` (≤ 4 KiB;
missing `wake_on` means `all`), answers, and reaps the provider after its final
answer (if no window answers within 30 seconds of session time, admission parks
and the first report decides).

Reports update stored standings, linked notices, and sidebar status without
model calls. While owed a result, the host stays alive and refuses detached
retirement. Ends once when `all`/`any` is met, a blocker appears, or input
arrives; Stop abandons without resuming. The ending persists before delivery
under a stable continuation identity (no duplicate recovery delivery); request
order breaks simultaneous final-standing ties. The continuation names ending
chat/reason, all standings, landed canonical commits, and transcript paths. Read
final reports:

```sh
python3 scripts/chat_transcript.py IDENTITY --answers-only --last 1
```

Input carries that continuation ahead of the message in one turn. Saved waits
survive restart without courtesy notices (absorbed into the continuation); mixed
chats resume the last model holding the turn. A Merge Manager conflict or repair
handback is input too: ends every saved wait (gate and restart waits included)
rather than being refused while parked, never counts as a wake without news, and
in mixed chats goes to the named model with continuation and instruction in one
turn. Saved-wait chats stay working rather than waiting for the person; every
resumption ends its wait.

### Rings

A cycle alone is not a deadlock—an `any`-wait with an exit can move. Using
`crates/seeddesk-mutator-backend/src/wait_graph.rs`, the window finds closed
components (accounting for `all`/`any` dependencies and approved work that can
land without an agent) and wakes only closed ring/knot members, leaving upstream
waiters parked. Each receives “the waits form a ring”, named members/route, and
options to take another branch's work, land its own first, or ask the person.
Links remain until every member wakes; approved work can break a knot, and
re-forming it wakes again.

### Agents that stopped with nothing on its way

The window reports an agent stopped only after its live host rests 3 minutes
(`AGENT_REST_SETTLES_AFTER`, covering normal gate/press/wake handoffs) with no
turn, background work, queued input, park, gate, accepted work offered,
unfinished offer report, or progressing merge press. Its reason names
uncommitted, ungated, or absent work; waiters are told to read the final report
and tell the person when only they can restart progress. Existing landings,
archived/deleted chats, manager-held proposals, and first-approval waits keep
their own standing; no host response means unknown, never stopped.

### What a wait lends, and what it shows

A landing wait lends its unused pool row/class to every dependency through
chains in `all` and `any` modes. The sidebar draws a thread from waiter to
visible targets (dimming landed ones) purely visually—moves and orders nothing
([Queue order](GATE_RESOURCE_SCHEDULING.md#queue-order)). Implementation:
`crates/seeddesk-mutator-backend/src/landing_wait.rs` (standings/records/text),
`host/runtime/landing_wait.rs` (host wait); hosted landing-wait tests cover the
real chat-host path.

## Park until SeedDesk has restarted

When a dependent step needs a **landed** Mutator, broker, or chat-host change
running, finish independent work, stop unrelated tasks, and call
`park_until_restarted`:

```json
{"commit": "<full 40-character landed canonical commit>"}
```

Omit `commit` to await the next SeedDesk session. Refuses unknown/unreachable
canonical commits and a running own gate/diagnostic; answers immediately without
parking if both running builds already contain `commit`. Never hide your own
unpressed offer behind this wait. On park, write status and end the turn—this
requests no restart and presses no control (the person uses **Restart SeedDesk**
after landing). Survives planned or unplanned restarts without model polling or
periodic commentary; reopening a window alone is insufficient (it can still use
an older host).

Condition uses launch `SEEDDESK_RUN_ID`, host build stamp, and matching-session
broker snapshot (old snapshots prove nothing; live identity queries can answer
first; session start ≈ capture time minus uptime to ~1s). Both running source
commits must contain `commit`; canonical advancement or restart onto a build
lacking it stays parked. Ending persists and delivers once with both running
source commits, session start, and inclusion result; courtesy restart notices
are absorbed, never waking early. Input wakes early with current facts, missing
evidence, and message in one turn; Stop abandons without resumption; every wake
ends the wait (call again if needed). Implementation: `restart_wait.rs`,
`host/runtime/restart_wait.rs` under `crates/seeddesk-mutator-backend/src/`.

## Park until Release Gate runs finish

To await Release Gate runs (`config/release_checks.json`, supervised by
`scripts/release_checks.py`) without polling or timed waits, finish independent
work, stop unrelated tasks, and call `park_until_release_check`:

```json
{"runs": ["20261216T210000Z-all-tests-a1b2c3"], "wake_on": "all"}
```

`runs` takes 1–16 exact `run_id`s or check IDs; check IDs resolve at park time
to their currently running exact `run_id` (refused if none runs, so later
unrelated runs never match). Refuses unknown/malformed IDs, active chat
gates/diagnostics, working background subagents, and pending consent requests;
never hide an accepted Merge offer awaiting the person's press. `wake_on`
defaults to `all` (every run settles: `passed`, `failed`, `cancelled`,
`interrupted`—with dead-supervisor detection matching `release_checks.rs`—or
`missing` if a pinned record disappears); `any` wakes on the first settled run
in request order. Already-satisfied waits answer immediately with settled
outcomes without parking.

Otherwise host persists `<identity>.release-check-wait-v1`, answers
`parked: true` with pinned `run_id`s, reaps the provider after the asking turn,
and shows watched check(s)/progress on the chat row. Watches spin-free via
`seeddesk_wait::Paths` (inotify on each `run.json`) and `seeddesk_wait::Process`
(pidfd on live supervisors; bounded recheck fallback only if pidfd cannot be
pinned). Survives Mutator/SeedDesk restarts, updates row progress under `all`,
wakes early on person input or interrupt delivery, and delivers one durable
continuation naming each watched run's `run_id`, `check`, `commit`, final
`state`, `detail`, bounded failure lines, exact run directory, `run.json`,
supervisor/step log, and artifact paths. Stop abandons the wait without stopping
Release Gate runs. Journal wait/cause: `release_check` / `release_check_result`;
`scripts/chat_status.py` reports `parked_until_release_check`. Waiting accepts
nothing. Implementation: `release_check_wait.rs`, `store/release_check_wait.rs`,
`host/runtime/release_check_wait.rs` under
`crates/seeddesk-mutator-backend/src/`; hosted tests in
`hosted_release_check_waits.rs` cover the real chat-host path.

## Park for a fixed time

`park_for` waits on time itself (accumulating evidence or external schedules)
when no event wait applies:

```json
{"minutes": 180, "reason": "Measure the Test Job timings from the gates that ran meanwhile"}
```

`minutes` is 1–1440 (a day covers overnight evidence/daily schedules; beyond
that the person stops expecting the chat—re-park on waking with reason restated
if truly needed). `reason` is one plain line ≤ 200 chars, shown on the chat row
as "Parked until <time>: <reason>" and in the transcript notice with the exact
wake time.

A restart wait whose saved record carries `timer` (duration, reason, start,
deadline in wall-clock ms) ending at that deadline rather than a new session.
Shares restart wait's request channel, admission (refused while this chat's own
gate/diagnostic runs or another request is pending), provider reaping, sidecar,
post-restart host takeover, early wake on input, Stop, and one-time
continuation. Spin-free: joins host `next_deadline`, recomputed from wall time
every pass and armed ≤ 15 minutes ahead so suspend or clock steps cannot leave
the wake late by lost monotonic time; deadlines passed while no host ran fire on
recovery's first pass. Continuation names requested time, reason, start, and
end. Journal wait/cause: `timer` / `timer_result`; `scripts/chat_status.py`
reports `parked_for_time`. Implementation: `timed_park.rs` with restart wait
files; hosted timed-wait tests cover the real chat-host path.

## Resource ownership under load

Each Cargo invocation gets a physical private home and inherited directory
descriptor for stable fingerprint paths; nested sandboxes resolve it before
mounting, no invocation deletes another's live view, and Cargo keeps target
locks. Successful runs try to retain fetched crates for reuse, verifying
lockfile checksums ([TESTING.md](TESTING.md)).

Cleanup signals process groups only before reaping leaders; runners pin
identities with pidfds, check parentage, adopt escaped descendants, and reap
zombies. Live descendants retain the job and pool place until killed/reaped;
kernel-stuck killed processes stay observable rather than releasing cache locks
early. Release workers finish before caches/snapshots release. Bounded command
readers cap retained output and do not wait indefinitely on descendants'
inherited pipes; guarded startup and controller preflight probes signal process
groups before reaping; clipboard readers start before producer completion.

Budgets: sandbox probes 90s, artifact probes 30s, workspace Git 120s, merge
validation prerequisites 10 minutes (`VALIDATION_PREREQUISITE_TIMEOUT`),
ordinary controller requests 30s. If a trivial prerequisite expires, inspect setup
waits/syscalls before widening deadlines (missing setup-stage measurement is a
diagnostic limit). Network/protocol operations keep their own bounds:
public-record requests race staggered IPv4/IPv6 routes preserving each family's
failures; transient reads retry visibly with jitter. Dependency security checks
stay mandatory; if a live dependency authority outlasts a response interval,
callers report the wait until it answers or disconnects.

VM jobs use normal pool admission and normally 2 guest vCPUs. Canonical
publication and mutable caches retain correctness locks. Each chat's VM/tool
gateway allows 32 concurrent connections for inspection beside long polls (not a
global gate queue; [GATE_RESOURCE_SCHEDULING.md](GATE_RESOURCE_SCHEDULING.md)).

## Host capacity

### Disk admission and recovery

Broker/manager check disk before sandbox start, gate before planning jobs, and
each VM job before boot, measuring actual backing filesystems (targets, VM
cache/artifacts, scratch, shared Git bookkeeping, proofs, components, pool
state, logs). Bind-mounted files are measured themselves; another disk's
worktree cannot hide full shared storage. `scripts/host_storage.py` defines
admission estimates: same-filesystem needs add; aliases of one purpose count
once. **Estimates, not reservations**—registry gates' VM jobs still check their
own needs; unrelated writers can exhaust space after admission.

Refusals name **SeedDesk host unusable**, filesystem, available/needed space,
and recovery. Late `ENOSPC`/`EDQUOT` stops new job starts; job-local conditions
leave independent jobs running. Once running jobs finish, any candidate failure
wins exit 1; only host conditions produce exit 78 and final line-start
`SeedDesk host unusable: `. Passed proofs stay; does not judge the candidate or
train gate-duration/check history; manager waits for host recovery instead of
asking for source repair. Only that explicit final line is authoritative (not
quoted disk phrases); failed-job tails are indented and passed logs cannot
supply the verdict. Python records original `ENOSPC`/`EDQUOT` exception chains;
failures without an explicit host report require independently measured
byte/file-entry exhaustion. Compiler errors scope to the failed build command.
Unreported failed jobs are checked for < 256 MiB or no file entries on output
filesystems. Tests do not inherit gate disk budgets (fixtures cannot be judged
against them). See `scripts/host_storage.py` for classification details.

After reclaiming space, run ordinary `make check` on the **same clean commit**.
Passed jobs retain atomic input-keyed proofs (`GATE_FRESH=1` does not discard
them); failed proof writes leave jobs pending. Interrupted jobs have no proof;
interrupted VMs boot a fresh guest and rerun their whole case chain. Build jobs
rerun when pending jobs need outputs (proof is a verdict, not output). Partial
progress never supplies acceptance.

The VM janitor removes stopped `guest.qcow2`, `artifacts.iso`, and
`artifact-source` independently (even if note-writing fails); hard-linked
media/outputs remain wherever other owners link them, and logs/frames/small
diagnostics keep normal failure retention. Claims exact kernel leases (live
inherited leases and legacy unleased directories stay untouched). Runs at
VM/gate startup and post-sandbox in this worktree only. Explicit cleanup:

```sh
python3 -B scripts/host_storage.py clean-vm
```

Keep diagnostics; never remove another chat's targets/artifacts or delete build
outputs while a gate is running.

### Inotify and pipe capacity

Inotify instances/watches and pipe pages are per-user resources. Installed host
policy raises `fs.inotify.max_user_instances` to ≥ 1024 (preserving larger admin
settings); the broker only checks. The person installs/repairs the fixed host
package via `sudo make run-fast` from their own terminal per
[the split update procedure](ROOTLESS_LAUNCH.md#account-activation-and-the-split-update-command)
(separate from agents' unprivileged builds/tests; see
[Install footprint](INSTALL_FOOTPRINT.md#runtime-state)).

For a larger host, generate and review an unprivileged config:

```sh
python3 scripts/mutator_host_limits.py > /tmp/90-seeddesk-mutator.conf
```

Emits only three controls (preserving larger settings and unlimited pipe
allowances; allocates nothing upfront) with floors: 16,384 instances, 1,048,576
watches, and 262,144 pipe pages (1 GiB at 4 KiB/page). Smaller pipes must still
work correctly after the soft threshold is crossed. Admin applies from their own
terminal:

```sh
sudo install -o root -g root -m 0644 /tmp/90-seeddesk-mutator.conf /etc/sysctl.d/90-seeddesk-mutator.conf
sudo sysctl --load=/etc/sysctl.d/90-seeddesk-mutator.conf
```

Before raising another limit, inspect actual usage and the failing process's
limits. Prefer raising an exhausted configurable limit over serializing chats
(FDs, tasks, sockets, ports, disk have different authorities; RAM/storage are
finite). Higher limits never replace releasing owned resources on completion.

## Updating running work

Replacing the Mutator changes future launches (including Super+A); existing
windows, guardians, providers, and hosts may retain the old executable (registry
replacement kills none), and worktrees keep committed scripts until they
incorporate fixes. Future launches alone need no restart; active work needing
landed host changes uses [park_until_restarted](#park-until-seeddesk-has-restarted)
after independent work finishes (reopening can attach to an old host). **Restart
SeedDesk** closes applications; retained conversations, waits, and recovery
notices preserve work.

## Sustained contention and reliability measurement

[GATE_RESOURCE_SCHEDULING.md](GATE_RESOURCE_SCHEDULING.md) defines pool
admission, desktop priority, chat/manager/hunt ordering, causal waits, retained
measurements, and the whole-gate failure-rate target; use that evidence instead
of inferring a stall from contention.
## Keeping host-speed measurements out of correctness assertions

Correctness assertions check results; timing belongs in performance workloads:
even CPU time varies with cache/memory contention and frequency. Reports keep
wall/CPU samples and work size as diagnostics, never correctness thresholds,
flake-rate estimates or acceptance.

Rendering requires Vulkan loader and Mesa lavapipe on every supported host,
declared in its `test_environment`. Missing packages refuse with the profile's
repair command; unusable drivers fail rendering tests. No Vulkan capability
skip; tests run without `/dev/dri`.

## Keeping observation inside the command lifetime

Profilers preserve ordinary inherited descriptors, including Cargo jobserver
and fixture handles. Observation must not change executor, arguments, exit
status or lifetime.

`make check GATE_PROFILE=1` remains the ordinary authoritative gate: same
broker, sandbox, jobs, proofs, priority, parking, cancellation, recovery and
acceptance. Existing run logs/timings suffice; the attempt records observation.
`make test-all-profile` is a diagnostic through the same runner/pool: every job
once; ignores proofs, writes none; no acceptance. See “Profiling the gate” in
[TESTING.md](TESTING.md).

Observers and diagnostic reruns adopt/reap escaped descendants. Collection
failure/cancellation stops commands before cleanup returns, including children
ignoring termination. Reader threads finish after writers exit, without
mistaking a short scheduling delay for completion. Regression fixtures keep
descriptor, argument, status and cleanup coverage; timeout fixtures await
cancellation, not guessed sleeps.

## Flake Gate progress and recovery

`make flake-gate` has no overall deadline or acceptance receipt. It supports
exact-attempt inspection, cancellation, parking and a retained `flake_gate`
log. A pass requires `make check` next. After interruption, ordinary
`make flake-gate` keeps stored passing repetitions and runs only what remains;
proofs stand while their test-file contents match.

The GUI combines exact-HEAD `.artifacts/flake-gate/state.json`, live broker
state and SDScheduler's passing-run counts per flake key. Abandoned projections
cannot claim a running process. A person's sign-off reaches the store only via
SDScheduler's host-only admin socket. Test identity and key must still match at
the press; edits under an open card refuse it. At the press, the Test Worker
Pool drops repetitions a sign-off settles and stops any already running;
unrelated tests continue.

See [Flake Gate](TESTING.md#flake-gate-qualify-changed-tests-before-acceptance)
for selection, keys, five passing runs, sign-off and records.

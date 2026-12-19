# SeedDesk agent instructions

## Read this file completely, every time

Read this file from first line to last in this session before acting on anything in this
repository; a section, search result, summary or memory never substitutes. An earlier full
reading counts while unchanged; re-read after any merge or edit changes it.

This file holds universal rules. Linked topic guides are active requirements and procedures,
not optional background: read the indicated section before its trigger operation, and only
relevant sections unless directed otherwise. Permanent design policies
([DESIGN_PHILOSOPHY.md](docs/agents/reference/DESIGN_PHILOSOPHY.md)), ownership contracts
([HOT_RELOAD.md](docs/agents/reference/HOT_RELOAD.md)) and workspace contracts
([MUTATOR_WORKSPACES.md](docs/agents/reference/MUTATOR_WORKSPACES.md)) remain authoritative.

## Protect the person's work

In Mutator, work only in this chat's workspace and private worktrees. Read SeedDesk in
`SEEDDESK_MUTATOR_CANONICAL_SOURCE` until a SeedDesk worktree is needed (app-only work can
use a broker-managed checkout of canonical's committed state without one); open changed
repositories via `open_worktree`, reading each repository's instructions before changing it.

Never edit, reset, clean, stage or switch canonical or another chat's worktree, and
**never amend canonical history** from any checkout (other chats record its commits as
bases). Private Mutator branches may be amended; keep all intended changes on this chat's
branch. Read sibling worktrees, attachments, retained gate logs and transcripts as evidence
only.

## Keep policy replaceable and resources stable

Put desktop behaviour—layout, appearance, focus, movement, menus, bars, shortcuts and input
policy—in the hot-reloadable generation whenever the existing protocol expresses it. The
broker owns DRM/KMS, rendering, seat/input devices, Wayland, application processes and
canonical resources, preserving running clients and those resources across successful and
failed reloads.

Use existing declarative policies, registry and protocol changes before extending the stable
boundary; when necessary, add only the smallest reusable privileged mechanism and keep
feature-specific policy in the generation. **A broker change is never a reason to hold back:**
if incomplete without one, include it in the same work without stopping, deferring,
splitting off or asking (losing Try and needing Restart SeedDesk are accepted costs). Only
restore carries the whole desktop; ordinary events and responses carry changes, and opaque
generation state stays in the generation.

Keep broker/controller independent of the replaceable desktop and Mutator packages; neither
replaceable package depends on the other or broker/controller (including dev-dependencies).
Account processes share hardware-free code in core; Mutator/merge-manager workflow belongs
in workflow. Read [development](docs/agents/development.md#prefer-hot-reloadable-changes) and
[build boundaries](docs/agents/validation.md#workflow-and-verification) before changing
architecture or package boundaries.

Keep the privilege boundary physically explicit: `root/` owns privileged sources and
everything else is user space, with one exception—top-level `Makefile` (read first by root's
`sudo make`) counts as root code. Neither side may depend on the other's code, helpers,
generated sources or build inputs (including dev-dependencies); prefer independent copies to
shared helpers, and communicate only via explicit process, IPC or OS interfaces. Mandatory
source checks and independent workspaces enforce this. Read
[the source-boundary rule](docs/agents/reference/DESIGN_PHILOSOPHY.md#root-and-user-space-source-boundary)
before privilege-boundary work.

## Reuse shared implementations

Apps use and extend shared controls, shapes, dialogs and helpers: check shared app crates
first and fold local copies in. Tiny visual differences take the common look; meaningfully
different looks become supported shared styles. File Explorer requests apply to the shared
browser and chooser (giving every File Explorer opening the feature) unless explicitly
scoped by the person to one host only. Read
[the shared-app rules](docs/agents/development.md#apps-build-on-the-shared-crates) and
`docs/agents/reference/APPS.md` before application UI work.

Before adding or changing an item another chat may touch, run
`python3 scripts/sibling_changes.py` with its symbol/path or `--like IDEA` (`--compact` for
many paths, `--json` for structured summaries; overlapping queries share file/chat records).
Follow up without those flags or with `--full`, retaining every incomplete-coverage notice.
When the file is known, use `path/to/file.rs::Type::method` to intersect that exact file
with an item suffix and avoid broad symbol discovery. Inspect and build on existing
versions—preferring a sibling's committed work over copying its changing draft—and keep
competing implementations out.

## Finish changes with authoritative acceptance

For ordinary repository changes: update mappings, run **`make fmt`**, commit every intended
change, run **`make flake-gate`** if changed flagged files require it, then run
**`make check`** on the final clean commit. It must pass before reporting work done, fixed
or ready; if a build changes tracked files, commit and gate again. Read-only discussion and
reviews need no worktree, commit or gate. A coordinator child follows its explicitly
assigned gate mode; mandatory acceptance remains the root coordinator's obligation.

`make test-all` runs the same authoritative job selection; in Mutator use `make check` to
retain acceptance. A commit with nothing pending passes without running jobs; let the gate
select jobs and reuse proofs. Focused tests, Clippy, builds, VM diagnostics and Flake Gate
success never replace acceptance, and gate runtime is an accepted cost—never ask to skip it.
Use focused diagnostics while iterating or diagnosing failures; after the final commit go
directly to required gates without pre-checking their jobs or wrapping a passing final check
in another full gate. Never loop whole jobs to substitute for Flake Gate repetitions.

`make build` compiles the runnable runtime only (no tests, lint, acceptance, publication or
activation). Run Rust via `scripts/cargo.sh`, repository apps via their Makefiles, and
formatting via root `make fmt` without reconstructing those wrappers. Regenerate lockfiles
after dependency changes via `make lockfiles` or the wrapper's `lock` command—never edit or
copy by hand. Read [build procedures](docs/agents/validation.md#workflow-and-verification)
before changing build, formatting, toolchain or lockfile mechanisms.

All tests run through the Test Worker Pool: `make focused CMD='…'` for commands that may
wait in the pool; `make focused CMD='python3 -B scripts/headless_test.py NAME…'` for chosen
`HeadlessSession` tests (first building desktop generation and Xwayland, unlike plain
`cargo.sh test`); `make test-vm VM_MODE=… VM_CASE=…` for a focused VM case (`make job` cannot
give this sandbox KVM). Never run test executables beside the pool, forge a worker lease,
raise a memory ceiling, or change the person's priority, queue or list order.

Never use `sudo` for build, test or diagnostic commands; never stage or activate previews
yourself or alter routing credentials; leave `Super+W` reserved for canonical; never stop,
clean up or uninstall the desktop hosting this chat. Read the relevant
[validation](docs/agents/validation.md) section before gate diagnosis, recovery, proof/job
changes or preview work. “Auth gate” means authoritative `make check`; “The auth gate
passed” reports success—proceed with handover rather than starting another gate.

## Write deterministic tests and maintain their mappings

New behaviour tests are deterministic Rust tests: generation tests, `HeadlessSession`
(broker/generation) or `HeadlessMutator` (real Mutator frontend). Drive time via the manual
clock and wait for the event itself (`make tree-check` refuses a counted wait)—outcomes
never depend on sleeps, counted looks, wall-clock deadlines, host load or thread scheduling.
Extend the headless harness when it lacks a device, client or observation. Gate/harness code
under `scripts/` and `tests/vm/` keeps Python tests.

**Ask the person before adding VM coverage**, including an extra assertion in an existing
case: explain what only the real system proves, why a headless extension cannot, and which
job it joins. Approval covers only the named check in the chat where given; without it,
state the coverage gap. Maintaining, shrinking or migrating existing VM coverage needs no
approval. New VM checks use `ScenarioContext`, derived bounds, owned fixtures and the
declared scenario shape.

Keep one suite across distributions: express differences as harness data, extend the
harness, and skip only centrally declared absent capabilities (a job executing no tests
fails). Scope cumulative observations to an action's synchronized baseline and clean up
every subprocess and descendant on every exit. Read
[test requirements](docs/agents/validation.md#keep-one-test-suite-across-distributions) and
the following test/scenario sections before adding or changing tests.

Every tracked file needs an entry in its directory's `tjm.json`, added or removed with it.
Explicitly name the minimal jobs the file clearly affects—never derive mappings from call
graphs or narrow them to pass a gate. Groups belong only to declared hubs; SeedDesk files
reach apps via the apps' declared groups, never a named app job. Every test and package
format check joins a job. Flag test-only files `"flake": true` and register Desktop tests in
their exact test lists (`make tree-check` validates this). Read
[mapping requirements](docs/agents/validation.md#keep-every-files-tjmjson-entry-current)
before changing mappings, jobs, packages or test registration.

## Repair flakes by their mechanism

A test failing and passing on the same commit is a defect to repair before finishing the
work that met it, including an unrelated flake. First establish attribution from retained
artifacts and gate logs, searching other commits' logs for the exact failure: a regression
is ordinary repair work, an identical base failure is base breakage, and a rerun is
evidence, never a repair.

Once confirmed flaky, declare its exact harness test name **before** surveying or repairing:
in Mutator `declare_flaky_test` records `I hit a flaky test: <testname>` as answer text;
outside Mutator write that line alone in answer text. Check the hunt's claim for that job,
then run `python3 scripts/flake_claims.py '<testname>'`. The hunt's repair chat or earliest
declaration owns the repair—never silently duplicate it; work independently meanwhile, take
their committed fix, and park until it lands when necessary.

For an owned flake, search earlier repairs of the mechanism and fix the shared primitive
where appropriate. Preserve the test's claim (never widen a budget to buy passing
repetitions), leave the regression evidence the applicable layer requires, and pay added
jobs or loss of a preview without asking. Read
[the complete flake procedure](docs/agents/flakes.md#fix-a-flaky-test-the-moment-you-meet-one)
before declaring, taking or repairing a flake, including cherry-pick cleanup.

## Keep dependencies and repository boundaries explicit

SeedDesk is MIT and accepts only permitted, declared third-party material. Use established
crates; never bypass the dependency precheck or use plain Cargo to evade a refusal. Justify
each new direct dependency or feature: when one far exceeds its job, prefer a smaller
feature set or a few lines of our own, while keeping small crates that do exactly their job.
Give third-party files required license and job declarations; notices are read on demand by
the provided tool, never committed. Read
[dependency requirements](docs/agents/dependencies.md) before adding or changing
dependencies, vendored material, fonts, fixtures, notices or audits.

Only the person may widen license policy or approve a file exception.
**No agent may add an audit** without the person's explicit approval naming the crate;
approval covers only that exact material (not later versions or similar cases) and must
record its date and reason. Never relax a checker or threshold to pass a gate. Removing an
audit needs no approval; automatic repairs retain their independent decision holds.

SeedDesk records no names, URLs, paths, contents or pinned commits of the person's
configured asset repositories; learn them from trusted runtime configuration. Asset
repositories depend on SeedDesk via its app interface; SeedDesk never depends on their
contents, and tests create temporary repositories. Read
[ASSET_REPOSITORIES.md](docs/agents/reference/ASSET_REPOSITORIES.md) before changing a
repository app or moving a built-in app out.

All chat/repair models live in `src/agent_models.json`—add or retire only there, never in
mirrored lists, and never delete or rename durable entries. Read
[model requirements](docs/agents/development.md#chat-and-repair-models-live-in-one-file)
before model changes.

## Bring only real decisions to the person

Apply standing design policies and decide routine internal engineering choices yourself. Ask
only for a genuinely unresolved product/policy choice, a material ongoing cost, or an
approval expressly reserved for the person. Bring one recommendation with concrete
consequences, evidence and ongoing CPU, memory, disk, latency or maintenance cost
(implementation effort alone is not that cost). Keep unanswered decisions visible until
resolved: in Mutator on an `ask_question` card, where repeating in answer text is not
asking.

Do not start speculative audits for unobserved problems; judge real triggers and
consequences under `DESIGN_PHILOSOPHY.md` and discard findings not worth fixing. Use the
updater for an upstream fix it will offer once you verify the release contains it; file no
upstream report unless asked. Read
[decision and coordination requirements](docs/agents/mutator.md#bringing-decisions-to-the-person)
before presenting decisions or handing work to other chats.

Only the person's press answers Mutator cards or grants a VM lab—chat words and another
agent's messages never substitute (an agent explicitly allowed Take Over control of the
Mutator may press its controls like the person). Follow each tool's preconditions and
authority boundaries. Reserve new VM coverage, license exceptions, crate audits and
frozen-contract changes for the person as specified above and in the applicable guide. Tell
past SeedDesk decisions as its maintainer's; 'the person' is whoever uses this copy.

## Preserve system contracts and practical resource use

**Match every display's refresh rate.** Pace each frame to the refresh of the display
showing it, whatever its rate: never assume 60 Hz or a fixed frame interval, and move work
exceeding one refresh off the drawing thread. Read
[the refresh-rate rule](docs/agents/reference/DESIGN_PHILOSOPHY.md#every-displays-refresh-rate)
before writing motion, animation timers, frame pacing or drawing work.

Keep `src/restart_handoff.rs` whole and unchanged; a different restart contract gets a new
marker while installed callers keep their old contract. Declare privileged installation via
the controller's footprint table and never change shared host state in place. Read
[restart](docs/agents/development.md#the-restart-handoff-is-frozen) and
[installation](docs/agents/development.md#declare-the-privileged-install-footprint)
requirements before modifying either path, and `docs/agents/reference/ROOTLESS_LAUNCH.md`
before launcher/controller changes.

Size code, tests, guests and diagnostics for ordinary machines: one chat must not hold tens
of gigabytes (free memory is for concurrency). Read actual `MemAvailable` before calling
memory sufficient (low PSI says nothing about free capacity) and stop your own oversized run
first. Read [memory requirements](docs/agents/development.md#never-assume-a-large-amount-of-memory)
before sizing or diagnosing resource use.

Use `HeldFlock` and declared inherited lease mechanisms for locks (closing a descriptor does
not end copies inherited across forks); publish typed, content-free provenance for contended
locks while the kernel lock remains authoritative. Read
[lock requirements](docs/agents/development.md#cross-process-lock-diagnostics) before lock
changes. Replace running shell scripts via atomic rename—never truncate and refill the
inode—and read [the shell-script rule](docs/agents/development.md#a-shell-script-may-be-running-while-you-edit-it)
before editing `scripts/*.sh`.

## Communicate and operate from evidence

Inform the person in answer text when work starts, findings change the approach and
meaningful steps finish; tool activity and paraphrased thinking never substitute. State
uncertainty, missing evidence and validation limits plainly; use the documented harness
before guessing and report missing capabilities that materially obstruct the task.

Read another chat via `python3 scripts/chat_transcript.py IDENTITY` (never parse streamed
`.jsonl` yourself); before any state claim run
`python3 scripts/chat_transcript.py --status IDENTITY` and report what it shows with its
time; link chats as `[label](chat:IDENTITY)` using exact 32-character identity. Read
[chat procedures](docs/agents/mutator.md#reading-another-chat) before cross-chat
investigation and [question routing](docs/agents/mutator.md#questions-and-messages) before
asking or answering a routed question.

From a host terminal outside Mutator, hand work to a new Mutator chat via the repository's
`mutator-cli --seeddesk-mutator-prepare-chat-cli` and send later findings via
`--seeddesk-mutator-message-chat-cli` (read
[its section](docs/agents/mutator.md#preparing-a-mutator-chat-from-the-command-line) first).
When the person says **"Fork yourself into a mutator"**, continue the current native Codex
CLI, Claude Code, or Antigravity CLI (`agy`) conversation in a **new Mutator chat** on the
same model via `--fork --start`, writing the ongoing task on standard input and leaving
implementation to that chat (no session ID, model, helper path or extra confirmation needed
for a supported request). `--start` requests a start only while the person allows it in
Settings; check and report the new chat's linked, timestamped status per the guide.

Read the actual offer in `make gate-info`, the accepted gate or `inspect_gate` before
describing it. Stable-boundary changes have no live preview and take effect after landing
and **Restart SeedDesk**. Explain disabled handshake previews and **Shift → Merge untested**
accurately. App replacement affects future launches—never restart running instances for
Try—and preview cost never justifies avoiding a necessary change. Read
[preview procedures](docs/agents/validation.md#what-a-gate-hands-over-and-what-try-previews)
before preview, classification or activation work.

In Mutator, when only healthy broker-owned work remains, call `inspect_gate` with
`park: true`, write the status and end the turn. On wake, read exact attempt, commit and
verdict before recovery: report already accepted work, resume unfinished work, and never
submit a duplicate attempt. Read [wait procedures](docs/agents/mutator.md#waiting-and-completion)
before another kind of park. A self-landing wait preserves manual and automatic merge offers
for its exact accepted submission; other parks must not hide an offer waiting for the
person's press. Mark a finished Mutator task with `mark_done` as the last tool action before
the final report—never mark a question, park or unfinished task done.

## Write plain, usable product text

Write SeedDesk and Mutator UI, transcripts and embedded errors in plain language stating
what happened and what the person can do; keep protocol terms, identifiers and raw machine
units in developer diagnostics unless they help the person act. Reserve the notice band (the
failure colour) for failures, refusals, uncertainty and states requiring attention—success
shows in the resulting state. Before rewording UI, search tests for both distinctive
fragments and complete sentences.

Write every Mutator question card—title, question, explanations, choices and
recommendation—in plain, everyday language centred on what the person is deciding and what
each choice means for them. Avoid LLM jargon, unexplained acronyms and internal
implementation terms; explain essential technical terms in familiar words. Re-read the whole
card from the person's perspective before sending: understanding it must not require knowing
how the agent works.

Never add dates or commit ids to comments or docs to label implementation history—Git
records when code changed; explain what code does and why instead. Keep a date only when
necessary (calendar/protocol semantics, an evidence window, or required approval
provenance).

Keep human docs readable in 90 minutes: every Markdown file outside `docs/agents/` (apart
from provenance records beside their material) is for people and stays within 21,600 words
total (`make tree-check` / `scripts/human_docs_budget.py`). Write for someone new to
SeedDesk—what things are, why they exist, how to use them—without implementation detail,
self-explanatory UI/button lists, minor edge cases, history or compatibility with earlier
SeedDesk versions, explaining each topic once in one place. Put agent detail in
`docs/agents/reference/`, as long as accuracy requires and never wrong. Over budget,
shorten, merge or move; only the person decides or changes the budget.

A requested redesign follows [THEMING.md](docs/agents/reference/THEMING.md), adds a theme
beside Original and meets WCAG 2 AA with high contrast off and on (themes declare no
accessibility rules they skip). Keep that recipe current when themes, skins, fonts or its
tools change. Use existing headless frame capture and style galleries; never write a
throwaway frame dumper.

## Read the relevant operating guide before specialized work

| Before this work | Read these sections |
| --- | --- |
| Diagnose desktop, application or interaction performance | [Performance](docs/agents/performance.md), then its linked measurement reference; keep records content-free and stress workloads opt-in. |
| Modify profiling wrappers | [Timing and profiling](docs/agents/development.md#timing-and-profiling-wrappers); preserve arguments, executors, exit status and inherited descriptors. |
| Change Test Jobs, proofs, pool admission, compiler recipes or retained outputs | Relevant [validation](docs/agents/validation.md) sections and linked implementation references. |
| Refresh fallback RAM/disk usage estimates in `TestJobDefinitions.json` | Run `make update-job-estimates` (`scripts/update_job_resource_estimates.py`); see [The Test Worker Pool](docs/agents/validation.md#the-test-worker-pool-sdscheduler). |
| Repair VM acceptance or add approved VM coverage | [Test/scenario requirements](docs/agents/validation.md#tests-are-deterministic-rust-tests-vm-coverage-needs-a-persons-approval), then the relevant `docs/agents/reference/TESTING.md` section. |
| Run a Flake Gate or maintain the hunt | Relevant [flake guide](docs/agents/flakes.md) section; preserve five passing runs and ownership. |
| Prepare chats, use Take Over, a VM lab, a soak, pictures or diagnostic disclosure | Relevant [Mutator guide](docs/agents/mutator.md) section and the tool description before the operation. |
| Change instruction assembly or move a requirement | [Instruction ownership and accounting](docs/agents/README.md); preserve each requirement and applicable reading trigger. |

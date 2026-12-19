# Agent requirements: Development

Read the section root [AGENTS.md](../../AGENTS.md) routes here before that operation. These are active requirements; root defines their scope. Paths are repository-relative; linked manuals remain authoritative.

## Prefer hot-reloadable changes

- Start with [`crates/seeddesk-desktop/src/main.rs`](../../crates/seeddesk-desktop/src/main.rs) and its [serializable protocol](../../crates/seeddesk-core/src/desktop_protocol.rs); [DESKTOP_PACKAGES.md](reference/DESKTOP_PACKAGES.md) lists the generation's package owners and their dependency contracts.
- The stable broker owns DRM/KMS, rendering, seat/input devices, Wayland, application processes, and canonical surface handles. Keep layout, appearance, focus, movement, bars, menus, shortcuts (except permanent reload, effect-disable, and VT escapes), and input policy in the generation.
- Use its canonical state, declarative keyboard/pointer/output policies, commands, static registry/repository catalog, generic Wayland UI routing, opt-in pointer events, and validated reload migration before extending the stable boundary.
- Only restore carries the whole desktop. Ordinary events carry the event and changes; replies carry only generation changes ([`changes.rs`](../../crates/seeddesk-core/src/desktop_protocol/changes.rs)). Never restate unchanged state per event or move opaque generation state into the broker: reload exports it; generation death loses it.
- For a necessary privileged/hardware primitive, add the smallest reusable, aggressively validated broker/protocol mechanism within its ownership boundary. Prefer a registry, capability, or declarative operation that also serves foreseeable sibling features over a one-feature command, application, shortcut, or exception. Keep feature policy in the generation and resource ownership in the broker. See [HOT_RELOAD.md](reference/HOT_RELOAD.md).

## Timing and profiling wrappers

- Observers preserve arguments, test selection, concurrency, executor, exit status, cancellation, and inherited descriptors. Pass through existing descriptors (including `/proc/self/fd/N` state) without granting new ones; keep unrelated subprocesses isolated.
- Wrapper changes need a real child-process regression that reads an inherited descriptor and an affected sandbox lifecycle test through `scripts/cargo.sh` with observation enabled before the full gate.
- Attach observers to the existing Python, Rust, and VM runners; never create an observer-specific runner or change selection, fixtures, workers, or failure policy. Extend [`test_observed_gate_parity.py`](../../tests/vm/test_observed_gate_parity.py).
- `make check GATE_PROFILE=1` remains authoritative acceptance over pending jobs; `make test-all-profile` runs every job once, ignores/writes no proofs, and accepts nothing. Neither profiling nor retained timings grant acceptance themselves.
- Timing identities describe stable semantic work: parent/test/target, packages, and features. Inspect nested app commands. Normalize worktree roots and omit temporary outputs, build IDs, and receipt descriptors/paths (including `/proc/PID/fd/N`) without changing execution. Prove equal work matches across worktrees/attempts and different package/features remain distinct. Keep raw command lines out of timing records. Read [profiling the gate](reference/TESTING.md).

## Cross-process lock diagnostics

- Every cross-process acquisition has a typed purpose; long-lived, contended, or user-visible locks publish bounded acquisition context. Shared/fork-inherited locks publish provenance or holder sets, never a fictional singular owner.
- Hold locks through `HeldFlock`: normal drop explicitly unlocks the open-file description for all copies (`O_CLOEXEC` prevents unintended inheritance across `exec`, while abrupt termination such as `SIGKILL` or `abort` skips `Drop` and leaves release until every open copy closes). Only a child-owned lease ends by closing: `InheritedFlock`, or `HeldFlock` passed as `AuxiliaryDescriptors::leases` until the child is reaped; no other transfer of `HeldFlock` to a child is allowed.
- Each purpose declares its contention behaviour. Test builds inject real, short-lived holders on a seeded schedule for nonblocking acquisitions that mean to wait, printing a failing seed; such callers wait rather than count refusals, and a fixture representing another holder acquires blocking. Read “Seeded lock contention” in [TESTING.md](reference/TESTING.md).
- The kernel lock alone excludes. Diagnostic records contain purpose, mode, time, nonce, PID/TID, process start ticks, and executable device/inode identity, never content, command lines, titles, or paths. They may lag, survive unlock, or name an origin whose descendants still hold it: describe published acquisition or provenance, never proof of a current owner.
- Use separate shared-holder members and per-resource byte-range records. Preserve fork provenance until a later exclusive acquisition proves its lineage gone. A provenance record names an origin process tree, so that origin's repeated acquisitions in one mode and purpose reuse it; a long-lived holder must never grow a set with each one. Provenance is advisory: a full set is reported, never a refused acquisition. Do not overwrite semantic data or add `fsync` for these live diagnostics. User/operator contention reports name the requested purpose and available bounded context.

## Never assume a large amount of memory

- No chat's guest, build, test, or diagnostic may hold tens of gigabytes, even if the pool admitted it or underestimated its growth.
- Default cgroup v2 `memory.max` (RAM-only) ceilings are **16 GiB** per Test Job/hand command through the pool and **2 GiB** per Rust test, enforced when delegated cgroups are available (and silently omitted otherwise). Swap is uncapped for non-VM jobs and Rust tests, and direct commands an agent runs outside the pool do not receive these per-job or per-test cgroup caps. Reaching a ceiling is that job/test's failure, never a host condition; never raise it to pass.
- Guest tools declare their maximum with `scripts/sdscheduler_client.py run --memory-mib` and are admitted/held at that size; other hand commands may also declare it. Read “Ceilings” under “The background group” in [GATE_RESOURCE_SCHEDULING.md](reference/GATE_RESOURCE_SCHEDULING.md).

## The restart handoff is frozen

- Account Restart installs/verifies the account build, then asks the account session supervisor to restart its registered broker, without root or PolicyKit.
- Keep `src/restart_handoff.rs` whole, unchanged, and in the root package. Parse `--seeddesk-restart-v1` and refuse with exit 75 before stopping anything. No other package depends on root; core states shared values and its kept-build rule independently, checked by `src/restart_handoff_agreement.rs`.
- Installed old workers retain the frozen v1 contract in [`restart_handoff.rs`](../../src/restart_handoff.rs): canonical-build directory, flat regular user-owned byte-for-byte staged files and limits, canonical lock, worker-owned keep-login record, exact root invocation/environment, and exit meanings. Its literal tests are the contract, never tests to update. A v1 worker reads no receipt, catalog, bundle, or other version-specific kept-build format; the new controller stops only the broker and never writes/removes the worker's keep-login record.
- A different contract needs a new marker beside v1, with both accepted while installed workers may send v1. This historical contract is no current launch/rollback route. Read “Restarting the stable boundary from Mutator” in [HOT_RELOAD.md](reference/HOT_RELOAD.md).

## Declare the privileged install footprint

- Declare controller-installed files and privileged runtime objects outside `/var/lib/seeddesk` in [`FOOTPRINT`](../../root/controller/footprint.rs) and its [independent account-side counterpart](../../src/bin/seeddeskctl/footprint_table.rs).
- Install-provenance failures never block launch, rollback, or login; lost provenance never proves creation. Keep v1 records frozen for old strict rollback readers; new information goes in separate files.
- Apart from the approved grants in [INSTALL_FOOTPRINT.md](reference/INSTALL_FOOTPRINT.md), never modify shared host state in place: publish an owned object the system composes. Footprint tests are not a global write monitor: review and declare direct writes elsewhere. Read [INSTALL_FOOTPRINT.md](reference/INSTALL_FOOTPRINT.md) for covered operations, inventory, exceptions, and proof limits.

## Apps build on the shared crates

- Read “Build on the shared crates first” in [docs/agents/reference/APPS.md](reference/APPS.md), including its standing exceptions.
- `python3 scripts/sibling_changes.py --announce TEXT`, given with the paths or symbols, announces work before a draft exists. Read “Seeing what sibling chats are changing” in [MUTATOR_WORKSPACES.md](reference/MUTATOR_WORKSPACES.md).

## Chat and repair models live in one file

- Declare all chat/repair models, picker rows, and prices only in `src/agent_models.json`; the picker order is also the repair escalation ranking, and its top row the trusted Flagship models. No per-model match arms elsewhere. Read [AGENT_MODELS.md](reference/AGENT_MODELS.md).

## A shell script may be running while you edit it

- Replace `scripts/*.sh` by writing complete content to a sibling temporary file and atomically renaming it over the original. Shells read incrementally: truncating and refilling the opened inode breaks running gates. Avoid `open(..., "w")`, `write_text`, and `>` on that inode.

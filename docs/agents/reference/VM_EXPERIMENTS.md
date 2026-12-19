# VM interaction experiments

Experiments use a human-granted VM lab and are diagnostic only (no acceptance evidence, Try offer, or regression registration).

## Measure an interaction

Call `vm_status` first. Under the lab grant:

1. Arm `start_interaction_capture` (`duration_ms` 2,000–30,000, `sample_ms` 500–2,000, optional `frames: true`, `output`).
2. Perform the interaction through ordinary guest tools on the serial guest queue (the background worker only observes). The first action collects the baseline (negative offsets) and starts the monotonic timeline; observation-only calls and viewer snapshots do not consume an armed capture.
3. Join/consume with `finish_interaction_capture` (refuses before an action); `cancel_interaction_capture` discards it and joins its worker.

- Pausing, reprovisioning, grant revocation, active-call cancellation, and guest or SeedDesk restart cancel collection. Shutdown joins workers before guest release. Bounded in-flight QMP cannot retract already delivered input.
- Action receipts and QMP send acknowledgements share a host-monotonic timeline, with separate guest-delivery receipts, canonical samples, and semantic replies; oversized replies declare omissions. Optional images reuse screen-recording capture/resizing and are screen observations, not presented-frame counts.
- Requested interval begins after baseline collection; later observations retain retrieval brackets, guest clock anchors, and record identity. Performance timestamps have 1 s resolution + SSH uncertainty; missing/unsupported records, clock jumps, session resets, and boundary intervals never become zero activity.
- Aggregates use only whole consecutive clock-bounded intervals inside the request: sum counters/totals and weight means by counts; per-record quantiles cannot be merged without histogram buckets. CPU/process/system records retain their own scope; frame counters cover all guest clients/outputs, not the selected app. The report distinguishes request, observer end, included seconds, dropped slots, omissions, and truncation. Collection time includes baseline/overlapping actions; it neither isolates overhead nor corrects scheduling effects. Limits: 96 receipts, 16 images, 2 MiB sampled observations; receipt omission (including from long text input) makes automatic comparison unsuitable.

## Save and replay

- `export_experiment` returns validated JSON and SHA-256 identity; save `document` as a regular JSON file in this worktree.
- `run_experiment` takes `experiment` with an explicit 40-character `revision_oid`, a freshly booted guest with no prior action calls, and the declared profile. Failed setup consumes freshness too; observe freely, then pause/boot again before replay.
- Schema 1 (`<=64 KiB`, `<=32` total steps; complete example: [notepad-close-experiment.json](../../../crates/seeddesk-mutator-backend/src/fixtures/notepad-close-experiment.json)): `schema: 1`, `name` (lowercase scenario identity), `profile`, `capture`, `setup`, non-empty `actions` (including an interaction), and non-empty `outcomes` (explicit checks and state observation). A step names an existing `tool`, `arguments`, and optional `checks` (e.g., `{ "pointer": "/matched", "equals": true }`); missing data fails even if `null` was expected. Any tool/check failure stops replay; cleanup attempts to release held input on success and failure.
- Setup can use bounded fixture uploads, launches, focus, and state waits before capture; actions follow, held input releases, then outcomes observe completion. Saved waits allow 10 s each. Replay stops admitting steps after 2 min and propagates that deadline; in-flight operations stop at their next safe boundary. Capture's 30 s ceiling can overrun under transport bounds (4 s sampler, 20 s QMP); report the actual end. Saved shell/lifecycle calls, nested experiments, and opaque handles refuse. For interactive diagnostics needing a retained Mutator chat with chosen messages in the guest, seed via `guest_exec` with `/opt/seeddesk/seeddesk-mutator-seed` (see [VM labs](../mutator.md#vm-labs)).
- `click_selector` uses inventory-mode `wait_for_ui` arguments, requires one current match, and rechecks through ordinary `click_ui` before real input. Ambiguity, staleness, unsupported providers, and incomplete absence evidence fail. Selectors/checks must name the intended result; stability alone proves neither saved text nor a changed control.

## Compare revisions

- Read `baseline_runtime_revision` and `current_runtime_revision` from `vm_status`. Pause before `vm_boot_revision`, which selects an available exact runtime and never changes worktrees, resolves branches, or builds implicitly; use `make vm-build` for missing current diagnostic artifacts. Bundles name the selected runtime commit; a documentation revision can differ from its unchanged runtime identity.
- Replay the identical document on each selected revision in a fresh guest. Pass the compact `comparison` results as `base`/`candidate` to `compare_experiments`, with `base_revision`/`candidate_revision` equal to each run's `revision_oid`. It checks document, profile/machine/image, CPU/kernel, freshness, successful outcomes, compatible coverage, and measured input. Rates use each run's included seconds. One pair establishes no statistical significance; host/observer effects remain.

## Export a regression case

- `vm_acceptance.experiments.experiment_case(document, driver)` freezes the document, validates completed replay, and enters the causal ledger as a `VmCase`. The driver uses the existing granted portal with an explicit revision; the adapter owns no VM, grant, input executor, or acceptance decision.
- Register reviewed coverage in `VmScenarioGraph` with `depends_on` (its driver must arrange a fresh guest via existing lifecycle tools; an automated job cannot manufacture a lab grant), or translate reviewed actions/oracles into the mode's existing fixture functions (like `mutator`'s `interactive-exchange` case). Adding VM coverage still requires the person's explicit approval under [validation](../validation.md#tests-are-deterministic-rust-tests-vm-coverage-needs-a-persons-approval).

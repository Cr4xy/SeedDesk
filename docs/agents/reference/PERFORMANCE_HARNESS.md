# Performance workloads

Start with `make perf-observe` to read existing broker/component records without creating load, search the catalog, then run the affected workload at multiple sizes. Stress is opt-in: acceptance compiles ignored workloads and tests the runner without running workloads or enforcing timing thresholds.

```sh
make perf-list
python3 scripts/performance.py list scroll
make perf                              # registered local workloads, scales 1, 4, 16
make perf PERF_SELECT=mutator
python3 scripts/performance.py run --select text --scales 1 4 16 64
python3 scripts/performance.py run --select recorder --scales 16 --seconds 30 --timeout 90
make focused CMD='python3 scripts/performance.py run --select text --scales 1 4 --exploratory'
python3 scripts/performance.py run --select text --require-quiet-host   # quiet host outside a pool sandbox
python3 scripts/performance.py observe --seconds 65
python3 scripts/performance.py resources
python3 scripts/performance.py compare .artifacts/performance/before/report.json .artifacts/performance/after/report.json
```

`make perf` runs registered SeedDesk/app workloads with a broker snapshot; shared-algorithm runs cannot measure unlaunched apps, GPU execution, physical input-to-photon delay, or service round trips. Observation reports missing/stale records, snapshot gaps, sessions, and native interval boundaries; no new snapshot makes a timed observation incomplete. VM fixtures cannot replace actual hardware when drivers/devices are implicated.

## Start menu composition at high display scales

`python3 scripts/performance.py run --select desktop.menu- --scales 1 4` runs hover/scroll cases on long-name menus (preloaded icons, 3 displays, 1920×1080 logical primary viewport at 100–200% scale), excluding cold icon lookup, broker rendering, and GPU work. Aggregate raster/message limits live in `crates/seeddesk-core/src/desktop_protocol/{scene/raster.rs,wire.rs}`; regression `long_menu_names_keep_cached_images_while_scrolling_at_high_display_scales` covers exchanges at scale. Monitor cadence still requires live records.

## Sustained title-bar drags across mixed-scale displays

```sh
SEEDDESK_MOTION_THEME=original python3 scripts/performance.py run --select desktop.window-drag --scales 1 4 --output .artifacts/performance/drag-original.json
SEEDDESK_MOTION_THEME=kintsugi python3 scripts/performance.py run --select desktop.window-drag --scales 1 4 --output .artifacts/performance/drag-kintsugi.json
SEEDDESK_MOTION_THEME=sailcloth python3 scripts/performance.py run --select desktop.window-drag --scales 1 4 --output .artifacts/performance/drag-sailcloth.json
```

`desktop.window-drag` replays one deterministic title-bar drag through the real
generation input path across three mixed-scale, mixed-refresh displays
(175% 165 Hz, 200% 144 Hz, 100% 60 Hz): pull on one display, cross a
mixed-scale seam, reverse, pause while held, release and settle to idle. It
defaults to `kintsugi`, accepts any shipped theme via `SEEDDESK_MOTION_THEME`
(so `performance.py compare` compares single-theme reports cleanly), grants
explicit fixture permissions for themes needing `DeformWindows`, `ReadPointer`
and `ReactToWindows`, asserts grip continuity, eventual idle and unchanged
input targets, and prints separate generation CPU, serialized deformation JSON
bytes and settle wake counts. It excludes GPU execution, IPC transport and
display scanout time.

## What a measurement means

- **Build & isolation:** Local algorithm workloads build once via repository wrappers with production release codegen (no debug assertions/overflow checks; production LTO/codegen-unit settings); apps use their own Makefiles. Preparation has a separate timeout and live-flushed `build-PACKAGE.log`. Each exact ignored test runs in a fresh process with synthetic state and temporary XDG directories, contacting no provider. Default parallelism: 1 for workloads (except explicitly contended cases), 4 jobs for compilation.
- **Sampling:** The Rust helper calibrates ≤4096 operations against a 2 ms warmup target, then records 31 consecutive **batch averages** by default (`--samples` overrides; `--seconds` divides a minimum sustained duration among samples excluding setup/calibration; `--timeout` covers the full process including setup). Fixture construction is untimed except in named rebuild/migration/process/lock-publication cases. Assertions establish useful work, never timing pass/fail thresholds.
- **Reports & caveats:** Retain wall/process-CPU arrays, units/dimensions/batch counts, median/nearest-rank p95/p99/spread, revision/dirty state, catalog digest, profile, affinity, CPU/governors/kernel/load, and process resources. At 31 samples p99 is the largest **batch average**, not a per-frame tail (use live all-frame histograms for frame tails). RSS includes setup/warmup. Nested spans and resource totals/role partitions are non-additive; wall-minus-CPU suggests waiting without identifying its resource.
- **Comparisons:** Compare clean revisions on the same host, affinity, sizes, and power settings; alternate baseline/candidate, inspect spread, and keep raw reports. Comparison preserves failed/missing rows and flags dirty/environment/catalog changes without claiming statistical significance. Dirty reports are exploratory and not reproducible from commit ID alone; timestamps/revisions grant no proof.
- **Supervision & limits:** The supervisor uses pidfd exit readiness, bounded output/time, process-group cleanup on failure/interruption, direct-child reaping, and lingering-child detection. Workloads must wait for children and never daemonize, change groups, or start external services. Linux `wait4` CPU includes reaped descendants; RSS is the largest individual process (not peak tree RSS); block I/O is kernel operations (not logical bytes). Timeout/output-limit samples never enter success distributions; their evidence retains ≤32 processes (including root), ≤16 threads each, CPU/waits/I/O/limits, and explicit missing data, reading no command lines, environments, or global process inventory. Killed-parent `wait4` may omit unreaped descendants—retain both evidence sources.
- **Privacy:** Python reports are mode `0600`. Live observation reads only documented content-free records; arbitrary-command reports also retain supplied arguments and bounded output—use synthetic inputs and keep them private.
- **`resources`:** Distinguishes per-process descriptor limits from shared inotify quotas: reads own descriptors/limits and kernel inotify limits, probes ≤8 empty instances, and closes them even on interruption. Enumerates no other processes, installs no watches, and changes no limits; success shows momentary availability, not reserved capacity or available watch count.
- **Gate stalls & startup:** Use the [investigation procedure](../mutator.md#investigating-a-gate) and retained `.artifacts/test-jobs/runs/<job>/<run>/output.log`, repeating process evidence before attribution. Sandbox setup delays are not rendering regressions; `session.sandbox-start` isolates startup and focused `--nocapture` retains panics.
- **Output growth:** Add repeatable `--output-tree PATH` to `performance.py command` (relative paths resolve under `--cwd`). Each sample records allocated bytes per backing filesystem before/after the ordinary command, counting hard links once and sparse allocation accurately (bounded/failed scans record unknown). Boundary observations only—not cumulative write I/O or transient peak space. Use a fresh dedicated target for cold samples and the same target for warm samples; preserve existing caches. Derive safety requirements only with representative recipes, transient headroom, and concurrent live growth accounted for.

## A busy machine produces a number, not a measurement

`run` and `command` inspect broker contention before compiling/measuring, print a one-line preflight summary before any build starts, and retain before/after broker evidence (busy CPU vs core count, load per logical CPU, iowait in whole cores, trusted authoritative/diagnostic gate role subtotals). `quiet` requires both ends below every limit: 0.5 core gate CPU, 1/4 host CPU, 0.5 one-minute load average per logical CPU, and 1 core iowait. Contention marks `comparable: false`, names the evidence, retains the exploratory measurement, and exits 2 by default. Missing/stale records are `unknown`, never quiet. `--require-quiet-host` refuses before building/measuring; `compare` refuses reports without quiet evidence.

Test Worker Pool job sandboxes (`make focused`) do not mount the broker's host performance record (`SEEDDESK_PERFORMANCE` unset, `/var/lib/seeddesk/performance/current.json` absent) and share runners with other jobs, so pool timings are always exploratory. Pass `--exploratory` (mutually exclusive with `--require-quiet-host`) for intentional pool runs (detail, raster-budget, non-comparable checks, chained `&&` commands) so a complete run exits 0 while still recording real contention evidence and `comparable: false` (ineligible for `compare`). `make focused` refuses `--require-quiet-host` before queueing unless `--performance-directory` or `SEEDDESK_PERFORMANCE` is explicitly overridden. Comparable quiet-host reports can only be collected outside a pool sandbox on a quiet host where live `$SEEDDESK_PERFORMANCE/current.json` is readable (e.g., by the person in a host terminal while the pool is idle).

Minute snapshots can be identical at both ends and miss intervening contention, and the closing snapshot includes this run's CPU; reports state that limitation and retain evidence plus limits for reinterpretation.

## Retaining a new workload

- **Core/crate workloads:** Place ignored tests beside production private types using dev-dependency `seeddesk-performance-support` (`crates/seeddesk-performance-support/`). Register exact test, scale dimension, production sources, component, and search tags in `performance/catalog.json` (`test_source` for another module). `run --select NAME` builds the production package. Keep fixtures deterministic, scale the suspected cost, assert observable work, and separate cold construction, steady reuse, and growth.
- **App workloads:** Put `#[cfg(test)]` tests in the app's `src/performance.rs` using `seeddesk_app_ui::performance::measure`, registered in the app's `performance.json` (`{"cases": [...]}`) with `"package": "app:<id>"` and exact ignored-test path; root catalog entries name no apps. App `sources`/`test_source` are app-relative; `shared_sources` uses app-interface crate names and crate-relative paths (e.g., `"sources": ["src/paint.rs"]`, `"shared_sources": {"seeddesk-app-drawing": ["src/canvas.rs"]}`) so moving into an [asset repository](ASSET_REPOSITORIES.md) needs no path rewrite. `list` resolves repository paths; `check-app-<id>` validates shape/sources, `build-rust-app-<id>` verifies ignored-test registration, and `app-catalog` rejects duplicate IDs. Preparation must use `make -C <app directory> perf-build SEEDDESK_ROOT=<checkout>` (for lockfile/target layout), never bare root Cargo. Gate jobs compile these tests without adding them to acceptance execution. Example (`apps/seedterm/src/performance.rs`, production ingest/rewrap/scrollback): `python3 scripts/performance.py list terminal` and `python3 scripts/performance.py run --select terminal --scales 1 4 16`.
- **Output contract:** Executables emit exactly one `SEEDDESK_PERF ` line containing `schema`, positive `units_per_operation`, and nonempty numeric `wall_ns_per_operation`/`cpu_ns_per_operation` arrays. Missing output (including zero selected tests) fails visibly.
- **Prepared commands & scenarios:**
  ```sh
  python3 scripts/performance.py command --name directory.scan --component app:file-explorer --warmup 1 --repeats 15 --timeout 60 -- ./target/my-directory-probe
  python3 scripts/performance.py register --name directory.scan --component app:file-explorer --description 'Scan the synthetic directory fixture' -- ./target/my-directory-probe '{scale}'
  python3 scripts/performance.py run --select directory.scan --scales 1 4 16
  ```
  Commands measure whole-process startup/work with literal argv after `--` (never shell expressions). Registration writes only reviewable `performance/scenarios/NAME.json`; populate sources/tags and optional once-run untimed `prepare` argv. `{root}`/`{scale}` are string substitutions, not shell expansion. Scenarios run 1 warmup then `--samples` fresh processes per scale; internal metrics do not change whole-command distribution scope. `--seconds` becomes `SEEDDESK_PERF_SECONDS` (arbitrary commands implement sustained work themselves). Retain fixture/program source in the repository.
- **`session.sandbox-start`:** Runs only `true` through production-style auxiliary containment (the user-namespace entry where usable, `setpriv`, user/PID namespaces, namespace init, `setsid`), including wrapper startup/descendant teardown. Uses no mount namespace, inherited lease fds, or Git work; measures neither preview publication's separate containment nor a whole production command; creates no VM, changes no host mount, expands no access. Scale has no effect; start with `--scales 1 --samples 3`.

## Synthetic fixtures

```sh
python3 scripts/performance.py fixtures .artifacts/performance/fixture-small --scale 1
python3 scripts/performance.py fixtures .artifacts/performance/fixture-large --scale 16
```

Requires a new directory (never overwrites). Each scale adds 1024 text/ANSI lines, CSV data rows, Markdown blocks, and directory entries; images grow 128–2048 px/side, mono 440 Hz PCM 1–64 s. `manifest.json` records exact sizes and SHA-256 identities. Use separate writable copies for destructive workloads. Convert PPM/WAV with supported importers (retaining conversion/identity); app-specific serialized formats need the app's fixture builder.

## Bounded transcript stress in a disposable VM

`make test-vm VM_MODE=mutator VM_CASE=transcript-stress` uses the focused-VM broker (no interactive grant). An isolated synthetic provider expands 256 retained calls; the performance suite enables guest CPU saturation and interaction-budget diagnostics, whereas this focused command checks functional structure and records inconclusive timings. Covers hover, layout reuse, paint, presentation, and flips; cleanup always stops contention. Fixed scenario, not scaled throughput—compare CPU and wall phases before attributing descheduling to rendering.

Success/failure/cancellation reports survive teardown under `.artifacts/performance/vm/`; failures also retain snapshots/numeric measurements in the printed VM failure directory (latest 8 failures per mode kept; successes never erase them). Normal conversation coverage stays separate. New stress cases declare `VmCaseKind.STRESS`, dependencies, and numeric `*-performance-*.json` in `guest.work`; normal cases cannot depend on them and no Test Job may run one. New VM checks still require the person's approval. Idle-lock/inhibitor coverage is headless (`src/compositor/headless/idle_lock.rs`); the full layer has no idle-lock case, so a session-service workload needing a guest supplies its own fixture.

## Take Over interactions

Opt-in `make test-vm VM_MODE=mutator VM_CASE=takeover-latency` compares orchestration over the pinned offline Chromium form on Wayland/X11, requiring both callback and changed captured marker; [TAKEOVER_LATENCY.md](TAKEOVER_LATENCY.md) defines live trace/provider boundaries and retained evidence.

## Live VM driver

`performance/vm_workload.js` drives existing typed VM tools; supply `call(tool_name, arguments)`, durable `save(report)`, and optional `progress`:

```js
const report = await runSeedDeskPerformance(
  (name, args) => tools[`mcp__seeddesk_vm__${name}`](args),
  saveReport, {applications: ["notepad"], cycles: 5, duration_ms: 10000}, progress
);
```

- **Lifecycle & defaults:** Starts with `vm_status` (requires granted/ready/healthy VM; requests no grant, boots nothing, creates no acceptance). Defaults: all VM app IDs, 2 fresh launch cycles each, confirmed closure, 5 s FPS. Frame counters cover the whole guest (process attribution selects the app); tool launch time includes injection/transport/mapping, while broker launch `.process`/`.window` supplies startup boundaries.
- **Safety & control:** `saveReport` must write complete private JSON after each call via structured file tools, never shell-interpolated JSON. The driver closes selected apps: use a disposable synthetic lab and start no agent in a launched Mutator. Queued/running calls stop the driver—coordinate their exact receipt with `vm_wait_for_call` or `vm_cancel_call`, never resubmit. Revocation, replacement, failures, and unproven closure stop it with evidence. Calls run serially without a background poller.
- **Gestures & state:** Optional bounded `gestures: [{tool, arguments}]` prepares one app; gesture time includes tool overhead and subsequent FPS measures after (not during) it. Arm recording first and retain interval snapshots/stalls for transient work; sustain continuous work through FPS. Upload synthetic fixtures and verify semantic UI state before relying on coordinates.

## Component review and coverage map

Use `list --json` for current apps, workloads, and extension recipes rather than treating shared-code measurements as proof of every app's performance.

| Boundary | Existing evidence and extension point |
| --- | --- |
| Broker/render/input/GPU | Live phases/damage/callbacks/cadence, synthetic scene/socket/routing workloads; guest clients for surface churn, hardware for fences/scanout |
| Desktop menus/policy | Warm composition/migration/generation samples; retain exact state/gesture fixtures, measure presentation separately |
| Mutator UI/host/store | Live operations/frame stages/roles, synthetic raster/Markdown/viewport/selection workloads; scale synthetic transcripts/chunks/temp stores, never paid providers |
| Services/portals/controller | Process/launch records, command runner; private-bus/mock services and guest-only fixtures, never host power/session actions |
| Shared UI/apps | Viewport/editor/recorder workloads, app-owned ignored tests; distinguish visible retained work from full-document reconstruction |
| Capture/diagnostics/locks/storage | Encode, synthetic process inventories, temp Git/lock fixtures; isolate exact ops, never real landing/publication |
| Build/pool/VM provisioning | Retained job logs/results, pool measurements, `make gate-info`, check history, `make test-all-profile`, `scripts/benchmark-release-builds.py`; retain revision/CPU target, use trusted broker |

App probes should scale affected internal data (documents/search, directory/watch/thumbnail inventories, terminal output/scrollback, process/device reports, network/Bluetooth/audio/keyring event inventories, expressions/plots, laps, image/brush area) using synthetic inputs and disposable services with no real connection/pairing changes. See [Hardware Inspector measurements](APP_HARDWARE_INSPECTOR_PERFORMANCE.md) for its drawing fixture and [VM_VISUAL_ANALYSIS.md](VM_VISUAL_ANALYSIS.md) for the VM harness screendump-scanning helpers' paired CPU benchmark against independent reference scanners.

For large-chat scrolling, inspect live stages/roles, try `viewport.seek` and `mutator.markdown`, then retain a transcript-specific workload if needed. `mutator.selection-hit` isolates retained viewport lookup, visible-line placement, and endpoint calculation with layout-reuse assertions, excluding hover, dispatch, drawing, and presentation.

`make test-vm VM_MODE=mutator VM_CASE=selection-drag` runs an isolated-provider case verifying real sweeps/highlights/copying over 8/512 32-line messages and one 20,000-line message. Retained `mutator-selection-performance-*.json` records requested cadence, injection duration, geometry/scale, app-work deltas, and boundary snapshots; its standard guest does not reproduce a high-refresh HiDPI host, and publication/final drain make counter-window FPS differ from exact drag FPS or input-to-photon latency.

Report coverage limits explicitly.

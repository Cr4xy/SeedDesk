# Agent requirements: Performance

Active requirements; root [AGENTS.md](../../AGENTS.md) defines scope—read the section it routes here before that operation. Paths are repository-relative; linked manuals remain authoritative.

## Diagnosing a slow desktop

Start with SeedDesk's continuous measurements, not guesses or reproduction requests. The trusted launcher resolves `SEEDDESK_PERFORMANCE`; read its `current.json` (read `interval_seconds`) and `history.jsonl` (including ended sessions) without privileges. Read [PERFORMANCE.md](reference/PERFORMANCE.md) for fields, nested phases (never sum), clock boundaries, and histogram units.

- Monitor pacing: read `flip_cadence`, `presentation_intervals`, `vblanks_missed`, and `frames_over_budget`. Missing cadence means an unavailable raw counter, never perfect pacing; intervals still report in ms.
- Freezes: read `interval.stalls.loop_turn.max_ms` and other stall groups. Phase timings miss inter-phase gaps; `loop_turn` measures turn-to-turn intervals including idle `event_loop.dispatch()` waits (large quiet-period intervals can reflect idle sleep unless correlated with `loop_dispatch` wait or pending work); `cursor_plane`/`frame_wait` locate gaps toward display. Stalls >= 1s emit journal `desktop_stalled` when they end. Phase wall time far exceeding CPU time (`phase_stalled … cpu_millis`) indicates waiting: distinguish kernel blocking (`wchan`/`stat` `D`/`S`) from CPU run-queue starvation (`schedstat`) by sampling and comparing the broker main thread's `/proc/<pid>/task/<pid>/wchan`, `stat` state, and `schedstat` run-queue wait from a host terminal (broker runs as the person). `kernfs_dop_revalidate` means a sysfs/cgroupfs path lookup on the loop and must move off it ([ROOTLESS_NETWORK.md](reference/ROOTLESS_NETWORK.md#groups-and-the-delegation-comparison)).
- One app: `application_frames` measures client work, pacing, and input response without app cooperation; unknown apps share `unregistered`.
- Interactions: read `interval.application_interactions` and `session`. `mutator.text_selection` separates processing, background work, submission, presentation, feedback, and pending age with bounded worst-sample context. Missing groups mean absent coverage, never fast results. Slow Mutator window: check its renderer lines and fallback in [MUTATOR_RENDERING.md](reference/MUTATOR_RENDERING.md).

For finer recording (bounded live window), use `seeddeskctl capture-performance`. `python3 scripts/frame_stalls.py` joins broker measurements with Task Manager's frame-stall record (normally `~/.local/state/seeddesk-task-manager/frame-stalls-v3.json`) for the current session (`--since boot` includes earlier sessions from this boot).

Keep all measurements content-free: no user content, titles, client identities, command lines, or paths.

## Performance workloads

Read live records first, then search `python3 scripts/performance.py list <operation>`. `make perf` runs registered local workloads (`run --select <operation> --scales 1 4 16` narrows; `--seconds` sustains Rust workloads). In `make focused`, Test Worker Pool job sandboxes do not mount the broker's performance record and share runners, so timings are exploratory: pass `--exploratory` to keep exit 0 while retaining `comparable: false` for detail/budget checks; comparable measurements (`--require-quiet-host`) require a quiet host outside a pool job sandbox. Read [PERFORMANCE_HARNESS.md](reference/PERFORMANCE_HARNESS.md) for scopes, VM driver, synthetic fixtures, command scenarios, and retained ignored workloads. State missing coverage. Stress stays opt-in, outside normal acceptance; repository changes still require final clean-commit `make check`.

Gate cost sources: retained job logs/verdicts/timings in `.artifacts/test-jobs/runs/<job>/`, `make gate-info` estimates, per-job CSV history in `<common Git directory>/seeddesk/sdscheduler/history/`, and existing joins:

- `python3 scripts/check_history.py --estimates`: compares estimates with endings.
- `python3 scripts/check_history.py --job-cost <job> --since 2d` (`--with`, `--reasons`, `--paths`): reports frequency, restoration, duration, and estimated CPU cost from scheduler measurements by gate/reason; history includes bytes written and VM drive/flush data.
- `sdscheduler --repo <root> status` and `sdscheduler_client.read_measurements()`: expose live runner utilization and per-job duration, CPU, peak memory, and disk write measurements. Read [GATE_RESOURCE_SCHEDULING.md](reference/GATE_RESOURCE_SCHEDULING.md) for units and limits; `background_io` in performance snapshots shows background-job disk writes over time.

Read [timing and profiling wrappers](development.md#timing-and-profiling-wrappers) for `make test-all-profile` vs. authoritative gate profiling.

For Take Over latency, read [TAKEOVER_LATENCY.md](reference/TAKEOVER_LATENCY.md) (opt-in offline comparison, bounded content-free live traces, coverage limits); keep synthetic replay separate from live models.

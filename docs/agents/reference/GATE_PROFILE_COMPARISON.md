# Comparing gate timings

Read per-job evidence for a slow gate.

## Where a gate's time is recorded

- `.artifacts/test-jobs/runs/<job>/<run>/`: `output.log` and `result.json` (verdict, exit/check counts, wall/CPU seconds; newest 5 runs per job retained).
- Test Worker Pool: last passing duration/CPU, recorded peak memory, and disk writes (`make gate-info` estimates pending time and writes).
- `.artifacts/gate-progress/<attempt>/`: job/check nodes with monotonic timings.
- Check history: gate/job identities, reasons, outcomes, start/end, and duration; complete, passing `make test-all-profile` runs have scope `full`, with check durations in `costs.json`.

See [TESTING.md](TESTING.md#the-check-history) for history queries and running estimates. `make check GATE_PROFILE=1` adds no records beyond those already kept.

Gate wall time follows the critical path. Never sum concurrent job durations; worker-pool waiting is elapsed gate time, not job execution cost. Compare job seconds with host contention in mind.

## Comparing the same job across revisions

`make job ID=<job>` retains a diagnostic run without proof; focused VM cases use `make test-vm`, not `make job`. Compare identical jobs, declared warm/cold build state, and host load. `make test-all-profile` runs every job once, ignoring proofs, for a whole-repository comparison, retaining the same per-job evidence.

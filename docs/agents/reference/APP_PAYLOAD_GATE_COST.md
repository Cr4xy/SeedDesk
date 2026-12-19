# App payload gate cost

SeedDesk's maintainer chose production checks with payload builds where executables are needed. **Build previews on demand** defaults on, including registry previews. Changed apps receive production checks; tests that need app payloads, VM composition, Build preview, and landing still require payload builds/probes. The root composer stages built-in apps; configured repository apps form a separate user layer built for actual preview/installation.

- **Deferred previews**: missing registry payloads offer Build preview before Try, using existing jobs and reuse/probes to atomically replace the deferred receipt with staged catalogs without a protected app copy or complete-generation handover. Payloads already built locally by the gate and removal-only previews need no deferred build. Turning the setting off makes handovers eager. Failed preview builds preserve acceptance; source changes require another gate.

## Re-measurement

```sh
python3 scripts/check_history.py --job-cost 'build-app-*' \
  'check-production-app-*' 'build-rust-app-*' 'build-rust-shared-*' \
  --source chat --since AFTER_LANDING --reasons
```

Replace `AFTER_LANDING` with the comparison window's timestamp. Compare equal windows (including later preview presses/installation to measure the whole workflow), recording gate count, source mix, cache conditions, and pool measurement coverage. Pool-priced historical CPU estimates use job averages, not original per-run CPU counters. `--with build-runtime tests-root-actual-clients` reports consumer co-occurrences; overlapping reasons cannot be added and co-occurrence is no proof of use. Time local checks with `make focused CMD='make -C apps/calculator production-check'`; read CPU from pool measurements, excluding queue waits.

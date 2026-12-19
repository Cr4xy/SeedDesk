# Repository application dependency compilation cache

Normal app/chat/Merge Manager builds use [the shared compiler cache](COMPILER_CACHE.md). This per-checkout copying cache is disabled whenever that cache is in use; it runs for explicit isolated diagnostics, and at its default store (`target/seeddesk-app-dependency-cache`) whenever the shared compiler cache falls back to ordinary compilation (e.g., an unavailable or unowned store). `scripts/cargo.sh` puts `scripts/app_dependency_cache.py` in front of every repository-app Cargo command: it can seed app targets from `target/seeddesk-app-dependency-cache`, then always runs the original Cargo command, holding the app's target lease even when copying is disabled. Cargo owns freshness; copies carry no security receipt, executable, test result, or acceptance proof and change no gate/job selection.

## Deliberately bounded eligibility

- Offline metadata uses the requested command's private Cargo home after dependency-security checks. Missing archives/graphs, unsupported commands, or corrupt/incompatible snapshots fall back to ordinary compilation; publication failure cannot fail otherwise successful Cargo work.
- Only registry libraries whose **entire resolved closure** has no local package, build script, procedural macro, or native `links` qualify. Conservative token checks also reject native attributes, assembler/generated includes, and ambiguous comments. Examples/tests never copy. Supporting excluded generated/native/macro inputs requires separate design, not inference from repeated timing names.
- Keys cover resolved graph/features/locks, full app profile table, archive-verified source bytes, Cargo/rustc/compiler distribution, wrapper/cache-view sources, and sanitized environment. Cargo retains its unit fingerprints and decides freshness; new command-line feature/profile/target/config overrides compile ordinarily.
- Dep-info must contain only verified closure sources/package-metadata environment; incremental, executable/test/native outputs, and target-path diagnostics refuse.

## Isolation and interruption

- Each invocation has a unique physical Cargo home without inherited host configuration, exposed as `/proc/self/fd/9`; there is no shared mutable home. A typed target lease outside the target encloses seeding/Cargo/publication and is inherited with process-tree provenance; apps have independent leases, and outer Make holds no nested lease.
- Only units compiled in that invocation acquire its graph/toolchain provenance. Producers checksum unique temporary copies and publish atomically without waiting for or altering peers. Consumers verify snapshots, copy independent files (no hardlinks), and install fingerprints last. Interrupted population is invisible; interrupted installation rebuilds. Existing fingerprints remain Cargo's decision; seed counts prove copies, not subsequent freshness.

## The focused diagnostic

- `SEEDDESK_APP_DEPENDENCY_CACHE=disabled` disables this optional cache. An absolute directory below this checkout's `.artifacts` selects an isolated experiment; neither skips checks nor the target lease. Normal builds use the shared implementation above.

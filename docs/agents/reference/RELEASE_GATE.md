# Release Gate

The Release Gate page (Maintainer Mode, sidebar) shows one card per check in canonical's newest commit's `config/release_checks.json`. The person starts a check with one press, or switches its **Loop** on to run it over and over; it runs on canonical's newest commit at `SDScheduler` tier `TIER_RELEASE_GATE` (`-150`): behind every chat and app rebuild, ahead of Flake Hunt. Runs never accept, prove, preview, or merge anything; `make check` stays the only acceptance.

## The checks file

`config/release_checks.json` (schema 1):

```json
{"schema": 1, "checks": [
  {"id": "all-tests", "name": {"en": "All tests", "de": "Alle Tests"},
   "description": {"en": "…", "de": "…"}, "repeatable": true,
   "steps": [["make", "test-all-profile", "KEEP_GOING=1", "VM_KEEP_GOING=1"]]}
]}
```

- `id`: lowercase letters, digits, dashes; names the check's worktree and runs.
- `name`, `description`: per interface language tag (`Language::tag`); `en` is required and falls back for missing languages.
- `repeatable`: whether the card offers a count `N`; runs the check `N` times sequentially regardless of prior outcomes, failing the press if any run failed. Every check loops, repeatable or not.
- `steps`: commands (each a word list) run in order from the check's worktree root; first non-zero exit fails that run and skips later steps.

Adding a check needs only a JSON entry (no Mutator change). Steps run like a host terminal in a linked worktree outside any chat: gate scripts act as that worktree's private gate, building into its own `target/` without canonical's operation lock. Steps submitting to `SDScheduler` (gate scripts, `fresh-install-test`, `sdscheduler_client.py run`) inherit the Release Gate queue, tier, and request kind `release_gate` via `SEEDDESK_SDSCHEDULER_*`; `fresh-install-test` keeps a caller-named priority instead of asking for Priority. Every configured asset repository's clone (at its checked-out commit) composes as in Flake Hunt: before supervisor start, the Mutator writes `cache/app-repositories-<check>.json` (named by `SEEDDESK_APP_REPOSITORIES`), and once the supervisor answers, holds each clone for its host PID (`asset_repositories::gates::write_held_host_input`). Every window that knows of a running or looping check rewrites that list and renews the holds once a minute, with the page open or closed (`release_checks::refresh_live_asset_repositories`); a window opening where a check ever ran looks once for one still running.

## Colour

Colour comes from the passes and failures recorded on canonical's newest commit, counting each run of a press that asked for several and the runs already deleted (`stats/<check>.json`):

| Colour | Meaning |
| --- | --- |
| Green | Only passes on the newest commit |
| Orange | Both passes and failures on the newest commit: a flake, or a check that depends on something outside it |
| Red | Only failures on the newest commit; or nothing finished there and the last older run failed |
| Yellow | Nothing finished on the newest commit, and the last older run passed |
| Grey | No run ever finished |

Presses stopped or interrupted after a run failed record as `failed`; otherwise `cancelled` and `interrupted` runs never change colour. The theme roles are `mutator.status.landed`, `mixed`, `failed` and `attention`, and `mutator.flake_hunt.subdued`; readability tests hold them apart and against the card, and no state is told by colour alone.

## The card

A card keeps one height in every state, so a loop's changes never move a control under the pointer; a card too narrow for its controls beside the name gives them a row of their own.

- **Disc:** filled in the running colour during a run, hollow in it while a loop waits after failures, hollow in the quiet colour before any run finished, otherwise the card's colour.
- **Status:** the counts behind the colour and when the last run ended.
- **Strip:** the last 15 passed, failed or running runs, oldest first. Up passed, down failed, both ways for a press whose runs did both, a disc for the one under way. Dividers stand between commits and a line runs under the newest commit's runs. Pointing at a mark names its run.
- **Now:** since when it runs, whether the loop goes on or ends after this run, or when the next run starts after failures, with **Run now** to skip that wait.
- **Failure:** the newest failure on canonical's newest commit, whatever passed since; without one, what the check does. **Ask a chat** there covers every failed run on that commit.

## Hardware evidence

Below the check cards the page shows what this computer itself recorded while SeedDesk was in use. No check uses a real graphics card, so none proves that the render daemon's pictures reach a display or that Xwayland synchronizes with a real driver. The section is passive: it offers no control, starts nothing, writes nothing, and never changes a check's colour, a run or `scripts/release_checks.py`'s answer. `crates/seeddesk-mutator-backend/src/hardware_evidence.rs` reads and judges; `ui/view/release_gate/hardware.rs` words it. It is read again with every page read (3 s) while the page is open; unchanged files are not parsed again. Missing or unreadable records are said to be missing.

**Sources:** `history.previous.jsonl`, `history.jsonl` and `current.json` of the [performance record](PERFORMANCE.md#outputs-and-graphics), and the `summary.json` of the account's broker crash reports (`REPORT_DIRECTORY`). Records from a machine without a graphics card (virtual display drivers) are no evidence.

**Attribution:** it judges the newest build (broker and desktop generation, with its renderer) recorded on a real graphics card, over every retained run of it. Only `interval` is read, never `session`: that sums every build since the broker started and would credit an older build's work to a newer one. An interval counts only if it is not `private`, the same run's preceding snapshot names the same builds, and no `generation_reload` ran in it; a run's first snapshot counts by itself. Intervals of a renderer still running from the build before are left out. The page says how many intervals were left out, and reports a failure in one whose builds cannot be told apart as either build's.

| Area | Works | Problem | No evidence |
| --- | --- | --- | --- |
| Screens | `<output>.daemon_page_flips` on a real card | Broker frames for a reason `BrokerFrameReason::is_expected` does not list, or daemon frames drawn and never flipped | Only frames the broker draws by design, or a broker that records no flips |
| X11 programs | Only `xwayland_dmabuf_commits_explicit` | Any `xwayland_dmabuf_commits_implicit` | Neither |
| Crashes | Reports readable, none of this build | A crash report of this broker build or of an observed run, one of a later start that recorded nothing, or `daemon_failed`/`device_lost` frames (a renderer writes no crash report) | Reports unreadable |

A problem shows at any uptime: one failing interval outweighs every good one, and the line under the page's title names it too, since the section can stand below the window's edge.

**Canonical moved on:** the newest observed build stays shown, but is green only if broker, desktop and renderer all are canonical's newest commit; otherwise what worked is yellow. A read-only `git diff` from the observed commits to the newest one names how many files changed below `src/compositor/hardware/`, `src/compositor/rendering/`, `crates/seeddesk-renderer/`, `crates/seeddesk-render/`, `crates/seeddesk-gpu/` and `crates/seeddesk-core/src/renderer_protocol*` (tests and `tjm.json` aside), and the page warns that the results prove nothing for the newest commit. A build with uncommitted changes cannot be compared, and the page says so.

## Where runs are kept, and how a chat reads them

Stored under `<git common dir>/seeddesk/release-checks/` — shown read-only in every chat's agent sandbox, never in brokered builds:

- `worktrees/<check>/`: detached worktree reset to canonical's newest commit (`git checkout --force`, then `git clean -fd`) per press; ignored build output (e.g. `target/`) persists between presses.
- `runs/<run>/run.json`: schema 1 record (`check`, `commit`, `runs`, `state`: `running` | `passed` | `failed` | `cancelled` | `interrupted`, times, supervisor host PID, `detail`, and per-run `attempts` with each step's `command`, `exit_code`, `log`, `artifacts`, and `failures` — failure output lines with retained paths rewritten to the run's copy).
- `runs/<run>/run-<n>-step-<m>.log`: full step output.
- `runs/<run>/run-<n>-step-<m>-artifacts/`: moved from worktree after the step (`.artifacts/` keeps its name; `tests/vm/artifacts/` becomes `vm-artifacts/`); worktree copies are cleared before each step.
- `runs/<run>/supervisor.log`: supervisor output.

Retention has two tiers. Each check keeps every failed run on canonical's newest commit, its newest 100 failed runs, its newest 20 other finished runs, and always the newest passed or failed run; the counts of deleted runs stay in `stats/<check>.json`. Of the kept runs, only the 10 newest failed and the newest passed one keep their artifacts; the others keep `run.json`, step logs and failure lines (`artifacts_pruned`, shown on a failed run as “only logs kept”). Read runs via `python3 scripts/release_checks.py status | history CHECK | failures CHECK [--commit COMMIT] | show RUN` (each with `--json`; outside a SeedDesk checkout, pass `--home <git common dir>/seeddesk/release-checks` before the command). **Ask a chat** on a failed or interrupted run prepares a new chat whose opening names the run, its `show` command, and its directory. On a card with several failed runs on the newest commit it names the commit's counts, the `failures` command, and the newest 20 failed runs with up to 12 failure lines each. Wait for one or more running checks without polling via `park_until_release_check` (see [Park until Release Gate runs finish](MUTATOR_GATE_RELIABILITY.md#park-until-release-gate-runs-finish)).

## Running and stopping

`release_checks::start` refuses an already-running check, maintains its worktree via `flake_hunt::keep_detached_worktree`, and launches that worktree's `scripts/release_checks.py supervise` in Flake Hunt's protected supervisor sandbox with the same ready-socket handshake for its host PID. The supervisor outlives the window. **Stop** sends SIGTERM; the supervisor terminates the running step's process group (SIGKILL after 2 minutes) and records `cancelled`. Stop also ends a loop and a wait between runs.

**Loop** (`release_checks::set_loop`) starts a check that is idle, or lets the one under way go on into a loop. Each run moves to canonical's newest commit first. After failures in a row the loop waits 1, 2, 5, 10, then 15 minutes, and starts early on a new canonical commit or **Run now** (`release_checks::run_now`). Switching Loop off lets the current run finish, and ends a waiting loop at once.

A window reading a `running` record whose supervisor (host PID running `release_checks.py supervise --check <id>`) is gone marks it `interrupted`.

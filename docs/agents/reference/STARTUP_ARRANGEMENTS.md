# Windows that start automatically

Startup arrangements save a window, tab group, or desktop to relaunch in place each session. They live in `PersistentState.startup_arrangements`, kept and applied by [`startup_arrangements.rs`](../../../crates/seeddesk-desktop/src/desktop/startup_arrangements.rs). A saved window can also carry a small JSON `state` for its program, exchanged via SeedDesk's window shell.

## Saving by example

- Window menu **Always automatically start like this** (`toggle_startup_window`) saves the window as it stands; for a tab, it reads **Always automatically start this group like this** and saves every tab in tab order with the front tab marked.
- Offered for mapped top-level windows of a program this desktop can start (`pinned_program_look(..).launch`), excluding the drop-down terminal and camera inset. Ticked while the window stands for a saved window: saved from it, or started from it this session (`ArrangementSession.windows`).
- Bar-button menu for multiple windows (`toggle_startup_windows`) carries the same group row, saving every window it stands for (with any tab groups) as one arrangement; ticked while every saveable window in it is already saved.
- Desktop menu **Always automatically start this desktop like this** (`toggle_startup_desktop`, on bare desktop) saves all windows on that desktop not on all desktops and not in scratchpad (1 arrangement per desktop).
- Captures the moment of press. Clearing removes that window (or, for a tab, its whole group) from its arrangement and drops any emptied arrangement; ticking again saves anew. No window moves. Saving a window removes it from any other arrangement.

## A saved window and bounds

- `StartupWindow` fields: unique `id`, `program` (`PinnedProgram`), `desktop` (from 1), `display` (if >1 non-mirror display connected), `area` (from display work area), `placement` (`usual`, `floating`, `maximized`, or a snap slot), `keep_above`, tab `group` number within its arrangement, `front`, and program `state`.
- `valid_startup_arrangements` (also run by `validate_private_state`): <=32 windows total, <=4096 bytes compact JSON per `state`, <=16 KiB total states, and whole tab groups with 1 front tab each. Saving refuses anything that would not fit the saved desktop (`persistent_state_fits`).

## Session start and settlement

- `begin_startup_session` runs on restore with whether restore found no generation state (only the first restore of a login): then all saved windows queue in `GenerationState.startup`. Mid-session takeover from an arrangement-unaware generation starts nothing.
- `drive_startup` starts 1 queued window per 250 ms wake (`schedule_startup`), paused while the lock screen stands, via `launch_pinned_program` on the saved display (or primary), with launch rectangle replaced by saved area laid on that work area and service-context key `startup_window=<id>`. Unknown programs (catalogs still being read) requeue at the back for up to 120 wakes, then skip for the session. `startup_launch_registered` ties the launch context to the saved window.
- `settle_startup_arrangements` runs in the migration pass after `settle_window_rules` (nothing placed while lock screen stands): places each startup launch's first mapped top-level window once with `apply_window_rule` (desktop, display, slot or floating, keep above; exact saved area for free/floating), then joins, orders, and sets `front` for each saved tab group.

## Services and shell integration

- `startup_state` (any program may ask; reaches only its own; for Asset Repository apps, saved data records the repository's name beside the app ID and returns only to that repository's app—another repository's app taking the same ID gets `null` on restore and clears earlier data on store): watches survive generation reload (`startup_watch_restored`) and drop on socket close (`startup_watch_closed`). Each capture is consumed by its first answer; at most 64 wait at once.

| Request | Reply |
| --- | --- |
| `{"service":"startup_state","version":1,"operation":"restore"}` | `{"result":"restored","version":1,"state":…}` (`state` for this launch's `startup_window`, or `null`) |
| `…"operation":"watch","window":"wayland:<handle>"` (or `x11:<hex XID>`) | `{"event":"watching","version":1}`, then `{"event":"capture","version":1,"capture":N}` each time a window exporting that handle for this launch is saved |
| `…"operation":"store","capture":N,"state":…` | `{"result":"stored","version":1}`, or `unavailable` with a reason (wrong launch, oversized, or no longer fits) |

- `startup_arrangements` (authenticated Settings launch only; Settings' **Startup Applications → Startup windows** tab lists arrangements, `apps/settings/src/pages/startup_windows.rs`):

| Request | Reply |
| --- | --- |
| `{"operation":"query","service":"startup_arrangements","version":1}` | `{"result":"arrangements","version":1,"arrangements":[{"id","desktop","programs","tabs"}],"maximum":32}` |
| `…"operation":"remove","arrangement":N` | the same list without it |
| `…"operation":"start","arrangement":N` | the list; its windows are queued as a session start would |

- `seeddesk-app-window`'s [`startup_state`](../../../crates/apps/seeddesk-app-window/src/shell/startup_state.rs) module serves `Application::keeps_startup_state` apps: exports each window via `zxdg_exporter_v2` (X11 uses XID) with 1 `watch` per window, queries `startup_state(window)` on capture to store, and calls `restore` once on turn 1 to pass non-null state to the first window's `restore_startup_state` ([APPS.md](APPS.md#windows-that-start-automatically)).

## Tests

- `crates/seeddesk-desktop/src/tests/startup_arrangements.rs` covers saving a window/group/desktop, starting a new session and placing arrivals, regrouping, mid-session takeover, `startup_state` service, and bounds. Shell request bodies are tested in its module; Settings' section in `startup_windows.rs`.

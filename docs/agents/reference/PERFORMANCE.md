# The performance record

SeedDesk writes content-free performance snapshots ~1/minute. Start with the interval containing a reported problem, then use opt-in workloads in [PERFORMANCE_HARNESS.md](PERFORMANCE_HARNESS.md) to isolate it.

Chat launchers set `SEEDDESK_PERFORMANCE` and mount that directory read-only; use it instead of guessing a runtime layout:

```sh
jq . "$SEEDDESK_PERFORMANCE/current.json"
jq -s '.[-10:]' "$SEEDDESK_PERFORMANCE/history.jsonl"
python3 scripts/frame_stalls.py              # current session
python3 scripts/frame_stalls.py --since boot # sessions since boot
```

`current.json` is atomically replaced with the newest schema-8 snapshot and appended to `history.jsonl`. At 8 MiB `history.jsonl` rotates to `history.previous.jsonl` (retaining 1 preceding file). Files survive their session. The directory is account-owned `0755`, files `0644`, under the protected account runtime; unconfined programs of that account can modify them. These records are diagnostics, never evidence selecting a trust layout.

Intervals during which the lock screen, machine lock, or desktop administrator password prompt held the keyboard record `private: true`: `interval` and `window_control` are empty, `broker`/`generation`/`session_other` report zero CPU time (keeping process counts/memory), machine CPU busy/user/system percentages round to the nearest 10%, and nothing merges into `session` (which instead counts them in `private_intervals`); the desktop generation also omits frame timings for those requests.

Current sessions use `<NSS home>/.local/share/seeddesk/runtime/data/performance`; `frame_stalls.py` accepts `--performance-dir` for an explicit retained path.

`SEEDDESK_PERFORMANCE_SNAPSHOT_SECONDS` sets startup cadence (1–3600 s). Invalid values keep the 1-minute default; `performance_recording_started` reports the actual choice. Mutator-mode guests and human-granted interactive VMs use 1 s; other guests keep the default.

## Catching something fast on a running desktop

Raise cadence without restarting or losing state by running as the desktop account (substituting its account-database home):

```sh
"<NSS home>/.local/share/seeddesk/runtime/artifact/seeddeskctl" capture-performance --interval-seconds 1 --seconds 60
```

The authenticated generation-control socket accepts only the desktop user's request. Intervals must be 1–60 s and windows at least their own interval and at most 300 s; invalid requests are refused, never clamped. Ordinary cadence resumes automatically. The 1 s floor exists because process sampling reads `/proc` across the machine.

Start and expiry request boundary snapshots; the reply acknowledges cadence, not publication. One bounded worker drains measurements, samples processes, and publishes; the desktop thread copies context and attempts a nonblocking handoff. Only one snapshot may be outstanding. A busy worker leaves measurements and boundary requests pending without a growing queue while the capture window still expires at its original deadline; read `interval_seconds` for the achieved interval. Publication failures are logged and allow the next capture; a stopped worker is reported rather than replaced by synchronous desktop work. Shutdown does not wait for stuck storage.

The same 8 MiB rotation bounds fast captures and evicts older history, so read the window while fresh. `scripts/frame_stalls.py` joins broker snapshots and component reports by session/minute, prints component shares and raster costs, and emits the join with `--json`. A component with no frames during the selected session has no share there, even if its older cumulative finding remains.

## Take Over request timing

Optional `window_control` records retain the newest 128 broker requests per interval plus an explicit dropped count, drained at each snapshot. Fixed operations, monotonic timestamps, sizes, and outcomes separate dispatch, capture, and encoding without user content; missing sections mean absent coverage. See [TAKEOVER_LATENCY.md](TAKEOVER_LATENCY.md) for the live trace, provider limits, and opt-in Wayland/X11 comparison.

## Snapshot identity and scope

`run_id`, broker/generation build IDs, and `generation_candidate_id` identify sessions and reloads; `sequence`, `captured_unix_seconds`, `session_uptime_seconds`, and `interval_seconds` locate each sample.

`interval` drains measurements since the preceding snapshot; `session` accumulates the same shape since broker startup. Capture-time top-level sections are `desktop` (counts, activity/failure state), `graphics` (capabilities, displays), `appearance` (theme/effect context), `system` (CPU/load/memory), and `processes` (resource attribution; the first sample sets a baseline with no CPU deltas).

## Durations

`phases` holds count, total/mean/min/max ms, histogram p50/p90/p99 (bucket upper edges capped at the observed maximum), and, where measured, thread `cpu_ms`. **Phases nest: never add their totals.** `frame_paint` is inside `frame_submit` and `frame_render`; generation serialization is part of its round trip.

CPU close to wall time suggests computation; much smaller CPU suggests waiting without identifying its cause; absent CPU means CPU time was not measured. `loop_dispatch` includes idle event-loop wait (read its CPU cost); its `interval` `count / interval_seconds` gives completed broker dispatches/s (including timer wakes). Compare same-length idle windows before and after a restart; this measures broker loop frequency, not whole-machine wakeups or processor sleep-state residency. `input_event` runs on the pointer thread; `input_deliver` is loop-thread work. `generation_snapshot` runs on a worker; `generation_reload` measures the loop-thread replacement transaction.

Ordinary generation events and keys are asynchronous (slow completed exchanges need not block `loop_turn`), while restore/hello remain bounded synchronous exchanges. `desktop_work_coalesced` counts merged queued work; `desktop_wakes_caught_up` counts wake-ups sent ahead of input or program news to bring the generation's motion clock to its arrival (1 extra exchange each); see [HOT_RELOAD.md](HOT_RELOAD.md#the-asynchronous-exchange).

Worker snapshot durations do not measure event-loop stalls. Spans crossing a drain enter the following snapshot when completed; publication time is not operation start time. Slow-stage journal events retain the enclosing snapshot sequence, and pre-snapshot startup failures may leave `phase_stalled` journal evidence. Exact phase names live in `Phase::ALL` in `crates/seeddesk-core/src/performance.rs`.

## Counters

`Counter::ALL` in `crates/seeddesk-core/src/performance.rs` is the complete name list.

| Counters | Read together |
| --- | --- |
| `frames_over_budget / frames_queued` | Rendered frames exceeding their display's period; independent of missed refreshes |
| `vblanks_missed`, `flip_cadence`, `stalls.frame_wait` | Owed refreshes missed, their distribution, and wait in ms |
| `frames_empty`, `surface_commits` | Changes producing no visible damage |
| `frame_callbacks_with_flip`, `_without_flip`, `frame_callback_trees_visited` | Callbacks partitioned by clock source vs routing work; cancelled idle timers and suppressed cross-output callbacks explain avoided work |
| `dmabuf_commits_explicit`, `_implicit` and readiness/wait/fallback/failure counts | Buffer synchronization; `implicit_acquire_poll_ready` proves only current readability (including buffers with no reservation fence) |
| `xwayland_dmabuf_commits_explicit`, `_implicit` | This session's X servers only; implicit fallback despite offered `linux-drm-syncobj-v1` can leave a fence-less driver with nothing to wait on |
| `presentation_feedback_presented`, `_discarded` | Requests reaching a flip vs hidden, empty, abandoned, or unqueueable content |
| `frames_full_repaint`, `frames_unfenced` | Whole-display repainting and GPU waits without exportable fences |
| `render_elements`, `render_draws`, `render_pixels_drawn` | Element, draw-call, and fill work |
| `scene_*`, `cursor_*`, `frame_damage_*` | Changed shell/cursor art and final renderer damage |
| `frames_scanned_out`, `frames_overlay_planed`, `frames_cursor_planed` | Hardware-plane use, subject to buffer and composition constraints |
| `capture_frames_streamed`, `_dropped` | Compositor recording throughput/backpressure, unrelated to QEMU `capture_frames` observations |
| `backdrop_blurs`, `_kept` | Recomputed vs reused blur |
| `gpu_timings_unavailable`, `gpu_timings_disjoint` | Frames painted on a device unable to time GPU work, and checks discarding all pending GPU timings after a driver-reported disjoint operation |
| `gpu_programs_compiled`, `gpu_program_cache_hits`, `gpu_program_compile_failures` | Programs compiled, declared programs found already compiled when the scene's declared programs changed, and failed compilations |
| `generation_request_bytes`, `_response_bytes`, `_failures` | Actual protocol volume and failed exchanges |
| `private_intervals` | Session-only count of intervals where lock screen, machine lock, or admin password prompt held keyboard; never recorded in `interval` |

Ordinary Wayland clients may use implicit fencing; aggregate implicit counts alone identify no failure. Zero client-plane counts do not establish a hardware fault (assignment depends on buffer export, plane formats, geometry, stacking, and driver acceptance; cursor-plane assignment is independent).

Generation traffic contains deltas after restore, not the whole desktop; divide bytes by `generation_requests` before comparing intervals. Opaque state travels only on restore/export; generation timing samples travel with clock replies.

`pointer_buttons` includes physical reports filtered before logical delivery; button outcome counts classify admitted logical transitions. Scroll outcomes partition `pointer_scrolls` into `_delivered`, `_claimed`, and `_unfocused`. Rising unfocused counts point to routing; claims include modal shell handling and, for buttons, client press triggers.

`samples_refused` combines malformed/unauthenticated samples, invalid/stale process-role roots, and bounded-group overflow; it is not specific to one group.

## Outputs and graphics

Normalized connector names join `outputs`, `graphics.displays`, `presentation_intervals`, and `flip_cadence`. A bare output key measures `frame_render`; `.plan`, `.draw`, and `.finish` split `frame_paint`. Per-display `.frames_over_budget` counts frames exceeding that display's period with mean/max duration (absent = none in that interval); `.vblanks_missed` carries only a count and is absent when zero or without a usable counter.

`.broker_frames.<reason>` counts frames the broker's own renderer drew instead of the render daemon by fixed `BrokerFrameReason`: `buffer_layout` (window GPU buffer layout the daemon does not import) or `cursor_size` (client cursor the cursor plane cannot hold). Their sum equals the bare output key's count on a display with no copied daemon frames; absent means none. The journal event with the same reason adds the surface kind ([RENDER_ENGINE.md](RENDER_ENGINE.md#36-why-the-broker-draws-a-display)).

`BrokerFrameReason::is_expected` splits the reasons: expected ones are drawn by the broker by design (transitions and held pictures, shell art in motion, magnification, rotation, mirroring, window and pointer effects, direct scanout, a daemon still starting); every other reason means a daemon frame should have reached the display and did not.

`<output>.daemon_page_flips` counts page flips the kernel reported complete that put a render daemon's frame on the display (`interval` and `session`; `count` only, its times are zero). `<output>.daemon_frame` counts frames the daemon drew, which proves no flip; at most one drawn frame per display waits for its flip at a snapshot, and an unchanged daemon picture flipped again for a moved pointer adds a flip without a drawn frame. Copied (`memfd_shm`) daemon frames reach the display through the broker's own flip and never count.

`graphics.devices[].renderer` says who draws for that device when the snapshot is taken: `transport` (`dma_buf_sync_file`: daemon buffers scanned out directly; `memfd_shm`: daemon frames copied through shared memory; `broker_only`: no daemon runs), the running daemon's stamped `build_id`, and the `device` it draws with (PCI address, `gles3`, `cpu-software` or `other`; no other text is kept). `graphics.displays[].device` is the index of the display's device in `graphics.devices`. All are additive to schema 8: a device without `renderer` comes from a broker that counted no `daemon_page_flips`, so there their absence is missing coverage, never zero flips.

Snapshot identities name what ran at the snapshot's end. An interval belongs to one build only if the same run's preceding snapshot (`sequence` one lower) names the same broker, generation and renderer builds and the interval has no `generation_reload` phase; `session` sums every build since broker startup and attributes nothing to the newest. The Release Gate page's [Hardware evidence](RELEASE_GATE.md#hardware-evidence) reads the record that way.

Each display reports dimensions, refresh/period, scale, scanout pixels, format, modifier, and plane capabilities; compare frame duration vs period and damage pixels vs scanout pixels. `presentation_intervals` measures broker-clock time between flips (needing >= 2 presentations); compare mean vs period and read max for the longest unchanged picture.

Read cursor counters together: plane use with unchanged cursor art can reflect movement without repaint, while zero plane use can mean composition, an absent cursor, or a pointer outside that output. `cursor_runs_changed` counts shell-art changes; composed cursor textures can also be reused.

Render devices report driver, fences/export, instancing, and blits. Without `export_fence`, GPU waits can appear in `frame_paint` CPU time. A `linear` scanout modifier can impose whole-surface conversion cost.

## GPU time and program compilation

`graphics.devices[].gpu_timing` indicates whether a device's GLES context advertises `GL_EXT_disjoint_timer_query` (or desktop GL `GL_ARB_timer_query`) with a nonzero-width timestamp counter; `GL_EXT_timer_query` takes no timestamps and counts as unavailable. Without timing, every painted frame counts `gpu_timings_unavailable` (typical for software renderers and headless sessions).

With timing, `gpu_passes` holds GPU time per fixed pass (`shell`, `windows`, `backdrop_blur`, `screen_effect`, `living_background`, `particles`, `color_transform`, `capture`) in the phase shape without `cpu_ms`. Consecutive draws of one pass in a frame form one run, so `count` counts runs (not draws) and includes untimed draws between first and last. Work timed inside another pass belongs to that pass (`backdrop_blur` includes composing behind the backdrop; `screen_effect` includes composing the display it reads). `<output>.gpu` in `outputs` is one frame's sum of its runs; capture frames appear only as `capture` and add no output tally.

Timestamps are requested while drawing and read on a later frame once the driver reports them available; nothing calls `glFinish` or reads an incomplete query. At most 4 frames wait per device (later frames go untimed rather than wait), and a driver-reported disjoint operation discards all pending timings and counts `gpu_timings_disjoint`. GPU timing thus lags by a few frames and may undercount busy devices; while it never stalls the CPU on `glFinish` or incomplete queries, GPU-side `GL_TIMESTAMP` barriers and query polling still incur driver-dependent overhead.

Render-daemon display frames add nothing to `gpu_passes` or `<output>.gpu` (which are the broker's own timestamp queries). The daemon reports two quantities (a display can carry both in one minute):
- `<output>.daemon_frame`: daemon wall time per drawn frame, from taking up `SubmitFrame` to answering it (scene decode, uploads staged while drawing, encoding, submission); excludes client-buffer registration (converting shared-memory pixels) and the broker's own copy.
- `<output>.daemon_gpu`: from just before frame submission until its render-done fence signalled (zero-copy Vulkan only); an upper bound on GPU work (includes waiting behind other device work and kernel signal-reporting delay), not per pass.

The daemon reads fences nonblockingly on the display's next submitted frame (so the newest frame is unreported until then, pending fences are rechecked on later frames, and at most 4 wait). Absent `daemon_gpu` means unmeasured, not free.

Compare tallies only at exact values (`mean_ms`, `max_ms`; no histogram). Histogram quantiles (`cursor_plane`) are bucket upper edges (e.g. 6.291, 7.340, 8.389, 10.486 ms), so state thresholds at an edge.

`phases.gpu_program_prepare` times preparing every GPU program a desktop answer's scene declares, on every device, before live state changes; it runs on every answer (unchanged themes cost lookups; theme switches pay compilation here). `gpu_programs` keys compile time by fixed program kind: `shaped_box`, `particle`, `backdrop_blur`, `screen_effect`, `living_background`, `retained_shell`, `color_transform`, `color_encoding` (the colour-managed working space's own programs). A theme's shader source, digest, and repository never become a key.

## Appearance

`appearance` records snapshot-time drawing context: `theme_source` (`built_in`, `asset_repository`, or `unknown`), `theme` (present only for `built_in`, holding its valid keyed shipped name), and `screen_effect`, `window_effects`, `living_background` (effects declared by the active GPU scene; read beside `gpu_passes` and `gpu_programs`). This desktop declares no broker screen effect, background program, or GLSL window-effect programs, so those read `false` / `0`; a theme bundle's materials are drawn by the render daemon and not counted there.

The generation reports a `ThemeTag` on restore and with 1-Hz samples, so switches appear within 1 s. Repository themes are judged solely by their `repository:` prefix and reported only as `asset_repository`. Invalid shipped names become `unknown` and increment `samples_refused`; unshipped theme preferences and unreported generations also yield `unknown`.

## Presentation cadence

Frame duration measures work; cadence measures arrival. `flip_cadence` uses raw DRM vblank counters in display refresh periods; `presentation_intervals` uses broker-clock ms and needs no working vblank counter.

### When a display has no cadence

**Missing `flip_cadence` means absent coverage, never perfect cadence.** Backends may repeat a counter or advance once per flip rather than refresh (the latter falsely reports uninterrupted 1-period intervals across long gaps). SeedDesk validates counters against kernel vblank timestamps over a rolling window (unaffected by broker scheduling delay).

Cadence is absent before initial validation (which requires kernel timestamps and a refresh period) or after validation fails; a repeated counter permanently disables cadence for that tracked output. Use `presentation_intervals` when cadence is absent.

### Reading a cadence that exists

| Field | Meaning |
| --- | --- |
| `intervals` | Measured flip-to-flip gaps (the first frame has no predecessor) |
| `periods` | Refresh periods covered by those gaps |
| `skipped_periods` | `periods - intervals`, including legitimate idle refreshes |
| `on_clock` | 1-period gaps; divide by `intervals` for the share |
| `mean_periods`, `max_periods` | Arithmetic mean and exact longest gap |
| `p50_periods`, `p90_periods`, `p99_periods` | Bucket upper edges capped at exact max: 1–7 exact, then 4 buckets per doubling |

`vblanks_missed` counts only skipped refreshes with damage already waiting at the previous flip; it deliberately undercounts damage arriving mid-gap, is a lower bound, and is absent without a working counter. Skipped periods alone identify no fault (an idle desktop owes no new frame).

```sh
jq '.interval.flip_cadence, .interval.presentation_intervals,
    .interval.counters.vblanks_missed' "$SEEDDESK_PERFORMANCE/current.json"
```

VT changes, lost flips, and mode changes restart interval baselines; a raw counter reset suppresses its period measurement while broker-clock intervals continue. Python readers and `jq` read mixed histories snapshot by snapshot; `performance::read_history` requires the exact current schema and refuses mixed files (not corruption).

## Stalls

`interval.stalls` and `session.stalls` measure gaps unseen by phase spans. Read **`max_ms`** (a minute's mean hides a multi-second freeze). Entries use the phase histogram shape without CPU time and record only after the wait ends.

| Entry | Obligation measured |
| --- | --- |
| `loop_turn` | Turn-to-turn event-loop interval; always armed, including idle `event_loop.dispatch()` timeouts (up to 60 s when quiet) |
| `cursor_plane` | Pointer movement through a frame carrying it on the cursor plane of the display the pointer stands on (all displays together); a frame of that display without one abandons measurement, and one of another display changes nothing |
| `<output>.cursor_plane` | Same per display; a pointer entering a display starts the wait afresh there. Waits ended by a hidden or composited pointer are uncounted, so an absent key is no proof of smoothness |
| `frame_wait` | Pending damage at the previous flip through next presentation (same conservative obligation as `vblanks_missed`) |
| `desktop_work_wait` | An event, key, or wake-up from joining the broker's queue to being processed |

`cursor_plane` and `frame_wait` undercount rather than accuse idle time. Read `loop_turn` with active obligations and `loop_dispatch` wait: because `loop_turn` includes idle `event_loop.dispatch()` timeouts (up to 60 s when quiet), a large maximum indicates a broker stall only when correlated with pending work or a non-idle `loop_dispatch` wait rather than normal idle sleep. Healthy loop turns with a large cursor/frame wait point downstream (inspect `wayland_client_backpressure`, presentation intervals, iowait, and load). Stalls >= 1 s also emit `desktop_stalled` on completion:

```sh
jq '.interval.stalls' "$SEEDDESK_PERFORMANCE/current.json"
journalctl -t seeddesk --since -10min | grep -E 'desktop_stalled|phase_stalled|thread_stalled'
```

For work lasting >= 1 s, `thread_stalled` covers `BrokerLoop` (a whole broker turn from the moment its wait ends, callbacks run inside `event_loop.dispatch()` included), `DesktopGeneration` (one answer; never timed while a password may be typed) and `MutatorDraw` (main window), matched by monotonic `start_us` and `elapsed_us`. `step` names the innermost phase or `stall_watch::Step` at the sample; `memory_*`, `io_*`, `cpu_some` (percent of the last 10 s some or all work waited, from `/proc/pressure`) and `memory_available_mib` state the machine's load as the stall ended. A wait of the loop for an X server of 250 ms or more is named by `x_server_slow_answer`. Thread resource deltas cover the full span (`cpu_us`, major faults, block input/output counts, voluntary/involuntary switches). A worker takes one mid-span sample recording only state and wait category. Uninterruptible sleep can accompany disk waits (alone it cannot identify the device or prove I/O); runnable with low CPU and large `runqueue_ns` supports scheduler delay. The queue delta runs from `offset_us` into the span to `after_end_us` after completion; a thread may be charged on resumption. Treat late/absent samples, unreadable wait channels, and zero counters on kernels without accounting as inconclusive; the 1-entry queue can drop a report while the observer is busy.

These broker stalls differ from component render-deadline misses below. Broker measurement changes require **Restart SeedDesk**, not a generation reload.

## Application launch

```sh
python3 scripts/launch_times.py                  # newest session
python3 scripts/launch_times.py --since boot
python3 scripts/launch_times.py --since retained
python3 scripts/launch_times.py --json
```

The reader uses each session's latest cumulative snapshot (avoiding duplicates across snapshots/history) and reports successful first-window count, weighted mean, and maximum, sorted by maximum; interval records locate a slow launch's minute, while cadence and rotation limit freshness/history.

`application_launch` keys end in `.process` (first authenticated Wayland connection), `.window` (first mapped content window), `.ended` (launch ended without one), or `.lost` (oldest unfinished entry displaced at the 32-launch limit). Tallies record count/total/mean/max ms from the start of broker launch preparation, before process/private-X-server setup. `.window` ends when the placeholder can be replaced (a splash qualifies; placeholder removal does not end timing); measurements are consumed once across remaps/reconnections. X11 uses its exact server launch root, preserving out-of-order attribution.

Registry apps keep their IDs; explicit Desktop Entry IDs use `entry.<SHA-256 of case-sensitive ID without .desktop>.window` (stable fingerprints, not anonymity). `launch_times.py` resolves local XDG entries and `--desktop-id org.example.Program` resolves removed entries; unknown fingerprints stay visible and JSON keeps the key.

Startup excludes pre-launch input, actual presentation, and document readiness. `.ended` may mean a headless command or existing-instance activation (not necessarily a crash), and `.lost` is no successful zero-time window. Still-running/no-content and pre-spawn refusals have no completed window sample. Commands inside terminals have no separate request (terminal timing measures the terminal); unknown file/URI handlers remain under the registered opener.

Groups allow 4 milestones for 64 registry and 256 installed-program keys; overflow increments shared `samples_refused`. Compare with `application_spawn`, but never subtract independently aggregated process/window means (populations differ and pure X11 has no Wayland-connection milestone).

## Interaction latency

Read `application_interactions["mutator.text_selection"]` in the relevant interval. Mutator reports normal conversation-selection drags continuously; other clients may use the authenticated recorder. Missing/older coverage is no evidence of speed, and session maxima may reflect an earlier gesture.

Every timing has count/total/exact max µs, worst context, and an 18-bucket histogram (250 µs, 500 µs, 1 ms, 2 ms, successive doublings through 16.384 s, then overflow); durations > 24 hours are clamped and counted.

| Timing | Boundary |
| --- | --- |
| `processing`, `background_work` | Coalesced-motion handling/endpoint lookup, and frontend background polling during a gesture |
| `turn_gap`, `paint` | UI-turn gaps including release's final gap, and drawing of a submitted update |
| `first_input_to_submit`, `latest_input_to_submit` | Oldest pending / newest represented client input receipt through submission |
| `first_input_to_present`, `latest_input_to_present` | Same receipts through actual presentation |
| `submit_to_present`, `feedback_delivery` | Submission to presentation, then delivery of presentation feedback |
| `callback_wait`, `pending_age` | Submission to pacing callback (no presentation proof), and oldest unfinished update's age from client input receipt per reporting batch |
| `presentation_gap` | Between presented updates only when another update was already pending (excludes stationary pauses and separate gestures) |

Spans overlap: never add them. Late feedback does not delay an already-presented frame. Client receipt excludes device/broker/socket-queue delay (not physical input-to-photon timings). Presentation requires explicitly advertised `CLOCK_MONOTONIC` and a timestamp between submission and feedback receipt; it identifies a commit, not visibility through overlapping windows.

Worst context retains build, observation time, fixed view, dimensions, scale, fastest entered refresh, retained message count, and background-agent activity (first/latest timings use their corresponding input's context; no text, offsets, coordinates, chat identities, or provider content is retained). Counters distinguish coalescing, changes, submission/presentation, discards, unavailable/invalid feedback, abandonment, and clamps. Release keeps the final highlight pending; cleared/switched-away updates are abandoned. At most 16 presentation requests remain outstanding; overflow counts unavailable while ages remain measurable.

Fixed local arrays flush <= 1/s using <= 13 requests below the receiving backend's 4 KiB limit, each aggregate sent once. Broker validation caps interval and session groups at 64 (independent of windows/chats/builds; overflow is `samples_refused`). Recorder protocol changes require **Restart SeedDesk**. The opt-in `make test-vm VM_MODE=mutator VM_CASE=selection-drag` measures real synthetic drags without a timing threshold.
## Continuous Mutator UI operations

`application_operations.mutator` covers normal UI cycles, including turns that neither draw nor select. `scripts/frame_stalls.py` prints it; `--json` retains `worst` context and receiving snapshot identity.

| Operations | Boundary |
| --- | --- |
| `ui_turn`, `active_turn` | Complete normal cycle; active time subtracts observed dispatch waits from wall and paired CPU time and is not contiguous |
| `dispatch`, `dispatch_wait`, `wayland_io` | Full calloop dispatch; pre-sleep through pre-read poll wait; separate prepare/flush/read/decode work |
| Key/pointer operations | Fixed input categories, including coalesced motion drain; no key/shortcut content |
| `host_poll`, `shared_chat_poll`, `workspace_manager_poll` | UI-thread result handling, separate from worker execution |
| `transcript_ingest`, `transcript_apply` | Read/decode then retained-model application, with consumed-entry counts |
| `transcript_restore`, `chat_discovery`, `chat_publication` | UI-thread restoration/scheduling, discovery results and durable-publication work |
| `hit_test`, `chat_switch`, `hover`, `draw` | Target lookup, conversation switch, hover and scheduled drawing attempts (drawing is not presentation) |
| `filesystem_completion`, `screen_reader` | UI-thread handling of each disk-worker result (including any requested chat reconcile); one due screen-reader window description |
| `changed_files_*` | Background Changes-card phases below, independent of UI cycles |

Other fixed operations cover polling, reconciliation and publication; `crates/seeddesk-mutator/src/frontend/operation_performance.rs` is authoritative.

Never add nested spans. `dispatch_wait` includes poll bookkeeping, not only kernel sleep; Wayland I/O stays active work. The adapter observes the sole lifecycle-aware source without altering readiness, callbacks, errors, registrations or wakeups; any new lifecycle-aware source must instrument its hooks too. Counts are span invocations, not input-event counts.

Each operation has count/total/exact max microseconds and the interaction histogram. `cpu_count`, `cpu_total_us`, `cpu_wall_us` cover only samples with both thread-clock readings: use `cpu_wall_us` as the wall denominator, never all wall time. `work_count` reports coverage of `work_units`; positive coverage with zero units is an observed empty poll. `clamped` reports the 24-hour bound.

`worst` retains source build, entry `started_unix_us`/`started_monotonic_us`, wall and paired CPU, fixed view, geometry/scale/refresh, chat/message counts, active updating and process-local UI-turn ordinal. Transcript spans use the processed chat's count; input retains its entry view. Ordinals are not globally unique. Join operation clocks/build/context to other records rather than snapshot publication time: long spans enter an interval only when their batch arrives. `active_turn` keeps cycle entry clocks while excluding waits from elapsed time.

Missing groups mean absent coverage (including stalled/unpublished clients), null slots mean no observations, missing CPU is explicit and zero refresh means no known clock. A draw sample exists only if the scheduler admitted a draw. Fixed thread-local slots flush populated operations once per second, below 4 KiB per request, without per-event logging/I/O. The broker caps 64 authenticated applications with fixed arrays; build/view changes add no groups.

Normal cycles exclude startup/reconnect recovery, provider processes and most background workers; pre-dispatch input, GPU and presentation use other records. Unreturned operations, abrupt exit or blocked transport can lose the final batch (no independent observer times unfinished work). New operation protocols require Restart SeedDesk and do not appear via generation reload.

## The Changes card

The changed-files worker runs off the UI thread. `changed_files_poll` measures only result handling; background spans measure:

| Operation | Boundary |
| --- | --- |
| `changed_files_queue` | Request through worker pickup; wall only across threads |
| `changed_files_range` | Chat range computation per repository |
| `changed_files_files` | Changed-path/line counting, including untracked reads |
| `changed_files_authors` | Coordinator authors, on a separate worker after list delivery |

Worker spans retain paired CPU when available, original entry clocks and fixed `review` context with zero geometry/counts/turn, carrying no paths, chat IDs or commit names. Returned list observations merge even when stale. Cancellation, discarded authorship results or disconnection can lose the tail; unstarted phases stay absent. Times are independent of UI totals.

`mutator_changed_files_read` journal/feed metrics give `elapsed_ms`, `queue_ms`, `tree_ms`, `range_ms`, `files_ms` and coordinator `authors_ms`; `elapsed_ms` sums the list part. `tree_ms` is the single chat-store listing deciding whether the card names writers; following the tree into each chat's transcript is author work after list delivery. Range logic lives in `crates/seeddesk-workflow/src/chat_range.rs`. Uncached Git commands incur auxiliary-sandbox startup cost (`session.sandbox-start`). Run `performance.py run --select mutator.changes-card` or `mutator.changes-card-authors` for scaled synthetic coordinator histories and phase breakdowns.

## Chat-host exchanges

`crates/seeddesk-mutator/src/frontend/host_lanes.rs` runs one ordered exchange lane per chat, up to 16 chats concurrently. A person's decision overtakes that chat's waiting status check. `host_poll` times UI result handling only.

Exchanges >= 1s emit `mutator_host_exchange_slow`: `elapsed_ms` splits into `queue_ms` and `exchange_ms`, with fixed wire `kind` and `answered`/`refused`/`failed` outcome. Long `exchange_ms` indicates a slow host; long `queue_ms` with short `exchange_ms` means waiting behind prior work. The safe feed drops the journal's chat identity. Start/re-proof uses one guardian worker; start emits `mutator_chat_startup_completed`/`_failed` with queue and elapsed time.

## SeedDesk component frame stalls

Task Manager's **Frame stalls** page complements broker measurements. Shared app monitors measure full-window render obligations against the fastest occupied output; Desktop measures a whole shell update against the fastest active display (omitting frame-stall and timing samples while lock screen, machine lock, or admin password prompt holds keyboard), Mutator its main window. Apps use their manifest ID; the app payload probe requires the linked monitor marker for interactive apps. Broker `application_frames` also covers non-reporting clients.

Every monitored frame adds wall/paired-CPU distributions and non-overlapping prepare/layout/allocation/raster/copy/encode/send/submit/finalization stages where applicable. Misses attempt a bounded nonblocking detail enqueue (PID, process-local frame ordinal, fixed view/trigger/change, target, elapsed/CPU, geometry/scale, exact stages). JSON/reporting runs on a worker; missing detail never removes aggregate observations.

Task Manager's background receiver is the sole writer. It listens only on `/run/user/<uid>/seeddesk-task-manager-frame-stalls-v3` (never an abstract name, preventing other-account hijacking and isolating sandboxes with their own `/run`). It authenticates UID/PID, closed frame sites and admitted component IDs, accepts one envelope per process per minute plus its closing envelope, and tracks at most 16 reporter processes per component. First reports cover the component's first interval; closing reports preserve its unfinished tail. Receive-time rate checks allow 5s clock slack; rejected envelopes are lost (senders cannot hear refusal).

Findings aggregate by component/site, keeping zero-miss denominators and per-build distributions. `$XDG_STATE_HOME/seeddesk-task-manager/frame-stalls-v3.json` (default `~/.local/state/seeddesk-task-manager/`) is capped at 8 MiB: 64 components, 48 findings, and per finding 64 recent slow contexts, 16 builds, 16 sessions and 720 minute buckets. Least-recently-heard components and least-recently-drawn findings are evicted to make room; additional occurrences stay counted after detail drop.

`runs` joins broker `run_id` via `SEEDDESK_RUN_ID`, preserving each session's frames/misses/distribution. `minutes` files an entire batch under its last frame's wall-clock minute (transport failures can span multiple minutes); non-SeedDesk receivers get minute series without `run_id`. Cumulative totals and a fast-turning detail ring cannot alone answer session-specific questions.

An authenticated **Clear stalls** request acknowledges discarding all findings, zero-miss denominators, summaries and broker-measured rows and publishing an empty document.

Read miss rate, p99 and worst/target together, then dominant stage, CPU share, view/trigger/change and frame ordinal. `occurrences_without_context` tracks detail loss; `builds` compares revisions. Rows stand latest stall first; **Copy diagnosis** (Ctrl+C) copies every cell of the selected one, and **Jump to process** selects the process behind its worst frame while that process runs. Rows **measured by SeedDesk** come from broker main-thread observations, not the app's instrumented span (both can coexist). `measured_snapshots_missed` counts gaps between observed snapshot sequences.

The broker remains authoritative for composition, GPU, queueing and presentation. `frame_stalls.py` joins per-display overruns/missed refreshes/cadence and phase tails with component misses (`cad:` = p50/p99 periods; `miss` = owed refreshes missed). Component misses without broker misses and vice versa identify different boundaries without proving a specific cause.

## Raster cost per device pixel

`frame_stalls.py` divides retained context wall/CPU nanoseconds by logical size scaled and truncated to device pixels. Columns `scale%`, `Mpx`, `ns/px wall/cpu` and `ns/px low-high`, and JSON `raster`/`by_scale`, normalize size and scale. The worst frame keeps its own dimensions/cost; median ring size cannot describe a differently sized worst frame.

## One window draws more than one thing

Compare low/high cost, median and spread to distinguish uniform large-window cost from intermittent expensive states. Reports flag retained frames costing >= 2x their median, with the multiple. Wall and CPU stay separate (waiting is not raster computation). This uses at most 64 retained **slow** contexts, not all frames; the report states context count and missing dimensions. A busy finding's ring can turn over in seconds.

## Generation samples

`generation` reports fixed timings: `request.total`, `state.migrate`, `scene.refresh`, `scene.compose`, `desktop.compose`, glyph/text rasterization and menu building. Compare request work with broker transfer to separate generation cost from pipe/scheduling, and composition count with refresh count for repeated composition. Text rasterization counts cache misses, not moving an unchanged cached label. Names match `[a-z0-9_.-]{1,80}`; each response is bounded.

## Application work

`application_work` keys combine authenticated registry ID and four fixed phases: `.event` dispatch, `.layout` retained geometry construction, `.paint` submitted frame rasterization and `.present` submission through pacing callback. Tallies hold count/total/mean/max milliseconds. Compare layout reuse vs events/paint, paint duration vs display period and callback count vs refresh (callbacks are not presentation proof). Clients supply only fixed phases and bounded numeric aggregates; older/uninstrumented clients may omit them.

```sh
python3 scripts/performance.py run --select mutator.redraw
python3 scripts/performance.py run --select mutator.caret-frame
```

These offline synthetic fixtures warm font/layout caches and measure whole-window drawing or planning plus changed-region painting without reading conversations or starting providers. Dispatch and presentation need live records. Compare identical fixtures on the same machine; timings are not acceptance thresholds.

## Application frames the broker measures itself

`application_frames` requires no client instrumentation. It measures submitted window/menu/inlay buffers (excluding cursors/drag icons), main-thread CPU from `/proc/<pid>/schedstat`, frame pacing and delivered-input response.

| Fields | Meaning |
| --- | --- |
| `frames`, `measured_frames`, `late_frames` | Submitted buffers; available CPU verdicts; CPU work exceeding selected display's period |
| `worst_work_ms`, `worst_period_ms` | Measured frame with largest work/period ratio |
| `unmeasured` | Mutually exclusive, ordered reasons (`no_deadline`, `no_prior_frame`, `unavailable_clock`, `idle_span`); `measured_frames` + `unmeasured` = `frames` |
| `pacing` | Refresh-period gaps for consecutive frames within 100 ms; descriptive, not a deadline verdict |
| `input` | Delivered button/non-modifier key/scroll through next frame on any connection surface (pointer motion has no expected frame response) |

Older snapshots without reasons retain unexplained frames as `unknown`. Input `slow` means > 100 ms with the client working at least half the span; mostly-idle late responses become `unattributed` and are excluded from `answered`.

CPU decides work lateness (wall alone cannot distinguish idle time). Baselines use the latest known unfinished-work boundary: previous frame, input ending a 100 ms quiet spell or pending discrete input. Spans > 1s count only when mostly busy, deliberately understating work rather than charging idle timer wakeups.

Deadline selection follows callbacks, including one clock for spanning windows, popups/subsurfaces and first-live-output offscreen fallback. Selected output changes, refresh changes and hide/restore reset baselines. Hidden windows lack deadlines unless independent window control preserves their callback route; unplaced inlays and no-live-output windows also lack deadlines. Counts reflect buffer submissions, not scanouts.

Material limits:
- Worker-thread drawing, GPU waits and blocking I/O are not main-thread CPU; full verdict availability is not full work/wait coverage.
- X11 keeps per-window frame/pacing/input attribution but no work verdict (Xwayland CPU is server CPU; any connection window can answer input).
- Scheduler accounting can lag by one kernel tick; measured CPU is capped at elapsed wall time. Two windows of one process can charge each other's CPU between their own frames.

Keys use registry IDs; unknown programs share `unregistered`. Generic Desktop Entry launchers use IDs such as `desktop-entry` and `desktop-entry-dbus`. No displayed content is read. Empty means no observed application frame. Task Manager folds snapshots into **measured by SeedDesk** rows.

## Process attribution

`processes` reports CPU, RSS, threads and major faults for broker, generation, registry apps, unnamed session helpers and anonymous outside-session totals. CPU% is per core (100% = one core). Ancestry is authoritative; process group is a reparenting fallback. System CPU uses the first eight `/proc/stat` counters, excluding double-counting `guest`/`guest_nice`.

Authenticated `application_roles` partitions each app's existing total into `frontend`, `guardian_chat_host`, `provider`, `provider_descendant`, `authoritative_gate`, `diagnostic_gate` and `unknown`. Exact roots and same-group descendants take fixed roles; proven provider descendants in other groups are not assumed to be tools. Every process enters exactly one role—**never add role totals to the application total**. Apps without publications have no role entry.

The broker accepts atomic publications of at most 128 roots only from a live member of the original launch group, verifies reporter/root start times and launch ancestry, and revalidates against each sampling `/proc` read. Provider and sandbox descendant groups cannot report. Trusted frontend, guardian/host capabilities and build requests provide Mutator roots/kinds. Expired/reused, foreign or overflowing roots leave affected processes in `unknown` without removing them from app totals.

## Background disk writes

`background_io` observes I/O below `seeddesk-background-work.service` without admitting, ordering or judging jobs. It attributes `job-<slot>` cgroups by `user.seeddesk.job`/`user.seeddesk.kind` labels, which SDScheduler does not write (its jobs run as `sdsjobs` slice units), so `jobs` and `vm_runs` stay empty. The delegated `io` controller includes kernel writeback while the cgroup lives.

| Field | Scope |
| --- | --- |
| `group` | Hierarchical read/write bytes/ops and some/full I/O stall ms |
| `jobs` | Per-job interval deltas, kind and cgroups seen (`runs`); invalid job IDs use `unlabelled`; capped at 128 IDs then `jobs_dropped` |
| `unattributed_written_bytes` | Group writes outside job cgroups (other work, removed-cgroup tails, later writeback) |
| `vm_runs` | QEMU host I/O share inside VM jobs net of cancelled writes; largest writers first, capped at 64 then `vm_runs_dropped` |
| `system_drives` | Physical root-filesystem disks through mapper layers: write bytes/ops and completed flush count/time |

The worker samples job cgroups every 1s to retain short jobs, summing physical drives and excluding stacked devices to avoid double-counting; jobs vanishing between samples still leave gaps. Guest virtual-drive writes/flushes live in check history, separate from QEMU host I/O. Unsupported counters stay absent, not zero. Source: `crates/seeddesk-core/src/performance/background_io.rs`.

## Privacy

Snapshots are world-readable and structurally exclude user content: no titles, client-chosen identities, command lines, paths, clipboard, provider payloads or conversations. Names are fixed constants, kernel outputs/drivers/disks, GPU PCI addresses, authenticated registry IDs, pool-validated job IDs/kinds or shipped theme names. No shader source/digest, asset-repository name, theme name or hash is recorded; GPU passes and program kinds are closed vocabularies. Unknown clients and outside processes aggregate anonymously. Role-validation PIDs/start ticks stay in bounded live memory and are never serialized. New measurements must preserve this.

Component stall files separately retain authenticated PIDs/frame ordinals, build/run IDs and closed numeric contexts—never text, pixels or client labels. Raw Desktop Entry launch names are hashed as described above.

Private intervals (lock screen, machine lock, or desktop admin password prompt holding keyboard) emit `private: true` (empty `interval`, no `window_control` trace, zero CPU time for `broker`/`generation`/`session_other` while keeping counts/memory and leaving `applications`/`application_roles`/`outside_session` unchanged, machine `cpu_busy_percent`/`cpu_user_percent`/`cpu_system_percent` rounded to nearest 10%, and `session` totals unchanged beyond `private_intervals`); desktop generation also omits frame timings and stall reports. New recorder measurements follow the private-interval drain automatically; any new lock mechanism, desktop password prompt, or per-interval record beside these two must follow the private-input mark.

Implementation references: `crates/seeddesk-core/src/performance.rs` (schema/recorder/sampler/writer), `crates/seeddesk-core/src/application_frames.rs` (external frame measurement), `src/compositor/wayland/frames.rs` (commit/callback/input hooks), `src/compositor.rs` (broker work), `src/compositor/hardware/outputs.rs` (flips), `crates/seeddesk-desktop/src/main.rs` (generation work) and `crates/seeddesk-mutator/src/frontend.rs` (UI work and role roots).

Launched apps receive the broker-owned performance directory. Task Manager reads only a supplied nonempty absolute path; without it, component reporting stays active and broker folding is skipped with one startup diagnostic, never probing a legacy/home-derived alternative.

Full-screen effects add per-output `effect_frames` and `effect_dropped_over_budget`. Three consecutive submission or owed-scanout overruns disable that output's effect until source changes (streaks are separate; idle gaps excluded). `effect_escape` counts `Ctrl+Alt+Shift+E` disabling effects for the session. Still effects count only otherwise-requested frames; effects using `time_seconds` or `pointer_position` count every refresh. No shader/theme text or window identity is retained.

## Mutator coordination delivery

The content-free Mutator diagnostic feed exposes fixed lifecycle events, counted once per emission by the diagnostic reader (`records` carries update count where relevant). These are host observations, not token or subscription-dollar savings:

- `mutator_updates_queued`: newly saved non-waking update (1 record).
- `mutator_updates_coalesced`: pending progress entries replaced in that durable save by the same sender and explicit subject key; original text/provenance stay in chat history, aggregate telemetry keeps neither.
- `mutator_updates_attached`: updates first transferred to a useful input's durable outbox or bound to a mixed handover; retrying that binding does not recount.
- `mutator_updates_delivered`: carried updates in an input admitted by the provider writer (proves transport admission, not that the model read or acted on them; later explicit refusal and retry can produce another admission).
- `mutator_wait_ended`: wait resumed for fixed `outcome` reason (person input, routed action/question, child change, gate/diagnostic result, landing or restart; results and early input are separate reasons). Not a provider-start count.
- `mutator_wake_repark`: next new durable park after a wake, with elapsed time, previous wait kind/reason and `records` = completed turns in between. Selecting 0 or 1 completed turn yields an observable wake-then-repark proxy without proving substantive work.

`mutator_wait_ended_without_news` measures failed handoff separately from delivered updates followed by another park. Repeated wrapper text alone proves neither duplicate delivery nor an empty turn.

The wake-then-repark proxy is host-local and resets across host replacement; aggregate diagnostics hold no polling timer or retained message content. Queued updates and handover bindings survive restart in the durable notice store. Sender records stay pending until attachment or supersession, so archive/deletion can still refuse info that never reached a useful input. Event publication is best effort (crash boundaries can omit emissions). Batches have a 32 KiB text budget, allowing one larger bounded update to avoid starvation; remaining info waits for another useful input (no useful input means info stays queued). Requested results must use interrupt delivery or typed child-report/question paths.

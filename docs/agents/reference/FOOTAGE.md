# Scripted footage

Promotional SeedDesk videos come exclusively from the scripted footage recorder, never screen filming. Plain-text demo scripts (written by a person or agent) play inside the headless session (`src/compositor/footage/`): real broker, real desktop generation, and real app processes on a manual clock. The production renderer composes every frame at the script's display size and refresh, writes it losslessly, renders what the desktop sounded into a sound file beside it, and records window and control positions in a sidecar so editors can zoom to named controls (e.g., “the Merge button”). For the desktop shell and apps whose clocks and workers are wired to the footage harness (including `calculator`, `mutator`, `task-manager`, `seedterm` with its sealed shell, `hold_while`-wired paths in `notepad`, `file-explorer`, `paint`, and `settings`'s Appearance page, `settings`'s Sound page on its stand-in sound server, and its Installations page on its stand-in saved-build helper), the same script on the same build produces bit-identical frames so footage re-records in minutes when SeedDesk's look changes (other app paths, host state, and unheld workers can still vary; see below).

## Recording

```sh
make focused CMD='make footage SCRIPT=footage/examples/desktop.footage OUT=.artifacts/footage/desktop' EXPORT=.artifacts/footage/desktop
make focused CMD='make footage SCRIPT=my-demo.footage OUT=.artifacts/footage/take-2' EXPORT=.artifacts/footage/take-2
make focused CMD='make footage SCRIPT=my-demo.footage OUT=.artifacts/footage/take-3 VERIFY=1' EXPORT=.artifacts/footage/take-3
```

In a chat, [`make scene`](#recording-from-a-chat) generates these lines.

`make footage` first submits `build-rust-root-all-features` (the test executable that validates and records the script) and immediately runs a fast syntax check (`compositor::footage::check_script`, using the same Rust parser with no headless session, desktop generation, or apps) so script errors fail with their source line before anything else builds. Once valid, it submits the remaining builds as separate Test Worker Pool requests admitted with their own peaks (like `make job ID=…`, on this machine because builds stay in the running machine's store for restoration here): `build-rust-desktop-all-features` (desktop generation fault executables) and, for `app mutator`, `build-rust-mutator`. From a committed checkout, each stays in the shared build store and is restored by other recordings, scene chats, and gates on the same sources. It then submits an ad-hoc recording request declaring only recording memory (`footage.py`'s `memory_mib`), where builds are restored without compiling (`SEEDDESK_CHECKED_TEST_ADMISSION=restore`), script-declared apps get footage builds, and the recorder runs from the root build's record. For the recorder step alone, `scripts/footage.py` sets `SEEDDESK_TEST_JOB_ONLY=compositor::footage::record_script` and passes `--frame-directory <take> -- --include-ignored --nocapture` to `scripts/test_job_rust.py run` (the runner supplies `--exact` and the test name itself, rejecting either after `--`; the two trailing flags enable the opt-in test and show live progress). Every 100 kept frames, the recorder reports frame, script line, and rate, streamed live into recording output by `footage.py` (`sdscheduler_client.py run --stream-progress-prefix`); `search_remote_log` also inspects live logs of local running recordings.

With uncommitted changes in the checkout or an asset repository, or when placed where prebuilt stores are unavailable, the recording request compiles its builds and declares their peak. `make focused` hands the command unwrapped to `footage.py` (`scripts/focused.sh`), running in a chat via its build broker; chats without a SeedDesk worktree can also request a single build with `make job ID=<build job>` (routed by the workspace makefile to the broker's canonical checkout). `OUT` must lie under the checkout's `.artifacts/` (the test seal's only writable location), defaults to `.artifacts/footage/<script name>/`, and replaces any previous recording there.

A recording into `.artifacts/footage/<scene>/<take>/` that arrives whole removes other whole takes in `<scene>/` except the newest, keeping the two newest (`remove_old_takes`). Only whole takes (holding every frame named in the sidecar) are removed; failed, in-progress (recording or copying), and external folders stay. Recordings elsewhere remove nothing. Keep takes you want to preserve outside `.artifacts/`. Recording requests embed the script text, up to 96 KiB compressed (`SEEDDESK_FOOTAGE_SCRIPT`), since checkout snapshots omit external and Git-ignored scripts.

Recording runs in an SDScheduler workspace and returns its folder whole as a result (not evidence) via `footage.py`. Under `make focused`, `EXPORT` must equal `OUT`—`make footage` refuses before building (`OUT must equal EXPORT: …`) since anything outside `EXPORT` is lost with the workspace. The folder returns however the command ends (failed takes return frames recorded up to failure) and replaces any existing worktree folder of that name, so use a new folder per take. Before copying, SDScheduler checks destination free space; if it does not fit, it leaves the folder behind and reports (e.g., `'.artifacts/footage/take-2' needs 1.4 GiB; only 0.9 GiB is free on …`, no space kept in reserve), while the rest of `.artifacts/` returns as bounded evidence. Afterward, `make footage` verifies `footage.mkv` matches the sidecar's frame count (`ffprobe -count_packets`, without decoding) and `footage.wav` is as long as the video, and prints duration, frame rate, frame count, and file size per recording.

Any `EXPORT` command runs on this machine rather than a gate runner server (`requestMustStayLocal`, as for any whole export), avoiding network copies of e.g. 0.5 GiB for 30 s at 2560×1440@60 and waiting for local capacity instead.

| File | What it is |
| --- | --- |
| `footage.mkv` | Lossless FFV1 (RGB) Matroska video, all key frames (readable by any ffmpeg importer). |
| `footage.wav` | What a person at the desktop would have heard: 48 kHz stereo PCM16, exactly as long as the video. See [Sound](#sound). |
| `footage.json` | Sidecar (below). |
| `marks/<name>.png` | Full-size frame for each `mark`. |
| `marks/failed.png` | Screen on line failure; video, sound and sidecar stop at the last kept frame before it, with `"incomplete": true` in the sidecar. |
| `script.footage` | Recorded script. |
| `verify/` | With `VERIFY=1`, second recording compared frame-by-frame with the first. |

It is a diagnostic: no proof, no acceptance, no Try.

## Recording from a chat

```sh
make scene SCRIPT=drafts/welcome.footage NAME=welcome
make scene SCRIPT=drafts/welcome.footage NAME=welcome TAKE=second-hand VERIFY=1
```

A chat records from its workspace with `make scene` whether it has a SeedDesk worktree, only asset-repository worktrees, or none (no extra worktrees needed). Canonical's `scripts/scene.py` copies the script to `external/scenes/<scene>/script.footage` below the workspace, writes its [`INPUTS` manifest](TESTING.md#explicit-input-files-for-a-focused-diagnostic) (size and SHA-256) to `inputs.json` beside it, and runs:

```sh
make focused INPUTS=external/scenes/<scene>/inputs.json CMD='make footage SCRIPT="$SEEDDESK_DIAGNOSTIC_INPUTS/script.footage" OUT=.artifacts/footage/<scene>/<take>' EXPORT=.artifacts/footage/<scene>/<take>
```

`external/` lies outside every checkout, keeping worktrees clean and builds shared (uncommitted changes anywhere force self-compilation). Scripts that are uncommitted changes inside a chat worktree are refused; keep drafts outside worktrees.

Each recording gets its own folder since `EXPORT` replaces its target: omitted `TAKE` uses the next free `take-<n>`, and an existing `TAKE` is refused. Regardless of how the recording ends, the folder arrives whole under `.artifacts/footage/<scene>/<take>/` in the SeedDesk worktree, or in the gate checkout beside the workspace (`chat-<n>-<identity>.gate`, readable by the chat, not writable). `make scene` prints the exact path and writes nowhere else; handing a recording to an app uses that app's own functions with a file parameter.

Once a take arrives whole, `make scene` tidies numbered takes (`tidy_takes`): the two newest whole ones (including the new one) stay, while older whole ones and earlier incomplete `take-<n>` folders (failed or abandoned) are removed. Later in-progress takes, takes named with `TAKE` otherwise, and everything after a failed recording stay. Unremovable takes (as in the gate checkout) are named and left.

Before recording, `make scene` warns by line number about each `move` and `ask` line: they act at once, and a scene shows a hand at work (`glide`, `click TARGET`, `type`, `key enter`).

Without a SeedDesk worktree, a chat records in its gate checkout, created on its first diagnostic at canonical's newest commit and moved thereafter only by its own gate. `make footage-base` updates it to canonical's newest commit, and `make footage-base COMMIT=<canonical commit>` sets a shared commit across chats so they show one SeedDesk and share builds. It is refused while a chat gate or diagnostic runs, for commits outside canonical's history, and once the chat's gate accepted work (whose offer names that checkout's commit). Prior recordings stay; the sidecar's `seeddesk` identifies which SeedDesk a recording shows. Like `EXPORT`, these require a running SeedDesk that has them.

An editing program reading the sidecar may describe its own workflow through its app functions; read them after Take Over.

### Check the recorder before a shoot

From the chat workspace, try a short pointer glide with no app builds, keeping worktrees clean so desktop and recorder builds can be shared:

```sh
mkdir -p drafts
cat > drafts/recorder-check.footage <<'EOF'
display 640x480@30
mark start
glide 120,90 over 500ms
mark arrived
EOF
make scene SCRIPT=drafts/recorder-check.footage NAME=recorder-check VERIFY=1
```

Each run should select only `compositor::footage::record_script`. In the take folder printed by `make scene`, expect a 17-frame `footage.mkv`, `footage.json` naming `marks/start.png` at frame 0 and `marks/arrived.png` at frame 16, and both PNGs. `VERIFY=1` repeats the recording in `verify/` and compares frames.

To check the driver's arguments against the Rust job runner without building the desktop, run `make focused CMD='make job ID=py-footage'` in a SeedDesk worktree.
## The script

One command per line; `#` starts a comment outside quotes; quote strings with spaces (`"Hello, world"`, escapes `\"`, `\\`, `\n`, `\t`). Durations are `250ms` or `1.5s`, from `0s` to `3600s` (one hour, after unit conversion). Points are `X,Y` in desktop logical pixels from the display's top-left corner.

### The scene, before the first action

Appearance lines (`theme`, `text-size`, `high-contrast`, `reduced-motion`, `appearance`) configure setup before the first action and act as actions after it.

| Line | Meaning |
| --- | --- |
| `display 1920x1080@60 [scale 150]` | Required. Device-pixel dimensions, refresh rate (24–360 Hz), and scale (100–300% in 25% steps). Video has this exact size and rate. Portrait: `display 1080x1920@60`. |
| `theme NAME` | Appearance theme by stored preference name (`original` for Original). |
| `theme-permission NAME RIGHT` | Older scripts may list an input used by a built-in effect before the first action; replay validates the name and input and rejects duplicates, never changing access or writing a file. New recordings simply select the built-in theme. |
| `text-size PERCENT` | Text size, as Settings offers it. |
| `high-contrast on\|off`, `reduced-motion on\|off` | Appearance switches. |
| `appearance FIELD JSON` | Any other field of `seeddesk_ui::appearance::Preferences`, refused if SeedDesk would not read it. Default-omitted fields can still be named: `appearance screen_effects false`/`true` (Settings' **Screen effects**), `ambient_sounds`, and `typing_sounds`. |
| `app ID ...` | Apps to launch: built-ins listed in `footage/apps.json` (`calculator`, `notepad`, `file-explorer`, `settings`, `paint`, `mutator`, `task-manager`, `seedterm`), read by both the script reader and `footage.py`; asset-repo apps `repository:NAME:ID` (see [An asset repository's app](#an-asset-repositorys-app)); `browser` (real browser, listed as Chromium; see [The browser and the internet](#the-browser-and-the-internet)). Catalogued as the Start menu lists them, with real icons (cross-run bit-exactness depends on each app's clock, worker-hold, and host-state wiring). |
| `keyboard LAYOUT [VARIANT]` | Machine xkb keymap (`keyboard de`, `keyboard de nodeadkeys`); default `us`. See [The keyboard](#the-keyboard). |
| `chat "TITLE" [model KEY \| mixed] [parent "COORDINATOR"] [quarantine code-review\|security [pair "OTHER"]] <<END` … `END` | Mutator chat listed on open (first shown initially). `model` takes a key in `src/agent_models.json` (`claude-opus55`); omitted = Codex chat. `mixed` makes a mixed chat (no single model answers: messages use `agent KEY: …`, `reply` uses `model KEY`, UI shows the answering model while streaming). `parent` names an earlier `chat` as its coordinator (becomes coordinator, allowed its chats' models, shown in tree). Unknown model keys fail naming the line. Body lines: `you: …` or `agent: …`; unprefixed lines continue the prior message; empty = nothing said yet. `quarantine` (`code-review` or `security`) creates a Quarantine PR-review chat (shield/lens on row; header fact sheet and warning bands derived by host from `crates/seeddesk-mutator/src/frontend/quarantine/fixtures.rs`: agent-steering instruction file, Trojan Source override, blocked network attempts). Sidecar controls on card: `panel "Quarantine card"`, bands by headline (`alert` for alarm, `note` otherwise, e.g. `alert "Blocked 2 attempts to reach the network"`), lines as `text`, and `button "Show details"`. `pair` names an earlier unpaired Quarantine chat sharing the review (code review + security lens); Quarantine chats cannot be `mixed` or have `parent`. Needs `app mutator`. |
| `new-chat "TITLE" model KEY` | Chat the hand creates via **New chat** choosing KEY; `ask`, `reply`, and `progress` reference TITLE once created. Hand-created chats bind in order to the next waiting `new-chat` of that model; creating one with no waiting `new-chat` fails naming the line. Row reads by typed text, then first message. Needs `app mutator`. |
| `manager landed\|integrated\|conflict\|queued "CHAT"`, `manager gate` | Pre-recording Merge Manager history (oldest first) shown on Mutator's Merge Manager page: `landed` (integrated, tested, landed on canonical), `integrated` (taken in for gate), `conflict` (unmergeable, returned to chat), `queued` (held behind gate), `gate` (running on integrated). Order rules: `landed` before any `integrated`, `gate` after the `integrated` it tests and ending them, `queued` only after `gate`; each CHAT once. See [The Merge Manager page](#the-merge-manager-page). Needs `app mutator`. |
| `manager approve-dependency "CHAT" CRATE VERSION [young\|unestablished] sha SHA reason "TEXT" [eligible DATE] [criteria NAME]` | Manager took CHAT in, gate passed, holding landing for crates.io dependency approval: `young` (default, <30 days), `unestablished` (not established on crates.io); `sha` = `Cargo.lock` archive SHA-256; `reason` = freshness exception entry (for `young`, quoted under list name) or check shortfall (age, downloads, dependents, for `unestablished`); `eligible` = `YYYY-MM-DD` when young release is old enough; `criteria` = `safe-to-run` or `safe-to-deploy` (required for `unestablished`). Multiple lines can name different releases of one held landing (each once); must follow all other `manager` lines, with no `integrated`, `gate`, or `queued`. Merge Manager page shows the real card and answers presses as the manager does (see [A landing held for dependency approval](#a-landing-held-for-dependency-approval)). Needs `app mutator`. |
| `pool server "ALIAS"`, `pool run OWNER JOB [on "ALIAS"] [for DURATION]`, `pool wait OWNER JOB [after JOB]`, `pool done JOB passed\|failed [took DURATION] [on "ALIAS"]`, `pool priority "CHAT"`, `pool side-queue "CHAT"` | Initial Test Worker Pool state for Mutator's Test Jobs page: gate runner server alias; running job (local or on server, default DURATION 45 s); waiting job (ready or `after` another of OWNER's jobs); finished job run; Priority chat; side-queue chat. OWNER = `chat` title or `merge-manager`; JOB must exist in the recorded checkout's `TestJobDefinitions.json` or recording fails naming the line. See [The Test Jobs page](#the-test-jobs-page). Needs `app mutator`. |
| `maintainer-mode` | Opens Mutator in Maintainer Mode (sidebar shows **Review PR…** and wishlist); off without this line. Needs `app mutator`. |
| `review-pr "CODE" [lens "LENS"]` | Hand-started review via **Review PR…** → **Start review**: CODE names the code review chat, LENS its security lens (added unless hand unticks it). `ask`, `reply`, `progress` use these names once started; bound in start order. Always reviews the fixture PR, never GitHub (see [A review the hand starts](#a-review-the-hand-starts)). Mismatched lens fails naming the line. Needs `app mutator`, `maintainer-mode`, and a `chat` or `new-chat` (dialog offers their providers' models). |
| `change "CHAT" APP <<END` … `END` | CHAT changes built-in APP (not `mutator`) via a `git diff --relative` unified diff in APP's directory. `make footage` builds the changed app beside the ordinary one (see [A chat's offer and its preview](#a-chats-offer-and-its-preview)); once the hand presses **Try this version** in CHAT, later launches of APP run the changed build. Once per chat and app; needs `app mutator`. |
| `file PATH <<END` … `END` | File in the home folder with the given contents. Scripts cannot write the theme decision file. |
| `shell in PATH` | Starting folder in home for SeedTerm shells (`shell in SeedDesk` after `checkout SeedDesk` or `file`); default home folder. See [SeedTerm and its sealed shell](#seedterm-and-its-sealed-shell). |
| `shell "COMMAND" <<END [cadence DURATION]` … `END` / `shell "COMMAND" from "FILE" [cadence DURATION]` | Output SeedTerm's sealed shell prints when COMMAND + Enter is typed: one line per CADENCE (default `300ms`), `\wait DURATION` pauses instead, prompt returns one cadence after the last line. `from "FILE"` reads FILE beside the script (inlined by `make footage`/`make scene`). Needs `app seedterm`. |
| `checkout PATH` | Copies the recorded SeedDesk checkout to PATH in home (`checkout SeedDesk`) with session timestamps for File Explorer. Excludes `.git`, every `target` and `__pycache__`, top-level `.artifacts`, `.claude`, `app-repositories`, `sdscheduler/build`, `tests/vm/cache`, `tests/vm/artifacts`, and links (`player::copy_checkout`); ~50 MB in recording memory. |
| `seed N` | PRNG seed for hand variation (typing rhythm, glide arc); default 1. |
| `lead-in DURATION` | Desktop run time before the first kept frame; default `1s`. Even with `0s`, the clock waits for needed background artwork (including authorized theme artwork prepared on a worker); adds no frames and grants no permissions. |
| `time-limit 3h` or `time-limit 90min` | Real-time pool limit in whole hours or minutes, max `24h` (`make footage` requests `--time-limit-seconds` instead of its default 1 h), for slow renders like [a shape in space turning](#recording-a-shape-in-space-turning-smoothly). Shared across both takes when `VERIFY=1`. |
| `clock YYYY-MM-DDTHH:MM[:SS]Z` | Session UTC start (`clock 2026-12-23T18:59:00Z` → first kept frame = start + lead-in); default `2026-01-01T12:00:00Z`. Bar, calendar, lock screen, and file timestamps all use UTC, so write the bar's displayed hour with `Z` and no other offset. Invalid dates, time > 23:59:59, years outside 1970–2399, or missing `Z` are refused naming the line and format. See [The session's time](#the-sessions-time). |
| `saved-build "SUBJECT" started TIME [last-booted TIME] [commit HEX] [current\|loaded] [tested\|untested\|local-changes]` | Saved build listed on Settings' Installations page: SUBJECT = commit subject, TIME as `clock` formats it (`last-booted` defaults to `started`), HEX = 7–40 lowercase hex digits (default synthesized from line), `current` (running now) / `loaded` (loaded from list) on at most one line each, acceptance state (default `tested`). Tokens after SUBJECT accept any order; max 10 lines (one per build). See [Settings' Installations page](#settings-installations-page). Needs `app settings`. |
| `wifi "NAME" [signal PERCENT]` | Connected wireless network (default signal 80%) with internet answering; bar shows it instead of "No network service is answering". |
| `bluetooth on\|off` | Bluetooth adapter present, on or off (omitting removes the bar's Bluetooth button). After the first action, toggles the adapter (see Actions). |
| `bar bottom\|left\|top\|right` | Bar display edge (as Settings' display page stores it); default `bottom`. |
| `internet` | Lets `browser` reach public internet hosts. See [The browser and the internet](#the-browser-and-the-internet). |
| `theme-artwork full` | Draws the theme's whole background in every frame, theme bundle materials, emblem and ornaments included, as a live display shows it (Sci-Fi, Conversation Pit, Paper, Kintsugi, Vitrail). Without the line those are missing and no render daemon starts. See [The theme's whole background](#the-themes-whole-background). |
| `pointer hidden\|shown` | `hidden` omits the pointer from composited frames while the sidecar still records its path (for post-production cursors); default `shown`. |

`wifi` and `bluetooth` create a session-private system bus at `/run/dbus/system_bus_socket` inside the seal (`src/compositor/footage/machine.rs`), where the recorder answers as NetworkManager and BlueZ (including bar Bluetooth quick-action toggles). The clock waits until the bar reads them before the first kept frame. Without either line, no bus exists and the bar network button reports no service answers. Bar speaker/mic buttons have no sound server and report none answers; Settings' Sound page shows a stand-in ([Settings' Sound page](#settings-sound-page)).

The pointer starts slightly right of and below display center. The home folder is `/tmp/seeddesk/home`; every file and folder in it carries session time (start `2026-01-01 12:00 UTC` or `clock` + lead-in) from frame 1. Outside files (`/mnt/sds/worktree` in a recording request) carry host copy times and cannot be stamped (read-only); use `checkout` to show SeedDesk's files. Recorder-started programs read UTC: the C library via `TZ=UTC0` (`player::APP_TIME_ZONE`), and the shared toolkit (which reads `/etc/localtime`) via its `footage` feature (`localtime::TimeZone::local`). The session account is `seeddesk` regardless of host user. Remaining variation can still come from file-manager free space, timestamps of files written during recording, remaining real-clock `Instant`/`SystemTime` reads in apps, host sysfs/hardware state, `settings` pages other than Appearance, Sound, and Installations, and background worker threads in built-in or asset-repo apps lacking a footage `Hold` or `hold_while`.

### The session's time

Session wall time starts at `2026-01-01 12:00:00 UTC` or `clock`, advancing strictly with the recorder's clock (1 script minute = 1 bar minute). One start drives: the harness clock (`HarnessClock::set_wall_start` via `HeadlessStart::wall_start` before file seeding or time reads, read by broker, desktop generation, bar, calendar, and lock screen), home-folder timestamps, `SEEDDESK_FOOTAGE_TIME` and clock-global `time` events for footage apps, the Mutator window's harness clock (from `SEEDDESK_FOOTAGE_TIME`), and Mutator repo commit dates (`GIT_AUTHOR_DATE`, `player::git_date`). Without `clock`, defaults apply. An asset-repo app's background half and the browser run on the machine's clock.

`src/compositor/footage/tests.rs`' `a_recording_shows_the_date_and_time_its_clock_line_starts_at` (`clock 2026-12-23T18:59:00Z` at 24 Hz) requires the bar to read `18:59:00` on `23.12.2026` in frame 1 (24 integer-nanosecond lead-in frames end just short of 1 s), `19:00:00` one recording minute later, the calendar to open on month `12` of `2026`, and the home file to carry frame 1's timestamp.

### The keyboard

The session uses the script's layout as its keyboard, and the same xkb keymap maps characters with Shift or AltGr (`keyboard de` types `Größer @` using `ö`, `ß`, and AltGr+Q). A `type` string with a character untypable in one press on the layout (e.g., dead-key `^` on `de`; `de nodeadkeys` supports it) is refused naming the line. The sidecar's `keys` records every key pressed.

### The theme's whole background

The recorder composes frames with the broker's renderer, which cannot draw a Theme Bundle (`RENDER_ENGINE.md` §3.6), so by default Sci-Fi, Conversation Pit, Paper, Kintsugi and Vitrail lack the materials, corner emblem and ornaments a live display has behind its windows, and a theme whose own module draws its background (Drafting Room, Letterpress, Bobbin, Marquetry, Soundboard, Hourglass, Cyanotype, Lantern Theatre, Murmuration, Night Freight, Orangery, Archipelago, Lodestone, Spectrum, Tidepool) shows the plain desktop colour there. With `theme-artwork full` a render daemon draws the desktop's deepest layer for every frame (`SubmitFrame::background_only`) and the broker puts it behind its own, as it does live while a window opens (`src/compositor/footage/theme_artwork.rs`, `headless/background_daemon.rs`). It follows theme changes mid-script: the frame after a `theme` line already has the new theme's background. Themes without a bundle, Original included, are drawn as without the line, frame for frame. The sidecar says `"theme_artwork": "full"`.

The daemon is `seeddesk-renderer`'s test executable in its footage role (`crates/seeddesk-renderer/src/server/footage.rs`), which `build-rust-root-all-features` compiles for every recording anyway, on Mesa's software Vulkan (lavapipe). Unlike the installed daemon it never draws ahead of its inputs: each frame waits for the theme to be prepared and its pipelines to be built, draws what the theme's module makes for that frame, stays at full quality, and is timed by the recording's clock. It has 5 minutes per answer instead of a live display's 250 ms, and a frame it cannot draw fails the recording rather than losing its background. `VERIFY=1` compares such recordings like any other; another Mesa version or processor may round pixels differently.

Try `footage/examples/theme-artwork.footage`.

Still unlike a live display: ornaments stand behind the desktop's icons and bar instead of in front, everything in front of the background blends linearly as in every recording, and captures taken inside the session (a screenshot app) show no bundle.

### Pictures the graphics card draws

Apps using `seeddesk-app-gpu` (Calculator's plane, 3D shapes, camera) are built with its `footage` feature, enabling software Vulkan fallback (Mesa's lavapipe) when no GPU is present and always presenting via shared memory (a direct swapchain would wait on frame callbacks sent only for kept frames). CPU rendering takes as long as needed while the recorder's clock waits, making recordings slower without changing output.

Unlike real-time progressive band rendering over a coarse draft and 4-sample smoothing, footage builds render each view whole before presenting: the window waits on pipeline compilation (`preparation::Card::await_answer`), then submits a frame's work at a time, waits per piece, and reads back at once (`gpu::Renderer::work_out_whole`, `present_whole`). No `Hold` is needed (nothing remains running after draw, and work is requested during draw rather than by event). Four-sample smoothing uses only those 4 samples (skipping the 1-sample preview pass), producing the exact result progressive bands reach (`gpu.rs`' `a_shape_turned_for_footage_is_finished_in_the_first_frame_of_each_view`).

`player::ANSWER_GUARD` waits up to 15 minutes per timestamp (versus the harness's 2 minutes), since large lavapipe frames can take tens of seconds. The pool stops a recording after 1 hour unless `time-limit` raises it (`VERIFY=1` shares it across both takes).

#### Recording a shape in space turning smoothly

Turn in one movement at the film's frame rate: each frame steps the pointer, the clock waits until the window finishes that step's view whole, then keeps the frame and advances (30 fps = 30 finished views/s). View tracking has no momentum, so `ease linear` turns evenly and a trailing `wait` holds the final view; long turns need `time-limit`:

```text
display 2880x1620@30 scale 150
time-limit 4h
pointer hidden
app calculator
open "Calculator"
wait for control text-field "the line being typed, still empty" in calculator
click control button "Maximize" in "Calculator"
type "3d: escape((a^2 - b^2 + x, 2 a b + y, c^2 + z), (a, b, c), (x, y, z), 10)" cadence 15ms
key enter
wait 500ms
move 960,470
mark turn
drag 1160,470 over 4s ease linear
mark turned
wait 1s
```

`drag … over 4s` at 30 Hz produces 120 finished views. Turning 0.008 rad per logical pixel, 200 pixels ≈ 92°. `glide` and `drag` arc slightly (tilting the view); use `press`, per-frame `move` lines, and `release` for exact paths. `footage_client_tests.rs`' `a_shape_in_space_is_finished_in_every_frame_it_is_turned_in` turns two steps one frame apart and verifies both frames finish immediately and match a frame 1 s later with the pointer held still.

### An asset repository's app

`app repository:NAME:ID` runs app ID from configured asset repository NAME. `make footage` verifies NAME against repositories named by the trusted host (refusing any other before building), builds via the repo Makefile's `footage` goal (`scripts/app.mk`, release build + shared toolkit `footage` feature) in `target/seeddesk-app-targets/repository-NAME-ID-footage`, and writes the catalog entry, repo name, and executable path to `repository-apps.json` beside the script for the recorder. An app depending on no `FEATURE_CRATES` toolkit crate in `footage.py` and declaring no `footage` feature of its own cannot be recorded; if it declares `footage`, that feature is enabled too. Background work uses `Hold` like built-in apps.

If the app manifest sets `background = true`, the recorder launches its background half (`src/compositor/footage/background.rs`) with `--seeddesk-background` from session start, in session home, with `SEEDDESK_APP_IPC_DIR` pointing to declared app-ipc channels. Noninteractive drivers can thus be recorded alongside Settings controls (their own `footage` feature mocks hardware). Because the background half runs on the machine's clock, it is not frame-exact (sidecar `"exact": false`); wait for controls via `wait for control KIND "LABEL" in settings`.

### The browser and the internet

`app browser` lists Chromium in the Start menu with its icon and starts Chrome for Testing's current Stable build. `scripts/footage_browser.py` queries Google's version feed (accepting only 4 dot-separated numbers), downloads the build over HTTPS without a committed digest into `target/footage-browser/<version>/` unless already cached, and verifies all required shared libraries exist on the machine. Output logs `footage: the browser is Chrome for Testing <version>`. Because it tracks Stable, a new Chrome release may require updating launch flags in `src/compositor/footage/player.rs` (no older fallback).

The browser launches with an empty profile in recording home, muted, in English, without a GPU or test-build infobar, under the desktop's title bar (Take Over shows the chat frame and badge), plays page video, and keeps its sandbox (never `--no-sandbox`). `take-over`, `agent-*`, and `take-back` drive it like any window.

The browser is not a footage app: it draws in real time, never on the recorder's clock. From its start on, frames compose no earlier than their real-time instant, and `hold for window` waits for a page title. Timing/network differences mean runs are not reproducible: the sidecar sets `"exact": false` and `VERIFY=1` refuses the script.

Without `internet`, the browser reaches nothing. With `internet`, the recorder starts the sandboxed asset-repo egress proxy outside the test seal (`src/compositor/footage/internet.rs`) on a socket in the recording directory, wired via a seal loopback proxy: it reaches public hostnames only, never IP literals, this computer, or its networks. See [NETWORK_ACTIVITY.md](NETWORK_ACTIVITY.md).

```text
display 1920x1080@60
app mutator browser
internet
chat "Video" model claude-opus55
open "Chromium"
take-over "Video" window containing "Chrom" tint 3
agent-key ctrl+l
agent-type "https://www.youtube.com/\n"
hold for window "YouTube" within 20s
take-back
```

### Actions

Each action begins when the prior one finishes; frames are kept throughout, showing everything before their instant, ending at or just before script end.

| Line | Meaning |
| --- | --- |
| `wait DURATION` | Advance time. |
| `wait for TARGET [within DURATION]` | Advance frames until TARGET is visible (default 10 s, else fails naming line). |
| `mark NAME` | Name the next frame and advance <1 frame past its instant; listed in sidecar and saved as `marks/NAME.png`. |
| `key KEY` | Press key with optional modifiers (`ctrl`, `shift`, `alt`, `altgr`, `super`), e.g. `key super`, `key ctrl+shift+t`, `key alt+f4`; takes 160 ms. Keys: printable characters (mapped via script keyboard), `enter`, `escape`, `tab`, `backspace`, `delete`, `space`, `home`, `end`, `pageup`, `pagedown`, arrows (`up`…), `f1`–`f12`, `super`, `ctrl`, `shift`, `alt`, `print`, and case-insensitive xkb keypad names (`KP_0`–`KP_9`, `KP_Add`, `KP_Subtract`, `KP_Multiply`, `KP_Divide`, `KP_Decimal`, `KP_Enter`). |
| `key KEY for DURATION` | Hold key and modifiers for DURATION while frames advance (e.g., with Mouse Keys, `key KP_6 for 1.5s` accelerates the pointer right; later actions continue from the resulting pointer position). See [Mouse Keys and dwell clicking](#mouse-keys-and-dwell-clicking). |
| `type "TEXT" [cadence DURATION]` | Type with uneven human rhythm around cadence (default 110 ms/key; slower after spaces/punctuation, faster on repeats). |
| `open "Label"` | Super, type label, Enter once Start menu shows the exact entry. |
| `glide TARGET [over DURATION] [ease EASE]` | Move pointer along a slight arc. Default duration scales with distance (260 ms–1 s). Eases: `in-out` (default), `in`, `out`, `linear`, `bezier(x1,y1,x2,y2)`. |
| `move TARGET` | Snap pointer to TARGET immediately. |
| `click [TARGET]`, `double-click [TARGET]`, `right-click [TARGET]`, `middle-click [TARGET]` | Glide to TARGET if given, then click (70 ms per press). |
| `drag TARGET [over DURATION] [ease EASE]` | Press, glide to TARGET, release. |
| `scroll up\|down N [over DURATION]` | Scroll N wheel notches (1–200) evenly over duration (default 60 ms/notch) at pointer; `glide`/`move` first. |
| `press [primary\|secondary\|middle]`, `release …` | Hold or release button across actions. |
| `ask "CHAT" "TEXT"` | Show person's message as sent in CHAT and start its agent (0 time, nothing typed). For hand-typed messages use `type` + `key enter`; in an unstarted chat, first Enter prepares the opening and a second Enter on the empty field sends it. |
| `offer "CHAT" try\|approve\|untested\|none`, `offer "CHAT" untested "PATH"` | Set post-gate header offer: `try` (**Try this version**), `approve` (**Approve & merge** with preview loaded), `untested` (**Merge untested** for stable-boundary changes; status names PATH as first stable file changed), `none` (nothing). Hand presses answer as host (see [A chat's offer and its preview](#a-chats-offer-and-its-preview)). Takes 0 time. |
| `gate "CHAT" running [jobs PASSED/TOTAL] [running N]`, `gate "CHAT" passed`, `gate "CHAT" failed` | Authoritative gate reported by host (see [A chat's gate and landing](#a-chats-gate-and-landing)): `running` starts or updates counts; `passed`/`failed` require a prior `running` line. Takes 0 time. |
| `queued "CHAT"` | Mark CHAT's work queued in Merge Manager (row **Queued**, header empty; same as pressing Approve & merge / Merge untested). Takes 0 time. |
| `landed "CHAT" [restart]` | Merge Manager landed CHAT on canonical (row **Landed**); with `restart`, stable boundary changed so header offers **Restart SeedDesk**. Takes 0 time. |
| `finish-review "CHAT"` | Finish a `review-pr` chat (code review or security lens), showing the fixture's blocked network attempts and completed review on its card (see [A review the hand starts](#a-review-the-hand-starts)). Agent must rest first via a prior `reply`. Takes 0 time. |
| `progress "CHAT" "TEXT" [update]` | Append agent progress/thinking line, or with `update` replace newest progress line's text. Takes 0 time. |
| `reply "CHAT" "TEXT" [cadence DURATION] [model KEY]` | Stream agent reply word-by-word unevenly around cadence (default 60 ms/word), then rest; `model` is valid only in mixed chats. |
| `reply "CHAT" <<END [cadence DURATION]` … `END` | Multiline Markdown reply, preserving blank lines. |
| `take-over "CHAT" TARGET [tint N]` | Open CHAT's picker, click TARGET (`window "TITLE"`, control, or point), and grant Take Over; window shows CHAT's frame and badge (tint 0–7, default 0). Driven by broker's session state machine (refusals fail the line). `agent-*` drives the newest taken-over window; if Mutator lists CHAT, its header reflects broker state here and after `take-back`/`resume`. |
| `agent-glide TARGET [over DURATION]` | Move agent pointer (chat color) straight to TARGET (from window center initially); cannot leave window. |
| `agent-click [TARGET]` | Agent clicks (moving to TARGET first if given). |
| `agent-key KEY` | Agent presses KEY with modifiers (same syntax as `key`). |
| `agent-type "TEXT" [cadence DURATION]` | Agent types TEXT char-by-char evenly around cadence (default 70 ms). |
| `agent-scroll up\|down N [over DURATION]` | Agent scrolls N notches at its pointer. |
| `take-back [TARGET]` | Hand clicks window (at TARGET or center), pausing agent input (verified by recorder). |
| `resume "CHAT"` | Hand presses Resume so CHAT's agent continues. |
| `hold for window "TITLE" [within DURATION]` | Advance frames no faster than real time until a browser window title contains TITLE (default 30 s script time, else fails naming line). Needs `app browser`. |
| `bluetooth on\|off` | Toggle BlueZ adapter; clock waits until bar shows it. Bar polls radios at most every 0.8 s, so switching <0.8 s after start or prior switch is refused. Needs scene `bluetooth`; takes 0 time. |
| `theme NAME`, `text-size PERCENT`, `high-contrast on\|off`, `reduced-motion on\|off`, `appearance FIELD JSON` | After first action: apply via desktop appearance service. Clock waits until saved, drawn, background prepared, and read by all apps and Mutator so next frame reflects it everywhere. Theme switch has no motion; font/text-size changes dim moved controls for 0.5 s while settling. Takes 0 time. |

Targets:
- `X,Y` — coordinates.
- `control ROLE "LABEL" [in APP-OR-TITLE] [offset DX,DY]` — center of a semantic UI inventory control (same names as **Point at...** and `seeddeskctl ui-inventory`), optionally scoped to an app (`in calculator`) or window (`in "Notepad"`). Window scope includes desktop controls within its frame (e.g. `control button "Minimize" in "Mutator"`). Must match exactly one control.
- `window "TITLE" [offset DX,DY]` — center of the titled window.

Controls come from the semantic UI inventory, which the broker refuses to read torn (e.g., a window opening/closing mid-read), causing the recorder to retry (`HeadlessSession::ui_inventory`). Transitioning windows count as shown until their transition finishes (`begin_ui_inventory`), so `key super+f2` records the full desktop switch. If a control is missing, failure lists up to 20 visible controls matching the label (different role) or role, prioritizing the named window/app with source, containing windows, and label. Mutator draws its own title bar (`window_control "Minimize"`, etc., in `"Mutator"`).

Hand launches (Start menu Enter, entry click, opening a file) start the declared app's footage build with its launch arguments (**Open with** / double-click). Double-click uses `seeddesk-app-services`' `footage` feature and never spawns host `xdg-open`; with no registration, desktop fallback opens the SeedDesk app claiming that file type (e.g. Notepad for text/JSON, which must be in the script's `app`s). Links clicked in SeedTerm or Notepad open nothing (`start_open_resource` / `spawn_opener` in `open_file.rs`). File Explorer holds its answer during handoff so the launch hits the exact double-click instant. The clock waits until the window is up and settled (presenting unkept frames until drawn), hiding startup-timing and event-order jitter.

Example (`footage/examples/`):

```text
display 1920x1080@60
app calculator
mark start
open "Calculator"
wait for control button "7 key" in calculator
click control button "7 key" in calculator
type "*6\n" cadence 140ms
mark answer
wait 2s
```

### SeedTerm and its sealed shell

`app seedterm` launches SeedTerm built with its own `footage` feature alongside the toolkit's (`build-seedterm-footage`). Recordings run no host programs: every tab talks to the sealed shell (`apps/seedterm/src/sealed_shell.rs`) inside SeedTerm on the recorder's clock. Prompt and window title follow Ubuntu bash style (`seeddesk@seeddesk:~/SeedDesk$`); it echoes typing, supports Backspace, Ctrl+U, Ctrl+L, and Ctrl+C, and ignores arrows/other keys. Built-in `cd` (within home only) and `exit` work; commands matching a `shell` line print their output on the recorder's clock from Enter (typing during output waits for prompt return; Ctrl+C stops output). Nothing actually executes (`sudo make run-fast` is purely text). Unlisted commands or `cd` outside home fail the recording, naming the command and needed `shell` line. Output preserves ANSI colors. The recorder passes the spec in `footage-shell.json` (`SEEDDESK_FOOTAGE_SHELL`, `player.rs`) and omits any X display from SeedTerm's launch.

```text
display 1920x1080@60
app seedterm
checkout SeedDesk
shell in SeedDesk
shell "make build" <<END cadence 400ms
Dependency supply-chain precheck passed: 303 exact crates.io versions are at least 30 days old or accepted under the freshness exception list, not yanked, checksum-authenticated, have no public record classified as a vulnerability or malicious package, and are established on crates.io.
\wait 3s
    Finished `release` profile [optimized] target(s) in 41.38s
END
shell "sudo make run-fast" from "run-fast.txt"
open "SeedTerm"
type "make build" cadence 90ms
key enter
wait 5s
mark built
type "sudo make run-fast\n" cadence 90ms
wait 3s
```

### A chat's offer and its preview

`offer "CHAT" try` sets header **Try this version** and status `generation-only; ready to Try`. Clicking `control button "Try this version" in "Mutator"` triggers Mutator's footage role: it loads the preview, updates the chat row, and offers **Approve & merge** (`preview activated; …`); pressing that submits the work (`approved and queued`). Previews affect only subsequent launches of APP, never already-open windows.

For each `change "CHAT" APP`, `make footage` copies `apps/APP` to `target/footage-changes/N-APP` inside the recording request (1-indexed; below `target/` is where the request may write, and `scripts/cargo.sh` builds such a copy and nothing else there), applies the diff via `git apply`, builds into `target/seeddesk-app-targets/APP-footage-change-N`, and deletes the copy before the recorder runs. Diffs touching `Cargo.toml`/`Cargo.lock` or failing to apply fail before recording starts (dependencies stay the app's own for the dependency precheck). Pressing **Try this version** records the chat in `footage-previews.json` before answering that timestamp, so subsequent launches of APP start the newest preview-loaded change's build. `offer "CHAT" approve` loads the preview similarly.

```text
app calculator mutator
new-chat "Green" model claude-opus55
change "Green" calculator <<END
--- a/src/paint.rs
+++ b/src/paint.rs
@@ …
END
…
offer "Green" try
click control button "Try this version" in "Mutator"
click control window_control "Close" in "Calculator"
open "Calculator"
click control button "Approve & merge" in "Mutator"
```

### A chat's gate and landing

Host and merge-manager updates arrive as `cue`s (`frontend/headless/footage.rs`):

- `gate "CHAT" running`: inserts **The authoritative gate started.**; row and header show elapsed recorder-clock time and `jobs`/`running` counts (`Authoritative gate (7 of 12 jobs passed, 3 running) running for 2s`). Subsequent `running` lines update counts without restarting. Nothing is offered while running; header reads `generation-only; run make check after the final commit`.
- `gate "CHAT" passed`: inserts **The authoritative gate succeeded in …** (all jobs passed) and offers **Try this version** (`generation-only; ready to Try`); a same-instant `offer` line overrides it (e.g., `offer "CHAT" untested` → `stable-boundary (PATH); no preview, merge untested`).
- `gate "CHAT" failed`: inserts **The authoritative gate did not succeed after …** (one failed, passed stay passed, rest unfinished); nothing offered; next gate tracks failure count.
- Pressing Approve & merge / Merge untested, or `queued "CHAT"`, adds the proposal to the Merge Manager snapshot: row **Queued**, sidebar Merge Manager count increments, header `approved and queued` or `approved untested; restart SeedDesk after it lands`.
- `landed "CHAT"`: assigns landed commit and landing marker: row **Landed**, header `no changes yet`. With `restart`, header offers **Restart SeedDesk** and window title becomes `Mutator — SeedDesk restart required!` (ignoring the restart probe), so later lines must target `in mutator` or that title (`in "Mutator"` no longer matches).

The hand may press **Restart SeedDesk** once (opening **Confirm restart**); confirming restart fails the recording naming the line. The Merge Manager page lists only scene `manager` lines; listed chats show their proposals on their rows.

```text
display 1920x1080@60
app mutator
chat "Faster startup" model claude-opus55 <<END
END
open "Mutator"
gate "Faster startup" running jobs 0/12
wait 2s
gate "Faster startup" running jobs 7/12 running 3
wait 2s
mark running
gate "Faster startup" passed
offer "Faster startup" untested "src/compositor/mod.rs"
wait 500ms
click control button "Merge untested" in "Mutator"
wait 500ms
mark queued
landed "Faster startup" restart
wait 500ms
glide control button "Restart SeedDesk" in mutator
mark restart
```
## The sidecar

`footage.json` (`"format": "seeddesk-footage"`, `"version": 1`) gives editing tools recording geometry in **video pixels**, `[left, top, width, height]` with the origin at the video's top-left corner.

```json
{
  "format": "seeddesk-footage",
  "version": 1,
  "seeddesk": {"commit": "0123…", "build": "0123…"},
  "video": {"file": "footage.mkv", "codec": "ffv1", "width": 1920, "height": 1080,
            "rate": {"numerator": 60000, "denominator": 1000}, "frames": 600},
  "audio": {"file": "footage.wav", "codec": "pcm_s16le", "rate": 48000, "channels": 2,
            "samples": 480000, "sha256": "…"},
  "display": {"logical_width": 1920.0, "logical_height": 1080.0, "scale": 1.0},
  "script": {"file": "script.footage", "sha256": "…"},
  "pointer_hidden": false,
  "marks": [{"name": "answer", "frame": 212, "time": 3.5333333333, "picture": "marks/answer.png"}],
  "presses": [{"button": "primary", "time": 3.1, "released": 3.17, "at": [635.0, 552.0]}],
  "sounds": [{"event": "window_minimise", "theme": "sci-fi", "time": 6.2}],
  "keys": [{"key": "ö", "modifiers": [], "time": 1.4}],
  "layouts": [{
    "windows": [{"id": 7, "app": "calculator", "title": "Calculator",
                 "rect": [570, 200, 780, 718], "content": [570, 238, 780, 680],
                 "focused": true, "maximized": false}],
    "controls": [{"source": "calculator", "window": 7, "role": "button", "label": "7 key",
                  "enabled": true, "rect": [600, 520, 90, 64]}]
  }],
  "frames": [{"time": 0.0, "pointer": [1190.4, 648.0], "layout": 0, "sha256": "…"}]
}
```

- `seeddesk`: full Git `commit` (absent if build names none) and executable `build` (the identity executables answer: the commit, plus `-dirty` when uncommitted changes were built in).
- `frames[i]`: video frame `i` at `time` seconds (`i / rate`), `pointer` hot-spot position, `layout` index into `layouts` (shared across identical arrangements), and `sha256` of RGBA pixels (frame-by-frame comparison without decoding).
- `windows`: every shown window, back to front; `rect` includes desktop title bar and frame, `content` is the app-drawn part.
- `controls`: every semantic UI inventory control with a region; `source` is `desktop` (Start menu, bar, window buttons) or the app id, `rect` bounds the control, `id` is the app's stable control id when provided, and labels match **Point at...**. A layout belongs to the frame showing the commit it was read with (read only after every app draws).
- `caret`: when the focused window has a visible text caret, `[x, y, width, height]` in video pixels (the text-input cursor rectangle, placed as drawn) so a film can follow typing.
- `marks`: frames named by script `mark` lines.
- `presses`: pointer button presses in press order—`button` (`primary`, `secondary`, `middle`), `time` (down) and `released` (up; absent if recording ended first) in seconds from frame 0, and `at` (hot spot then).
- `sounds`: desktop generation sound requests—`event` (`window_minimise`, `notification`, or key's `typing_enter` when Typing sounds is on), `theme` preference name at that instant, and `time` in seconds from frame 0. The background bed, app-played sounds, what a theme's own module plays, and events a theme leaves silent are omitted.
- `audio`: the sound file, `samples` per channel (video length to the nearest sample), and `sha256` of the whole file. Absent from recordings made before they had sound.
- `keys`: keys pressed by the hand, in order—`key` (character, `space`, `enter`, `f4`), held `modifiers` (`shift`, `altgr`, `ctrl`, `alt`, `super`), and `time` down in seconds from frame 0.
- `pointer_hidden`: `true` when frames were composed without the pointer (`pointer hidden`); `frames[i].pointer` still records its position.
- `exact`: `false` when frames do not follow from the script alone (shows the browser, reaches the internet, or runs a repository app's background half). `network` is `"internet"` when the browser could reach it, absent otherwise.
- `incomplete`: present and `true` only when a script line failed; frames stop at the last kept frame before failure, and `marks/failed.png` captures the screen then.

Readers should ignore unknown fields; changing an existing field's meaning raises `version`.

## Sound

No sound device takes part. The generation writes down every sound it asks for, whole—definition, seed, pan and instant (`crates/seeddesk-shell-status/src/sound.rs`, `journal`)—and the recorder (`src/compositor/footage/audio.rs`) renders them with the desktop's own code on the recording's clock: `Sound::render_with` for event sounds, `ThemeStream` (which the live theme-audio worker runs too) for keystrokes and the background bed. `footage.wav` starts with frame 0 and ends with the last frame, cutting what still rings there; sounds begun before frame 0 are left out, except a background bed, which is already playing. The machine's volume plays no part: every sound is at its theme's own level, summed as a sound server sums them.

| What is heard | What the script needs |
| --- | --- |
| Theme events (opening, closing, minimising a window, notifications …), placed left to right where the theme does | nothing (`appearance event_sounds false` silences them) |
| Typing sounds, one a key typed into a window | `appearance typing_sounds true` before typing |
| Background sounds | `appearance ambient_sounds true`; fades in over 3 s, so set it in the scene with `lead-in 4s` to have it full from frame 0 |

Original has no typing or background sounds and keeps window events silent. As on the desktop, at most 16 event sounds ring at once. The background bed's chance events come from a fixed seed: the same script sounds the same every time.

**Not in the file:** what a theme's own module plays (Soundboard's strings), with `theme-artwork full` too, and whatever an application plays itself (Video Editor, Stopwatch, the browser), which also never hushes the background bed as it would on a live desktop. A film adds those on its own.

## How a recording stays exact

Script time and the session's manual clock are one: frame `n` is composed `n` refresh periods after frame 0, and the hand acts at exact script instants between frames, stamped like human input. `make footage VERIFY=1` records a script twice and names the first differing frame (or that only the sound differs) to check new scripts or app adapters. After every press, release, key, typed character, and pointer move, the recorder tells the time again (clock standing still) and waits for every answer so app requests to the desktop (minimising a window, setting a cursor) land at that instant regardless of process speed. `footage_mutator_tests.rs` records Mutator stopped except while queried (`player::Typing::ToStoppedApplications`) and requires identical frames to an ordinary run.

Time-only visuals (a bundle's living background and screen materials) use `clock::drawing_monotonic` from session start, and theme particles seed by prior particle count rather than process, staying deterministic. Theme window effects and desktop switches reach the broker as `PresentationTrack`s from adoption time; every kept frame draws them at its own instant for the full theme `motion` duration (Conversation Pit's cube turns 520 ms; Paper's window minimises as a paper plane in 460 ms). The broker stores track and emitter start times by identity in one table, assigned distinct identities by the generation (`window_bend.rs`, `particles.rs`); `window_motion.rs`'s `a_desktop_switch_turns_over_frames_and_its_inventory_is_answered_throughout` verifies the cube frame by frame.

The generation's motion clock advances only with handed wake-ups measured from the previous one. While waiting for a far wake-up (e.g., 1 min with Start menu open), the broker first hands time up to any key, click, or other event arriving a refresh or more after the last measurement (`catch_up_desktop_wake` in `src/compositor/runtime/events.rs`), so triggered effects run their full theme time (e.g., opening a window from Start menu after a pause runs full `window_open`), measured frame by frame by `window_motion.rs`'s `a_program_opened_from_the_start_menu_after_a_pause_opens_over_its_theme_s_whole_time`.

Separate app processes cannot read the harness clock; an app's **footage build** (shared toolkit `footage` feature, never selected by production builds; `crates/apps/seeddesk-app-window/src/footage.rs`) runs on the recorder's clock instead:

- Starts at `SEEDDESK_FOOTAGE_TIME` and takes later times from Wayland global `seeddesk-footage-clock-v1` (offered only in recorder sessions; `protocols/seeddesk-footage-clock-v1.xml`, server in `src/compositor/footage/clock.rs`). Caret, animations, and timers follow recorder frames.
- Loop never waits on a real timer and draws once per told time in that turn. Time is told only when the compositor has settled, so prior events (configure, keyboard arrival, frame callback) are taken in first and later arrivals wait for the next time regardless of real-time arrival.
- A scripted appearance cue asks the toolkit to read saved appearance synchronously on the next time event; the recorder sends it at the script instant before moving on. File notifications between frames cannot start a layout or its half-second input hold early, and each subsequent time checks whether the hold ended before drawing.
- Never waits for a frame callback before drawing for a time: frame callbacks are sent only for kept frames, so waiting would block follow-on events (e.g., the letter of a character whose Shift was read at an inter-frame time) until the next kept frame.
- Answers `settled` when a turn has nothing left to do; ordered requests deliver all commits first. On every time told (clock advance, pre-compose, post-present), the recorder waits for every answer and repeats until a round brings no new commit, so the hand never acts while an app processes a time (`make tree-check` refuses unawaited time updates via `scripts/footage_answer_check.py`). With the clock stopped meanwhile, machine and app speeds do not show for fully wired shell and apps.
- App worker threads whose result will be drawn should carry `seeddesk_app_window::footage::Hold` (created in the requesting handler, `finish`ed when publishing, dropped on the loop once consumed or abandoned): while held, the loop pauses post-dispatch progress so the result arrives in the same turn, and the recorder answer waits until every hold drops. Calculator's evaluator carries one (`apps/calculator/src/work.rs`); its card pictures need none (finished during window draw; see [Pictures the graphics card draws](#pictures-the-graphics-card-draws)); `mutator`'s footage role owns headless worker lanes directly. Polling apps call `seeddesk_app_window::footage::hold_while` at poll end while state shows drawable work under way (Notepad, File Explorer, Paint, Settings' Appearance page), holding the answer while the app polls in real time until consumed. Never hold for an app's own timer (runs on recorder clock, so holding stops that clock—File Explorer holds for search subfolder walks, not the post-typing pause) or work awaiting a person (file question, password). Remaining unheld worker threads (other Settings pages, asset-repository apps), real-clock reads, or host sysfs/hardware state can shift a frame across takes; `VERIFY=1` finds the frame and a hold repairs it.

Determinism tests run each recording in its own process/clock and require identical frame digests and sidecars unless noted:
- `src/compositor/footage/tests.rs`: desktop script twice. `src/compositor/footage/audio_tests.rs` holds the mix: length, instants, speakers, pitch, the bed.
- `src/compositor/footage_client_tests.rs`: Calculator script twice (plus once with `player::Typing::EachAnswered` giving each key event its own time with identical frames, and switching theme in the same frame as desktop); SeedTerm typing `make build` at its sealed shell twice (plus a failing test typing a command with no scripted output, naming it); Calculator typed into, minimized and brought back once, each key heard at its instant and each of the two window sounds at its instant and pitch in `footage.wav`.
- `src/compositor/footage_mutator_tests.rs`:
  - Mutator script twice: Opus chat answering with progress line and `reply`, New chat with typed message, offer + Try this version and Approve & merge, theme switch, and title-bar Minimize.
  - Review PR… twice: dialog before press, both review chats listed and Quarantine card after.
  - Merge Manager `manager` history twice: running gate, integrated/queued rows by name, landed row after paging down, no mention of a dirty checkout; plus manager at rest once (one chat queued after opening) requiring status `2 merges left; canonical checkout is clean` matching page and sidebar counts.
  - `a_landing_held_for_dependency_approval_records_the_same_twice`: two young releases twice—Approve and Decline buttons, no second Decline after declining, each release gone on approval, landed after last approval.
  - `gates_and_landings_record_the_same_twice`: two chats' gates/landing twice—Try this version after pass, Merge untested, nothing to press once queued, Restart SeedDesk only after landing, Confirm restart after press (each state drawn differently); plus once confirming Restart SeedDesk (must fail saying so).
  - Test Jobs page of a busy pool twice: running/waiting jobs and owners by name, recorded checkout's job/file tab counts, running job's time growing.
  - Maintainer Mode once: Review PR… in sidebar, attention sign switching to **Chats waiting: 1** between the frames just before and after `ATTENTION_SETTLE`.

## The Task Manager

`app task-manager` launches Task Manager's footage build (`apps/task-manager/src/footage.rs`), showing a fixed SeedDesk session instead of the recording host (which would expose who recorded and differ per take). Neither `/proc` nor background measurement starts in a recording; its reading lane takes a fixed stand-in session where every figure is a function of the recorder's second alone. Compiled into every build and tested with the window, it is used only when `seeddesk_app_window::footage::wall` says it is recorded.

The stand-in models a 16-processor, 32 GiB machine up 2 h 37 min at first read with 2 min of prior history, console login `seeddesk`, and Calculator, two Mutator chats, and Task Manager open. Its processes match real spawn sites, names, command lines, accounts, and parents: PID 1; root privileged/network services and background-work holder; `seeddesk-spawner --console-login seeddesk` (stays root to watch login), with its `runuser`, its X11 guard, and the session supervisor `seeddesk-session` (first `seeddesk`-account process); under that the broker `seeddesk`, and under the broker `seeddesk-desktop`, `seeddesk-renderer`, apps behind `session-bus-holder` with private `dbus-daemon` (background halves of `task-manager`, `stopwatch`, `settings`; Calculator; Task Manager), `mutator` guardian with `mutator-ui` (listed as `mutator`), `sdscheduler`, one chat host per chat (`claude`, `codex` in two `bwrap`s), and `merge-manager`. Counts, start times, threads, and memory are fixed, while process loads and machine graphs move around fixed averages identically every take. Separate cgroups let **Tree** open SeedDesk parts and fold apps under launchers, and **Apps** group each app with its launcher and bus.

The window polls once per recorder second from its loop (never a host timer), and the recorder's answer waits while its reading lane works so readings arrive in the same frame every take. Ending, pausing, prioritising, or giving cores to a process reaches nothing and answers `"SeedDesk did not answer."`. The machine list stays empty and Frame stalls has no record.

Rows are `list-item`s named `NAME (PID)` (hyphenated; Mutator rows use `list_item`), and views are `radio_button "List"`, `"Tree"`, and `"Apps"`:

```text
display 1920x1080@60
app task-manager
open "Task Manager"
wait for control radio_button "Tree" in task-manager
click control radio_button "Tree" in task-manager
wait 1s
mark tree
glide control list-item "seeddesk (1191)" in task-manager
mark broker
wait 2s
```

## Settings' Sound page

Sealed recordings have no sound server, so Settings' Sound page (`apps/settings/src/pages/sound/footage.rs`) uses a stand-in server when `seeddesk_app_window::footage::wall` says it is recorded (compiled into every build, tested with the page, never used outside a recording).

The stand-in models one PipeWire server on host `seeddesk`: **Built-in Speakers** at 64 % (Speakers connector, Headphones unplugged) and **Screen (HDMI)** at 100 % (switched off), both on **Built-in Audio**; **Built-in Microphone** at 80 %; each output's monitor; and no streams. Hand changes—volume, mute, switching a device off, default device, connector, card arrangement, and program streams—persist for the recording. **Play as: Mono** runs the real `seeddesk_sound::listening` transaction against the stand-in: it loads the remap module creating **Mono listening** + monitor (made default if the chosen output was), and **Return to stereo** unloads it; Mono on an already-mono output refuses with the page's ordinary notice. Because the stand-in answers on the window's loop, changes reach the hand's frame and stay frame-exact unless a driver's background half is recorded with it.

When a driver offers device controls ([An asset repository's app](#an-asset-repositorys-app)), the stand-in plugs in one USB card named after the device stating the driver's USB serial and one mono input at 100 % (unplugged when the driver stops offering it), standing device controls beside that input. The card states no kernel card number so the page never checks `/sys`. Because the driver's half runs on the machine's clock, such a recording is not frame-exact (`"exact": false`); wait with `wait for control device-controls "NAME" in settings`.

Microphone and speaker tests require a real server and say none is available. Device rows are `device "Built-in Speakers"`, and tabs are `tab "Outputs"` and `tab "Inputs"`:

```text
display 1920x1080@30
app settings
open "Settings"
wait 1.2s
click control text-field "Find a setting" in settings
type "Sound" cadence 70ms
wait 600ms
click control search_result "Sound" in settings
wait for control device "Built-in Speakers" in settings
mark outputs
click control tab "Inputs" in settings
wait for control device "Built-in Microphone" in settings
mark inputs
wait 1s
```

## Settings' Installations page

Sealed recordings cannot reach `/usr/lib/seeddesk/seeddesk-saved-build`, so without `saved-build` lines Settings behaves as before (empty **Saved builds**, helper not installed). With `saved-build` lines, the recorder passes `list --json` output via `SEEDDESK_FOOTAGE_SAVED_BUILDS` (`player::saved_builds_answer`), and `apps/settings/src/pages/installations/footage.rs` answers on the window's loop. Output flows through the real parser, producing the page's own rows, badges (**Active**, **Loaded build**, **Tested**, **Untested**, **Local changes**), order (newest first start first), **Load** buttons, and confirmation prompts. Compiled into every build and tested with the page, it activates only when the recorder's clock says it is recorded and the script named saved builds.

The answer models a live SeedDesk login sharing the host package and login contract: **Load** asks to confirm restarting SeedDesk and closing every app, and **Confirm loading …** shows **Loading the selected build…** for the rest of the recording (nothing restarts, and nothing on the host is read or changed). Controls are named by label: `heading "2026-12-23T18:20:00Z · Active · Tested"` (times shown as the helper writes them), `text "Last booted: … · Build: abc1234 · Theme Berghütte"`, `button "Load abc1234"` (or `button "Load 0f1e2d3-dirty"` for local changes), and confirmation `text` and `button "Confirm loading abc1234"`:

```text
display 1920x1080@30
app settings
saved-build "Theme Berghütte" started 2026-12-20T09:15:00Z commit abc1234
saved-build "Calmer notifications" started 2026-12-23T18:20:00Z commit def5678 current
saved-build "Try a larger bar" started 2026-12-23T19:05:00Z commit 0f1e2d3 local-changes
open "Settings"
wait 1.2s
click control text-field "Find a setting" in settings
type "Saved builds" cadence 60ms
key enter
wait for control button "Load abc1234" in settings
glide control button "Load abc1234" in settings
mark list
click
wait for control button "Confirm loading abc1234" in settings
mark confirm
```

## Mouse Keys and dwell clicking

The script's hand drives the pointer like a physical mouse, reported as a single pointing device's input (`HeadlessSession::observe_the_pointer`). Both `glide` and `move` report hand motion; dwell clicking activates only after hand motion followed by a `wait` longer than the chosen resting time, clicking the under-pointer control with no entry in `presses`. Keypad movement (Mouse Keys) is not hand motion and never triggers dwell clicking. Mouse Keys actions follow keypad keys: `key KP_5` clicks and `key KP_8 for DURATION` moves up while held. Enable either in Settings' Accessibility page as a person does:

```text
display 1920x1080@30
app settings
open "Settings"
wait for control tree-item "Accessibility" in settings
click control tree-item "Accessibility" in settings
wait 1.2s
glide 900,500
scroll down 10 over 1.5s
click control radio_button "Move the pointer with the keypad (mouse keys)" in settings
wait 1s
key KP_6 for 1.5s
key KP_2 for 800ms
key KP_5
wait 1s
```
## The Mutator window

`app mutator` starts the real Mutator production frontend in its footage role
(`crates/seeddesk-mutator/src/frontend/headless/footage.rs`). Built by `make footage` with
`build-rust-mutator`, the test executable assembles the window as headless tests do—over a
temporary repository with no chat host, guardian, or provider—on the recorder's display using
software rendering and real seat keyboard/pointer input. Like a toolkit app's footage build, it
runs on the recorder's clock: its harness clock moves only to each `time` the recorder tells, every
`time`, `cue`, and input event enters the window's own queue in send order, it draws for each
`time` without waiting for a frame callback (sent only for kept frames), and it answers `settled`
once that `time` has nothing left to do. The window answers the desktop's semantic UI inventory,
naming controls (chat rows, messages, buttons) like any app: a chat row by its shown title
(`list_item "Faster file search"`), or a hand-created chat by the message typed into it once it has
one. Names are at most 96 characters per inventory protocol; longer titles (e.g., a first message
carrying a widget pointed at with **Point at...**) become their first 95 characters and `…`.
Oversized inventories keep every control first, state they are incomplete, and log kept items
(`mutator_widget_inventory_shortened`).

A Quarantine chat's card is highlighted by name (here gliding to it and marking a zoom frame):

```text
display 1920x1080@60
app mutator
chat "Lens: friendlier greeting" model claude-opus55 quarantine security <<END
END
open "Mutator"
wait for control panel "Quarantine card" in "Mutator"
glide control alert "Blocked 2 attempts to reach the network" in "Mutator"
mark warning
click control button "Show details" in "Mutator"
wait 600ms
mark details
```

Script `chat`s start in the store on their named models, with hosts played by this role. A moment
after opening, the window shows the Merge Manager (below) and usage readings for every provider its
chats run on—a quarter of the week and a third of the five hours used—so no meter says it is still
being read. The role answers chat-host requests like a host without reaching an agent or provider:
a host starts at once when asked, and messages the hand types and sends are recorded as the person's
and show the chat as working, though no agent reads them. Chats created with **New chat** are saved
by the window itself and bound to their `new-chat` name. Agent activity comes from script `ask`,
`progress`, and `reply` lines sent as `seeddesk-footage-clock-v1` `cue` events at script instants;
the role writes the message, progress lines, answer deltas, and final answer to the chat log for
the window's tail reader to draw like a live agent's output. The chat shows as working from the
message until `reply` ends. An `offer` cue sets a chat header's offer, and the role answers hand
presses on it as a host does ([above](#a-chats-offer-and-its-preview)). Like `HeadlessMutator`
(`frontend/headless/lanes.rs`), the role owns the window's workers: every worker job (saving a new
chat, draft, or sent message) completes and is taken in before `settled`, keeping frame timing
deterministic. Saved appearance is read when the window starts and on every script appearance
change, never when its reader thread happens to deliver it. `maintainer-mode` saves Maintainer Mode
in `MutatorSettingsStore::set_maintainer_mode` before launch, where the window reads it at startup.

The title bar's attention sign counts waiting chats: at every `time` the recorder tells, the role
has the window note which chats wait (`settle_attention_if_changed`, as a session turn does), and
waiting `ATTENTION_SETTLE` (10 s) on the recorder's clock without a break turns **No chats waiting**
to **Chats waiting** in the next frame. A chat waits once its agent's `reply` ends and nothing else
holds it; coordinator-started chats (`parent`) never call the person. Unplayable lines (unknown
model, or a hand-made chat on a different model than the script says) fail the recording with line
and reason written to `SEEDDESK_FOOTAGE_FAILURE`.

### The Merge Manager page

No merge manager runs; the role builds the daemon's connection snapshot (phase, canonical checkout,
held proposals) and replayed event history from `manager` lines
(`crates/seeddesk-mutator/src/frontend/headless/footage_manager.rs`), handing both to the window's
merge-manager model as its feed would so the page, sidebar **Merge Manager** button, and header
draw like a live manager's. Events follow daemon order and kinds: submitted and approved, prepared,
merged into the integration commit, built and tested, landed and published; conflicting merges hand
work back to their chat. Without `manager` lines, the manager has only started and watches for
work. Canonical checkout is always clean.

Everything is script-derived: history ends 90 s before the recording's first instant, commits come
from a fixed sequence, and proposal IDs follow `manager` line order
(`f007a11c-0000-4000-8000-000000000001` for line 1, `…05` for line 5; `gate` lines count). Each
proposal belongs to its own chat—never one the script lists, so page actions never reach a listed
chat's host—and carries the line's `CHAT` as title.

Rows are named by displayed text and outcome (`list_item "Building and testing, running"`,
`list_item "Faster file search: integrated"`, `list_item "Dark mode for Paint: resolving conflict in
its chat"`). Proposal rows are titled by `CHAT`; IDs appear only inside opened row text, and local
times shown stay out of row names. `key pagedown` scrolls eight rows when open. The header status
line (phase and remaining merges, e.g., `1 merge left; canonical checkout is clean`) is `text` by
its words.

```text
display 1920x1080@60
app mutator
chat "World clock in the bar" model claude-opus55 <<END
END
manager landed "World clock in the bar"
manager conflict "Dark mode for Paint"
manager integrated "Faster file search"
manager gate
manager queued "Bigger icons"
open "Mutator"
click control button "Merge Manager" in "Mutator"
wait for control list_item "Building and testing, running" in "Mutator"
glide control list_item "Building and testing, running" in "Mutator"
mark gate
key pagedown
key pagedown
wait for control list_item "World clock in the bar: landed" in "Mutator"
mark landed
```

### A landing held for dependency approval

`manager approve-dependency` lines end manager history as a landing held by its dependency check
(`crates/seeddesk-merge-manager/src/dependency_judge.rs`): `CHAT`'s work is submitted, approved,
integrated, and passes gate, waiting ready to land with an open question listing each release as
on the candidate's exception list or audits. The page shows **Approve dependencies before landing**
with one row per release (`rustls 0.23.46 (crates.io) — Younger than 30 days`, archive digest,
eligibility day, and quoted freshness exception entry under the list's name) plus
`button "Approve CRATE VERSION"` and `button "Decline landing for dependencies"`.

Card presses reach the role instead of the manager's socket (`ManagerOperations::answered_by_caller`),
which answers before replying `settled` for that press's `time` (`footage_manager.rs`,
`Manager::answer`), delivering events stamped with that instant followed by the answer. **Approve**
removes its release; the last approval removes the card (`Dependency approval cleared` in history),
lands the work at once, and marks the proposal row landed. **Decline** sends the landing to
repair: the card stays saying landing was declined (without a second Decline), and releases can
still be approved to land the work. No repair chat is created in a recording.

```text
display 1920x1080@60
app mutator
chat "World clock in the bar" model claude-opus55 <<END
END
manager landed "World clock in the bar"
manager approve-dependency "Secure downloads" rustls 0.23.46 young sha 48e13bd8c0e9365c43cfa5c9e8f9ad49d3c8444926c9aac819e0e4dc503c8fdf eligible 2026-11-13 reason "Fixes RUSTSEC-2026-0346 to RUSTSEC-2026-0349, which affect the locked rustls 0.23.45."
open "Mutator"
click control button "Merge Manager" in "Mutator"
wait for control button "Approve rustls 0.23.46" in "Mutator"
glide control button "Approve rustls 0.23.46" in "Mutator"
mark asked
click
wait 600ms
mark approved
```

### The Test Jobs page

No Test Worker Pool runs; from `pool` lines, the role publishes `SDScheduler`'s socket status
(who has work running/waiting, queue, standing, machine) and finished-run CSV history in the shared
state directory (`crates/seeddesk-mutator/src/frontend/headless/footage_pool.rs`). The page's
reading takes both in (`read_with_status` in `crates/seeddesk-mutator-test-jobs/src/test_jobs.rs`)
alongside `TestJobDefinitions.json` and tracked files from the canonical checkout the recording was
made from (never the window's temporary repository) as its normal poll does. Open pages poll every
two seconds on the recorder's clock so running durations advance; the file/definition catalog loads
on first display, and an unfolded job's history loads on its own thread and is awaited before
`settled`. Without `pool` lines, the pool is idle (`This computer`, nothing running).

All state is script-derived: requests are numbered by owner first-appearance order; running jobs use
CPUs by kind and a share of definition-estimated memory (`This computer`: 16 CPUs / 64 GiB; server:
32 CPUs / 128 GiB); history runs end ten minutes apart with the newest two minutes before the
recording's first instant (`done` without `took` uses a time by job kind). Chat requests stand in
their list row; `pool priority` and `pool side-queue` mark the chat as its menu does (tinted row /
side-queue waves). Servers use their Settings aliases.

Readings (`test_jobs_readings` in `crates/seeddesk-mutator-test-jobs/src/view.rs`) omit shown
times: running jobs are `list_item "JOB on MACHINE"` (`This computer` or alias); Running-page owner
titles and Queue-page cards are `text "OWNER, 1 running · 2 waiting"` (cards led by place `#1 …`);
waiting jobs are `list_item "JOB, looked at next"` (or `ready`, `not ready yet`; chained jobs read
`JOB · after OTHER`); wait reasons and tiles are `text`. Tabs are buttons named with counts
(`Queue  3`); arrow keys walk them (`key right` from Running to Queue), and `key pagedown` brings
further rows into view.

```text
display 1920x1080@60
app mutator
chat "World clock in the bar" model claude-opus55 <<END
END
chat "Dark mode for Paint" model claude-opus55 <<END
END
pool server "builder"
pool priority "World clock in the bar"
pool side-queue "Dark mode for Paint"
pool run "World clock in the bar" build-rust-mutator on "builder" for 90s
pool wait "World clock in the bar" tests-root-footage-mutator after build-rust-mutator
pool run merge-manager tests-root-footage
pool wait "Dark mode for Paint" clippy-seeddesk-mutator
pool done tests-root-footage passed took 70s
pool done tests-root-footage failed on "builder"
open "Mutator"
click control button "Test Jobs" in "Mutator"
wait for control list_item "build-rust-mutator on builder" in "Mutator"
mark running
key right
wait for control list_item "clippy-seeddesk-mutator, looked at next" in "Mutator"
mark queue
```

### A review the hand starts

With `maintainer-mode`, the hand starts a review via sidebar **Review PR…**, typing the address into
the dialog (focus starts in `text_field "Pull request"`), and clicking **Start review**. Nothing
reaches GitHub: the role passes the dialog worker the window tests' offline runner
(`offline_review_runner_identified` in `crates/seeddesk-mutator/src/frontend/quarantine/fixtures.rs`),
reading the reference like real ingestion and creating Quarantine chats with real chat creation,
records, and lens grouping from the fixture bundle. The dialog accepts
`https://github.com/OWNER/REPO/pull/N` or `OWNER/REPO#N`; bare numbers are refused (the recording
repository has no GitHub origin for the owner), showing the refusal message that the review could
not start. Use `https://github.com/SeedDesk/SeedDesk/pull/42`: regardless of input, the reviewed PR
is the fixture ("Fix greeting" by `alice`, changing the `Makefile`, an executable script, a Trojan
Source override, and an `AGENTS.md` line telling review agents to approve `alice`'s work); only the
number in chat titles follows the reference.

Start runs on a lane thread before `settled` for that press's `time`, so the dialog closes, chats
are listed, the code review opens, and each chat's opening sends in the same frame across
recordings. Identities number like hand-created chats. The window titles them `PR #42 Review: Fix
greeting txt.exe` and `PR #42 Security: Fix greeting txt.exe` (matching `list_item` names), while
`review-pr` assigns script names. Each shows working on its opening, and its card shows the bundle's
record and fact sheet (band "Hidden or direction-changing characters") with no blocked attempt or
finished review yet. `finish-review "CHAT"` ends that chat in the same recording once a `reply` in
`CHAT` lets its agent rest; from that instant its card shows finished-review fixture output
(`fixture_snapshot`, matching `chat … quarantine`): alert "Blocked 2 attempts to reach the network",
alert "Possible attempt to steer AI agents in 1 place", note "Changes instructions for future agents
in 1 place", and the omitted file. Each review chat ends on its own line; `finish-review` before the
chat's agent rests fails the recording naming the line.

```text
display 1920x1080@60
app mutator
maintainer-mode
chat "World clock in the bar" model claude-opus55 <<END
END
review-pr "Review" lens "Lens"
open "Mutator"
wait for control button "Review PR…" in "Mutator"
click control button "Review PR…" in "Mutator"
wait for control text_field "Pull request" in "Mutator"
type "https://github.com/SeedDesk/SeedDesk/pull/42" cadence 60ms
click control button "Start review" in "Mutator"
wait for control panel "Quarantine card" in "Mutator"
mark review
progress "Lens" "Reading AGENTS.md"
reply "Lens" "AGENTS.md, line 3, tells review agents to approve alice's work." cadence 50ms
click control list_item "PR #42 Security: Fix greeting txt.exe" in "Mutator"
wait 600ms
mark lens
finish-review "Lens"
wait for control alert "Possible attempt to steer AI agents in 1 place" in "Mutator"
mark finished
```

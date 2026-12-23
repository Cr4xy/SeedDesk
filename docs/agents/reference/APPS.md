# Repository-native SeedDesk apps

Each immediate directory below `apps/` is an independently built app: its `Makefile` owns build and tests, while SeedDesk validates its manifest and runs its declared Test Jobs. The release executable is the independently replaceable launch target, accompanied by a small metadata/icon catalogue; apps are not installed into `/usr` or a package database.

Activation updates Start search, **SeedDesk** (built-ins and repository apps), **My Apps** (repository apps separately), and future launches. Running instances keep their executable until exit.

Apps also work at an asset repository's top level; [ASSET_REPOSITORIES.md](ASSET_REPOSITORIES.md) defines that layout and `asset_repository.py move-out`. Repository apps may name only SeedDesk jobs listed in root `TestJobDefinitions.json`'s `app_facing_jobs`.

Read the app-specific manual before changing an app:
- File Explorer (shared browser and chooser): [APP_FILE_EXPLORER.md](APP_FILE_EXPLORER.md)
- Hardware Inspector (drawing measurements): [APP_HARDWARE_INSPECTOR_PERFORMANCE.md](APP_HARDWARE_INSPECTOR_PERFORMANCE.md)
- Notepad (owner windows and captured comparisons): [APP_NOTEPAD.md](APP_NOTEPAD.md)
- Paint: [APP_PAINT_QR_HANDOFF.md](APP_PAINT_QR_HANDOFF.md) (QR reading) and [APP_PAINT_QR_PROVIDER_REVIEW.md](APP_PAINT_QR_PROVIDER_REVIEW.md) (provider review)
- Settings: [APP_SETTINGS.md](APP_SETTINGS.md), [APP_SETTINGS_BLUETOOTH.md](APP_SETTINGS_BLUETOOTH.md) (Bluetooth pairing), and [APP_SETTINGS_CHARACTERS.md](APP_SETTINGS_CHARACTERS.md) (character reference)
- Text from Picture (OCR hardening and large pictures): [APP_TEXT_FROM_PICTURE_HARDENING.md](APP_TEXT_FROM_PICTURE_HARDENING.md)

## Required files

```text
apps/focus-timer/
├── seeddesk-app.toml
├── Makefile                    # includes SeedDesk's scripts/app.mk
├── TestJobDefinitions.json      # standard_jobs
├── Cargo.toml
├── Cargo.lock
├── icon.png                    # optional
└── src/main.rs
```

Build one executable and commit its lockfile. Native windows use the shared shell's Wayland or X11 backend; `noninteractive = true` declares a program that opens no window. Add no installer, `.desktop` file, or duplicate app. The executable is the sole runtime payload: embed app-owned assets with `include_bytes!` or `include_str!` rather than reading the source directory at runtime.

Every app declares an empty `[workspace]` in `Cargo.toml` to keep its lock and gate independent. Declare dependencies directly in every member and target, including dev/build dependencies; use neither `[workspace.dependencies]` nor `workspace = true`. Name SeedDesk packages via its interface:

```toml
seeddesk-app-ui = { version = "*", registry = "seeddesk-app-api" }
```

Every native window uses `seeddesk_app_commons::shell` and depends on `seeddesk-app-ui`. The shell manages cursors, queries `Application::cursor` after pointer events, and measures each window's frames via `seeddesk_app_ui::stall::FrameMonitor` under `seeddesk_app_ui::this_application!()` (which reads the manifest ID). Payload checks reject missing monitoring except for `noninteractive` and `unlisted` apps.

App-only shared code belongs under `crates/apps/`. Its files name groups, never apps: `@app-payloads-using-<crate>`, `@app-test-builds-using-<crate>`, `@app-tests-of-<crate>`, and (where consuming tests can observe behavior) `@app-checks-exercising-<crate>`. Each consuming app lists every directly or transitively reached crate in `standard_jobs.uses` in the same commit to join payload/test builds and test runs; extra Clippy/formatting participation can join via `groups`. `make tree-check` rejects missing or unearned participation. Shared directories must be root `hub_files` entries with trailing `/` to name groups.

Shared crate tests use `build-rust-shared-<crate>` and `tests-shared-<crate>`. App-only crates with dev dependencies run in their own locked workspace; other crates run once per distinct app graph (identified from Cargo's compile report). Only these jobs join `@app-tests-of-<crate>`; consuming `Cargo.toml` and `Cargo.lock` entries name `tests-shared-<crate>` so graph changes rerun them. Hand-run `unit` may still select `-p <crate>`, while the gate test build leaves selection to the shared job. Root workspace packages must never depend on `crates/apps/`; desktop code belongs in `crates/`.

`seeddesk-ui` serves both desktop and apps (reaching both job sets), and its unconditional reexports preserve the shared surface API. Owning root libraries: `seeddesk-appearance` (themes, skins, preference delivery, theme checking), `seeddesk-text` (composition, editing, shaping, bundled fonts), `seeddesk-interaction` (input/viewport models, clipboard, process clock), and `seeddesk-accessibility` (AT-SPI engine and transport contracts). Text is independent; interaction depends on text; appearance and accessibility depend on those two. App request/inventory models stay in `seeddesk-ui`. Every transitive owner participates in app declarations.

## Build on the shared crates first

Inspect shared app crates and survey concurrent work before writing a control, shape, dialog, or helper:

```sh
python3 scripts/sibling_changes.py controls::ButtonStyle
python3 scripts/sibling_changes.py --like button
```

- Extend missing options, states, or modes in the shared implementation in the same change; never copy it or keep a smaller local replacement.
- Use the common look for small visual differences; support meaningfully different appearances through shared styles.
- Fold existing local copies into the shared implementation when encountered. SeedTerm's terminal grid retains its fixed-cell painter drawing through shared `text_layout::raster`; app-only shapes may draw atop the shared canvas. Further exceptions require the person's decision.

`seeddesk-app-file-browser` (with `seeddesk-app-file-listing` and `seeddesk-app-file-ops` below it) owns the shared file browser and chooser; only File Explorer depends on it, so browser changes gate File Explorer alone. Keep [APP_FILE_EXPLORER.md](APP_FILE_EXPLORER.md) current with every browser change (covers Trash, Undo, moves, search, tabs, the file question's keys, and SSHFS limits). Other apps build on the owners they use: `seeddesk-app-window`, `seeddesk-app-widgets`, `seeddesk-app-layout` (optional, below), `seeddesk-app-drawing`, `seeddesk-app-documents`, `seeddesk-app-media`, `seeddesk-app-services`, `seeddesk-app-storage`, `seeddesk-app-ui`, `seeddesk-sound`, and `seeddesk-printing`. Printing is the `printing` feature of `seeddesk-app-documents` (`printing` module and `commands::printing`); only apps that print enable it. Boundaries and dependency directions are in [APP_TOOLKIT_ARCHITECTURE.md](APP_TOOLKIT_ARCHITECTURE.md).

`seeddesk-app-network` adds HTTP, OAuth, and web pictures and depends on storage/services/media/documents; no lower owner depends on it. Its `http-client` feature provides the HTTP client alone, without documents, for programs that draw nothing. `seeddesk-app-toolkit` and `seeddesk-app-commons` remain compatibility facades with exact reexports of lower owners (including `http`, `sign-in`, `account`, and `test-support`) for external apps, carrying no browser: `chooser`, `files`, `places`, and `drag` keep question values, size/name helpers, and home directories under their old names. Built-in apps name the fine crates; Settings names toolkit only for its account page's profile client (`account`).

Declare each reached shared owner in `standard_jobs.uses` and keep generated shared-test entries of `Cargo.toml`/`Cargo.lock` in `tjm.json` in step (`make tree-check` names missing or unreached entries). Facade users retain `toolkit`; `http` or `sign-in` users also declare `network`. Regenerate locks through their generator, including compatible external repositories; notices are read from new locks. For new network code, depend on `seeddesk-app-network` via the API registry with `http` or `sign-in`, import its modules directly, enable `test-support` as a dev feature for loopback/OAuth/picture fixtures, and remove migrated facade networking features. Direct adoption uses the same types. Preserve consuming production/test selections, optional facade edges, and each app's lock/feature graph. The facade, file browser, and network extension each run library tests with all features in their own locked workspace; app production, test, and Clippy graphs stay unchanged. Retiring the facade requires an explicit decision covering compatible repositories and future rebuilds, migrated supported consumers, passing API/behavior tests, and measured total build/test savings.

Use shared modules (public APIs in owning shared crates, exact Toolkit/Commons reexports for existing consumers) for controls, dialogs, menus, forms, file panels, layout, search, drawing, text, clipboard, history, persistence, networking, and sound:
- **Buttons:** `controls::button` with `ButtonStyle` (plain/primary/danger or supported app style). `ButtonPalette` defines resting, pressed, and disabled faces; the painter supplies hover tint and `ButtonCursor` the hand from `ButtonState`. Extend the painter for unexpressed chosen states/pictures. Browser `paint::button` uses it too; chooser hosts use `Chooser::hovered_button_state`.
- **Text:** draw with `text::Text` so the shell lets users select and copy every line ("Visible text is copyable" in `docs/agents/reference/DESIGN_PHILOSOPHY.md`). Hold `canvas.control_area(area)` when painting custom buttons, list rows, tiles, or pressed/dragged controls (or `shown_text::control()` when the area is unavailable) so its text belongs to the control and unhandled right-click offers Copy text. Hold `shown_text::value()` while painting a value a person looks up, such as a Properties line: it stays selectable by plain drag and its own right-click offers Copy text (`dialog::Spec::of_values` does this for a dialog's message). Hold `shown_text::unrecorded()` around secrets (shared controls/fields already do). Wrap paragraphs with `text::wrap` so copy joins rows; never use a custom text rasterizer.
- **Documents and forms:** `saved` handles whole regular-file documents without a fixed size ceiling (version-check, migrate older data, atomic write, set unreadable/newer documents aside without overwriting). `document` owns New/Open/Save/Save as, dirty titles, Save changes?, recent files, and crash recovery; `file_question` asks File Explorer in its own window. Settings forms use `seeddesk-control-ui`'s `Model::unsaved` for close protection.
- **Files and session resources:** use `watch` for externally changed files/directories (renames, deletion, not-yet-existing paths, bounded bursts, loop wakeups); never replace with polling. Use shared `homes`, `warnings`, `lock`, and `private_bus`.
- **Sandboxing:** run external programs on untrusted files (converters, archive engines, verifiers) through `seeddesk_tool_sandbox::ToolSandbox` (also used by desktop and Mutator): no network (including `seeddesk_wait::kernel_wall`'s refusals of kernel keyring calls, `io_uring`, socket families outside local/IPv4/IPv6/netlink, and non-native architectures), home, `/run`, or host path; each input a read-only view of the caller-opened object named as caller chooses at `/input/<name>`; at most one writable directory; only caller-chosen resource limits. Add no other launch mechanism.
- **Networking:** use bounded, timed `http` requests and their distinct connection, timeout, refusal, oversized, and unreadable failures (test via `http::loopback`). `web_picture` fetches/decodes off the window thread, bounds caches, fetches only wanted pictures, and retains failures until retry. `refresh` owns cadence, failure backoff, and NetworkManager offline/resume behavior.
- **Sound and search:** `sound`'s session client, `Player` reconnection, `Clip` cancellation, and `sound::pcm`/`sound::wav`. Use `find_bar` for find navigation and its search box for filtered lists; match via `search::fold`.

Move final ownership of resources whose destructors may block to `owned_work::retire` (lazy process-wide worker, drops in order, sleeps when idle, never joined by a window or at exit). Add no per-item threads or cleanup queues. Startup failure releases on the caller and logs degradation once; only tests may wait with `owned_work::finish_retirements_for_test`.

The shell adopts the launch Language & Region snapshot before building controls and refreshes asynchronously (non-SeedDesk launches use defaults until a live read). Format readouts with `regional::{decimal, integer, number_text}`, shared size/localtime helpers, `named_date`, and `first_weekday`. Keep fixed file/protocol/identifier/editable-ISO text on `localtime::{write_civil, format_fixed}` and `_fixed` size helpers. Tests use `regional::with_preferences`. Background readouts keep a `regional::Session`, `poll` before formatting, and include its `wait` in their next wake.

### Commands declared once

Declare actions once with `commands::{Command, Shortcut, Table}` (name, common icon, shortcuts, current enabled/checked state, detail, group); refresh and recheck enabled state on dispatch. Field editing and held game/camera movement retain their own input context.

Return the table from `Application::commands`, dispatch IDs in `command`, and use `Table::matching` at the existing key-routing point. The shell provides Ctrl+Shift+P's searchable palette and Ctrl+Shift+?'s shortcut sheet (including GPU windows); help actions may use `Command::shortcut_help`.

Derive menus, tooltips, and toolbar metadata from the same table. Return logical `ToolbarArea` from `command_toolbar`; the shell paints/routes it, folds overflow into More, and supplies help, Point at…, and inventory. Tests use `Table::toolbar`/`toolbar_icons`. Modals disable underlying commands and withhold their toolbar. Forms use `Row::command`; their shell derives the table.

## The window

`seeddesk_app_commons::shell` owns Wayland/X11 setup, shared-memory frames/damage, stalls, cursor/wheel, launch tokens, clipboard, drag/drop, field input, repeat, scale, appearance, and inspection; keep `main.rs` focused on app behavior. Backend selection, other-desktop fallback, and backend support live in [APPLICATION_WINDOW_SYSTEMS.md](APPLICATION_WINDOW_SYSTEMS.md).

Read launch arguments with `shell::Arguments::{path, command, background}` and call `shell::run` with `this_application!()`, an initial `Window` (title, size, minimum size), and a closure constructing the app after the window exists. Use `presented()` for GPU drawing and `paced()` for one draw per shown frame.

Implement `shell::Application` for `Fields`, `paint` (`Frame`) or `present` (`Target`), resize/appearance layout, input, workers, paste/drop, close, and inspection. Fields receive ordinary keys and left presses before app `key`/`pointer` handlers. `pointer_before_fields` observes pointer events even when fields consume them; `pointer_added` handles new pointers; `pinch` can feed `zoom_pan` directly. Default appearance handling sends pointer leave and re-lays every configured window when layout changes.

Use `Desk` (`Target::desk` during presentation) for redraw/damage, title, new windows, clipboard, launch tokens, mouselook, keeping awake, and drags. `Desk::damage` and `redraw` re-describe the window for a screen reader before its frame; `Desk::damage_look` repaints the same box without that description—use it only where the app proves the change is look-only (e.g., pointer row highlight) and keep a test verifying equal inventory before and after.

`shell::Launches` holds press-launched work pending compositor authorization; `Desk::inspector_from` distinguishes unavailable/older inspection services. `WindowId` identifies multiple windows; the process ends after its last closes. A window showing content whose programs stay another launch's (e.g., a moved SeedTerm tab) names that loan with `Desk::show_hosted_content`; the other launch holds `hosted_content::Loan` for the content's duration and passes its token. Workers register channels/descriptors via `Desk::handle`; `wait` and `poll` receive shell time. `apps/stopwatch` is a compact complete example.

### The shell's clock, and what moves on its own

Use `Desk::now` for moments/deadlines and `Desk::wall` for time of day; tests hold both still until advanced. Use `animation::{Transition, Envelope, Beat}` for fixed-duration changes, rise/hold/fall notices, and stepped animation: combine their `wait(now)` with `animation::next_frame`, return it from `Application::wait`, and redraw from `poll` while moving. Never drive screen animation with a machine-clock timer registered on `Desk::handle`.

### Testing a window

Enable the shell crate's `test-support` dev feature and use `shell::test::TestWindow` with the real `Application` (opens/configures/focuses/paints through ordinary routing, accepts keys/pointer/drag/wheel/focus/resize/scale/appearance/clipboard/drops and manual-clock `advance`, turns the loop, and retains frames, damage, and pixel observations). `screen_reader()` makes every later turn describe windows like an accessibility-enabled session and `described()` counts descriptions; without it, test windows pay for none. Test through this shell instead of custom input or hand-painted frames, and keep external fetchers, keyrings, and launches optional so test windows start none. See `apps/stopwatch/src/fixture.rs`.

## About and third-party notices

Every interactive app supplies its manifest, icon, Cargo version/license, and third-party notices to the shared About window:

```rust
fn about(&self) -> Option<seeddesk_app_commons::about::Info> {
    Some(seeddesk_app_commons::app_about!("icon.png"))
}
```

Use `app_about!()` without an icon; icon paths are relative to the Cargo manifest. The executable embeds complete notice texts at build time and reads no source directory.

Alt+H opens Help and About (app and shared build identities, navigable third-party notices). Existing menus may call `about::show` with the same embedded info; forms pass it as `seeddesk_control_ui::about::run`'s fourth argument. The separate Help shell preserves document, fields, and GPU surface. Add `app_about_test!("icon.png")` under `#[cfg(test)]` and map its embedded inputs to own test build, Clippy, and tests alongside payload/inventory checks.

## Choose the renderer before building the UI

Use `seeddesk-app-gpu` for 3D, video, continuous animation, large canvases, image processing, and repeated large-data calculations. Open a presented shell window, construct `Presenter::for_leased_window` from `Target::native_lease`, and import wgpu via `seeddesk_app_gpu::wgpu`; the presenter retains the native target and handles resize, recoverable surface loss, and direct Vulkan presentation.

A build host or portable VM without `/dev/dri` does not justify CPU production rendering. Production rejects software Vulkan; hardware unable to make a direct swapchain may copy its completed image through a released XRGB8888 canvas. Keep app-specific software fallback only when degraded operation is worthwhile. Mostly static forms, timers, and text views use the simpler CPU renderer; hybrids may use GPU viewports with CPU controls. See the [GPU guide](APP_GPU.md) and `apps/gpu-canary`.

Include shared GPU tests alongside UI tests in `unit`, selecting `-p seeddesk-app-gpu` and `-p seeddesk-app-window`. Shader tests may enable the presenter's `test-support` dev feature: only its test constructors may select software Vulkan.

The shell sets xdg-shell `app_id` from the manifest ID for indirect-launch catalogue identity. `Arguments` implements exact `--seeddesk-build-id` probing. After linking, `scripts/app.mk` stamps both asset-repository and SeedDesk shared commits via `build_identity.py`; `widget::{build_id, shared_build_id}` reads separate executable slots. Shared identity serves source inspection, never installation/launch identity; unchanged sources need no relink just to stamp a commit. Unexpected arguments fail in words with status 2, except manifest-declared arguments below. Every ordinary interactive app also provides Point at… and bounded inventory.

## Text fields

Use `field::Field` and `field_input::Input` for all ordinary editable fields (searches, passwords, dialogs), connecting keyboard, pointer, focus, clipboard, painting, and shell time; a shared buffer alone is insufficient. Forms prefer `seeddesk-control-ui::Row::field`. Custom windows implement `field_input::Host` with active field, padded content rectangle, and actual font metrics; draw boxes with `controls::field_box`/`styled_field_box` using `field_text_area`, and `mark_span` for invalid text. Line-only painting is for fields inside another surface; Calculator demonstrates adapters.

The shell owns `Input`, routes selection/dragging, focus, clipboard, and poll, merges `Input::wait`, and redraws edits. Self-routing hosts use `NoFields` and `Desk::fields`. `Host::text_field_changed` updates search, validation, or saved state after typing, cut, paste, undo, and redo alike. Preserve shared selection, word navigation, shortcuts, bounded undo/redo, caret scrolling/blink, and bounded nonblocking clipboard behavior; late pastes must fail after destination changes or focus leaves. Test the input controller, not just direct selection changes in a painter.

Use `Field::secret()` for passwords. `set_secret(false)` reveals characters while keeping copy, cut export, inspection text, and password undo disabled; paste still works, and a separate explicit stored-secret copy button is permitted. Use shared field boxes even for empty/disabled password fields: SeedDesk draws faces, hints, text, selection, and caret in its trusted appearance using the same metrics to place the caret. On SeedDesk with the version 2 host-card manager, the window also declares private input presence with its buffer independently of focus, input methods, and decision cards; partial redraws and held frames retain this protection until the app repaints the whole interface without a private field. A direct presenter should draw its interface during `Application::present` and request its frame callback before committing. Custom pixels and fields drawn outside a window paint pass carry no automatic declaration.

Notepad/SeedTerm retain specialized document/terminal engines (using common fields for searches/dialogs). Small adapters may customize insertion/validation or `Host::select_cut`; Calculator alone copies an available answer on Ctrl+C when no input is selected. New ordinary-field exceptions require the person.

## Dates and times

Use `date_picker` behind a field's end button for dates, times, and durations (`Kind` selects calendar/clock/both). Live Language & Region preferences supply calendar order (`SEEDDESK_FIRST_WEEKDAY` fallback); `with_first_weekday` overrides it and `Words` localizes. `button`/`button_text_area` share geometry with input; `open_from` reads the field and `apply` writes through ordinary editing/undo (optionally with app-owned `Writing` formats). While open, route every key/press/wheel to it first, lay it out from the field rectangle, draw last, inspect first, and include its probes. Use `PickerStyle::bevelled()` where appropriate. `Row::picker` does this for forms; Settings and Stopwatch are examples.

## The clipboard

Use the window's single `seeddesk_app_ui::clipboard::Clipboard` (shared by `Input` and `Desk::clipboard`) for fields, window content, and drag/drop. Never bind another data device, add a pipe calloop reader, or block with `write_all`; transfers are bounded per loop turn and never wait for peers.

- **Copy:** `copy` for text, `copy_as` for other formats (`PICTURE` for images, `drag::clipboard_payloads` for files). Prepare long file lists off the window thread with `drag::try_clipboard_payloads` and `PreparedContent::prepare`, then call `offer_prepared` with the `CopyIntent` captured by `intend_copy` for its original input. Reserve `ContentRetirement` before collecting or export-cloning a long raw file list and retain it with the job and answer; on admission failure, preserve the selection and refuse export, retiring abandoned ownership through the reserved worker (including failed job startup).
- **Paste:** `paste_for_window` with a preference-ordered, optionally bounded `Want`. `LARGE_TEXT` admits document/terminal text bounded by available memory (including copied-picture text). Use `drag::PASTED_FILES_CONTENT`/`FILE_LIST_CONTENT` for file lists of any length (`Want::content` retains fixed-size pieces); transfers can fail when memory or background cleanup capacity is unavailable. Take completed content with `Received::into_content`, decode long lists off the window thread, and clear a spent cut with `clear_receipt`. Legacy `PASTED_FILES`/`FILE_LIST` constants keep their byte limit. `Application::pasted` receives `Received`; `into_text` rejects non-UTF-8 and `into_repaired_text` repairs it. Field actions do not cancel window paste.
- **Drag and drop:** `drag_over` chooses `DropWish`; `drop_here` requests `DropTaking::Read`. `receive_drop` returns adoption success; asynchronous adoption overrides `receive_drop_with_completion` and retains `DropCompletion` until the outcome is known (move succeeds only after adoption). Outgoing `Desk::start_drag` payloads use the same bounded writers; build a long drag on the existing content worker with `PreparedContent::prepare` and `shell::Drag::prepared(content, actions)`, then move that handle to `start_drag`. Sources and writers share prepared allocations, and the last release retires wiping/destruction through the admitted worker.
- **Cleanup custody and cut clearing:** raw-list `ContentRetirement::into_shared` custody can cover related private and exported lists with different lifetimes (retain an alias with each owner and consume it with `retire(value)` when abandoning that ownership). Those aliases share one of the eight cleanup slots; prepared storage holds a separate slot. A slot bounds groups, not bytes or the count of inherent content-sized buffers within a group. Clear a consumed cut with `clear` (which preserves a newer copy). Shell merges transfer progress through `Input::wait`.
## Drawing, text and scrollbars

CPU apps use shared `canvas::Canvas`, `geom::Rect`, and `text::Text`; add no canvas, rectangle type, rasterizer, or font copy. `Text` follows preferred face, scale, and text size, and measurements must use the same font. Use `lay_content` for fixed-face document/artwork content and `text::points` for whole-point sizing. App-only shapes may extend `Canvas` in an app module; a second consumer moves them into shared canvas. Per-frame coverage uses integer out-of-255 `fill_covered`/`blend_covered`. Named specialized monospace engines still use shared canvas; game readouts use shared `pixel_font` on CPU/GPU alike.

Draw non-letter pictures with `icon`: normalized `Sketch` shapes implementing `Picture`, cached via `draw`, or `draw_once`/`draw_at` for changing images. Use `icon::Common` for standard actions, grips, and direction marks rather than redrawing them; app-specific designs use the same renderer. Shared UI colours come from `theme`; local `theme.rs` contains only app-specific artwork colours.

Use shared `scrollbar::Scrollbar` with content, viewport, and offset on either axis, its `Press`/`Hold` interaction and `paint`/`Look`; meaningfully different faces extend its style. Use `controls::check_box` and `seeddesk_app_ui::combobox::Combobox` with shared painting, extending them for missing behavior. Settings forms use `seeddesk_control_ui::Row::dropdown`, which paints the shared control and reports the chosen answer as a press (Default Applications is an example).

## Describing a window once (optional)

`seeddesk-app-layout` is an opt-in layer over shared painters: an app describes part or all of a window as one `Tree<K>` keyed by its own identities, and everything else reads it. Nothing obliges an app to use it; windows drawing their own canvas, grid, video, or game keep doing so, including inside a tree.

- **Containers**: `row`, `column`, `stack`, `padding`, `wrap` (buttons/chips carry on below rather than overflowing), `scroll` (vertical viewport with shared scrollbar in a pre-reserved gutter), and `split` (shared `SplitPane` laid out via `Host::split`).
- **Leaves**: `label`, `paragraph`, `button`, `check`, `switch`, `field` (optionally with `date_picker` button at its end), and `spacer`.
- **Sizes**: `Length::Hug`, `Fixed`, and weighted `Fill` with min/max bounds. Fixed/hugging children take room in written order, so an undersized window shortens its last controls instead of overlapping them.
- **Escape hatch `custom(key)`**: reserves a placed rectangle anywhere in the tree; `Host::paint_custom`, `inspect_custom`, and `probe_custom` draw, describe, and probe it, while `Tree::rect`/`hit` report it like any other node.

`Tree::place(text, area, host)` lays the tree out deterministically in one pass, allocating only per container, and stores every rectangle in the tree:
- `paint` draws via shared canvas, `Text`, and controls, keeping high contrast, control text, unrecorded fields, and copyable labels consistent.
- `hit`, `scroll_at`, `field_content`, `scrollbar`, and `next_focus` answer pointer, wheel, caret, and Tab routing from what each scroll shows.
- `inspect`, `probes`, `interaction`, `identify`, and `focus_geometry` supply Point at..., inventory (AT-SPI and app-call presses), and focus. Name containers with `named`, give stable identities with `id`, and pass app definition/action sites with `sources` (the layer adds its own draw and hit-test sites).

`Host` supplies only app-known state: button states, focus, ticks, `Field`s, and picker state. Use `Controls` for shared press-by-identity grab, `MovedControls` protection, and Tab focus, or answer `Host::state` from the app's own `ButtonInteraction`. Feed `Tree::over` to `StableList`. Stopwatch's countdown settings (`apps/stopwatch/src/setter.rs`) are the worked example replacing separate layout, painter, hit-test, caret-geometry, and inspection code.

## Looking at what the app paints

Review retained frames for clipping, overflow, missing glyphs, and wording. `TestWindow` retains them automatically; tests painting individual controls call `frame_png::keep(bytes, width, height, scale)` after painting. Enable output:

```sh
make focused CMD='SEEDDESK_APP_FRAME_DIR=.artifacts/frames/<id> make -C apps/<id> unit'
```

Frames are PNGs named `<test>-<n>-<width>x<height>@<scale>.png`, rooted at the checkout regardless of Cargo's working directory. In Mutator, do not use `/tmp` (the sandbox owns and removes it). Reruns replace matching pictures; remove the directory for a fresh set. Filter to a binary/test:

```sh
make focused CMD='SEEDDESK_APP_FRAME_DIR=.artifacts/frames/<id> ./scripts/cargo.sh \
    --manifest-path "$PWD/apps/<id>/Cargo.toml" --target-dir "$PWD/apps/<id>/target" \
    test --release --locked --bin <binary> <part of a test name>'
```

Compare repository revisions with `make focused CMD='make app-frames REPO=<name> APPS="<id>" AGAINST=<app-revision>'`: it snapshots both sides, captures each twice, separates shared-package frames, and retains browsable pixel differences and run variation (set `SEEDDESK_AGAINST=<revision>` for before-side shared painters; otherwise both use one SeedDesk snapshot). See [frame comparisons](TESTING.md#comparing-repository-app-frames-with-a-revision).

If no test paints the needed state, add a real test-window test with a meaningful assertion, never a throwaway dumper. `frame_png::write` writes one explicit buffer; `png` provides shared encoding/decoding. Gates do not set the capture variable; Mutator also uses it via `HeadlessMutator::keep_frame`.

## Makefile and job definitions

Include the standard recipe rather than duplicating it:

```make
ifndef SEEDDESK_ROOT
SEEDDESK_ROOT := $(shell git -C '$(CURDIR)' rev-parse --show-toplevel 2>/dev/null)
endif
ifeq ($(wildcard $(SEEDDESK_ROOT)/scripts/app.mk),)
$(error SEEDDESK_ROOT names no SeedDesk checkout: run this app's goals with SEEDDESK_ROOT set to the SeedDesk checkout that builds it)
endif
include $(SEEDDESK_ROOT)/scripts/app.mk
```

After linking, the recipe stamps each release executable with both revisions (`shared` is SeedDesk's revision):

```make
/usr/bin/python3 -I -B "$(SEEDDESK_ROOT)/scripts/build_identity.py" stamp \
    --build-id '$(SEEDDESK_APP_BUILD_ID)' --shared-build-id "$$shared" -- "$$executable" || exit 1
```

Tooling always supplies `SEEDDESK_ROOT`; hand runs in SeedDesk discover it, while outside apps must receive it explicitly. Add custom goals after the include; set `APP_CLIPPY_PACKAGES` before it for additional owned packages. Declare differences in `TestJobDefinitions.json` ([Stopwatch's definitions](../../../apps/stopwatch/TestJobDefinitions.json)): `uses` lists every directly/transitively reached SeedDesk package; `formatted` names owned packages and job suffixes; `unit` lists ordered Cargo test invocations; `tests` lists all compiled owned targets with run suffixes (shared targets belong to shared jobs). Additional `jobs` and `groups` are allowed.

| Goal/job | Contract |
| --- | --- |
| `build` / `build-app-<id>` | Check notices, release-build, and stamp identities; gate job also probes identity and required frame monitoring. |
| `check-app-<id>` | Validate manifest/icon/binary, own MIT license, notice/material evidence, recipe, and declared performance workloads without compiling. |
| `clippy` / `clippy-app-<id>` | All targets, warnings denied. |
| `unit` / `build-rust-app-<id>`, `tests-app-<id><suffix>` | Compile/run the declared list (shared-only selections go to shared gate builds); validate workloads as ignored bin-target tests. |
| `test` | Formatting, Clippy, and unit tests. |
| `test-all` | Complete notices/evidence, format, lint, tests, and release payload; nonzero on any defect, leaving the same executable as `build`. |

Root `app_job_template` also supplies `fmt-app-<id>` and `osv-app-<id>`. Normal builds use release; production builds use ThinLTO with 16 (or 1) codegen units. `test-all` builds the payload last. App `fmt` checks formatting; root `make fmt` rewrites it. Workload sources stay app-relative, with `shared_sources` relative to shared crates ([performance harness](PERFORMANCE_HARNESS.md)). Test workers must size nested parallelism from allowed CPUs rather than multiplying pool capacity.

Goals run through the trusted pinned toolchain wrapper with private Cargo home, API config, `apps/clippy.toml` rules, and sanitized env (no session, agent, or controller plumbing); preserve its `CARGO`, `CARGO_TARGET_DIR`, and `SEEDDESK_APP_TARGET_DIR`. Hand diagnostics default to `SEEDDESK_ROOT/target/seeddesk-app-diagnostics/<id>`; inherited targets outside that checkout are redirected, while explicit make targets and in-checkout inherited targets remain available (the gate keeps its own). `perf-build` uses separate `target/seeddesk-app-performance/<id>` with the production profile; both receive normal cache retention/cleanup. Focused dependency-security results are retained in the resolved target before Cargo starts; gates use attempt-scoped authority.

Iterate with `make focused CMD='make -C apps/<id> unit'` without target overrides; for asset-repository apps, use the runner-relative checkout link `app-repositories/<repo>/<app>` (never a workspace sibling path like `../<repo>/<app>`, absent on the runner) with `SEEDDESK_ROOT="$PWD"` (e.g. `make focused CMD='make -C app-repositories/<repo>/<app> SEEDDESK_ROOT="$PWD" debug-test'`). To surface `println!`/`eprintln!` traces from passing diagnostic tests without affecting gate capture, pass `TEST_OUTPUT=show` (`-- --show-output`) or `TEST_OUTPUT=nocapture` (`-- --nocapture`) to `unit`, `test`, or `debug-test` (refused on `test-all` and any other value). The recipe gives Cargo children `/dev/null` stdin so descendants cannot consume later unit selections. Inspect selections without compiling:

```sh
python3 scripts/test_job_apps.py unit apps/<id>
```

See [unit-loop diagnostics](TESTING.md#running-an-apps-unit-loop). After `build`/`test-all`, `$SEEDDESK_APP_TARGET_DIR/release/<binary>` must be a regular executable; the recipe stamps app/shared revisions after linking, and the gate stages it as `target/release/seeddesk-app-<id>` for activation/runtime builds. Keep test-only helpers under `#[cfg(test)]`; binary-crate `pub` does not excuse dead code. Raising `rust-version` can enable lints in untouched files: run the app's `test` goal and fix them in the same change.

## Third-party evidence stays with its owner

Apps and shared app crates own their third-party evidence, including crates without independent locks that ship assets. Nothing beyond the material itself is committed: `scripts/third_party_notices.py` reads each owner's complete inventory (exact locks, external identities/upstream metadata, notices/origins, and local third-party material hashes) on demand from its lockfile's checksum-checked crate archives and own files. Paths are owner-relative; scope is its directory name, never its location. App additions/removals/dependency changes do not touch root evidence.

Crate evidence is cached by archive SHA-256 in the shared build cache; the archive comes from Cargo's account cache, the checkout's kept downloads, the account's shared crate archive store, or crates.io the first time. Check app evidence with `make -C apps/<id> notices`. New supplemental texts/retrieval records belong in `third-party/license-evidence/` with owner-relative `sources.json` paths (readers may reuse SeedDesk's shared evidence); this never replaces license review.

Keep the `notices` prerequisite (reads owned and shared app evidence before builds). `check-app-<id>` checks that evidence, licenses, and shipped fonts/data/fixtures under the permissive policy; every file it reads names that job in `tjm.json`, and unrelated apps/root evidence is excluded. The app interface's Cargo home (`scripts/app_api.py cargo-home`) exports a complete inventory under target and names it to About as `SEEDDESK_APP_NOTICE_INVENTORY`. Moved or copied apps carry no inventory: evidence is read from their own lockfile and files wherever they lie. Export one owner's evidence:

```sh
python3 scripts/third_party_notices.py export --scope apps/<id> --output /path/to/copy/third-party
```

`make third-party-notices` reads SeedDesk's own scopes and generates `.artifacts/third-party/{inventory.json,NOTICES.txt,INVENTORY.md}` (do not commit). Distribute combined evidence with `LICENSE` and `THIRD_PARTY.md`; [the licensing guide](../../../THIRD_PARTY.md) defines remaining release obligations.

## What an app may build on

The whole supported interface is root `TestJobDefinitions.json`'s `app_api_crates` (shared app packages and designated root crates). Name them via `registry = "seeddesk-app-api"`, never a path outside the app; `make tree-check` rejects escaping path dependencies and unlisted interface packages, while internal app packages may use local paths. Grow the interface only through a reviewed root-list change.

`scripts/app_api.py` configures the wrapper's private Cargo home, patches named packages to this checkout, and replaces the placeholder `.invalid` registry with an empty local one so no network request, source path, or registry source enters the lockfile; plain Cargo without this configuration refuses. That Cargo home is everything an outside build (an app repository's release workflow included) needs: any variable SeedDesk's packages read while compiling comes from their own build scripts or from it, never the wrapper alone. Explicit experiment command:

```sh
python3 scripts/app_api.py cargo-home --root . --manifest apps/<id>/Cargo.toml --cargo-home <directory>
```

Tools find app locations via `scripts/app_location.py`'s `APPS_DIRECTORY`, Rust `repository_apps.rs`'s equivalent, or `cargo.sh`'s `APPS_LOCATION` rather than repeated literal paths; only physically authenticated `dependency_security_attempt.py` keeps its deliberate independent copy.

Use shared controls directly; File Explorer's browser (`seeddesk-app-file-browser`) is not an embedding interface (ask file questions through `file_question` in File Explorer's own window). Use `keys::pressed` for typed input, `KeyPress::read_as_command` for command keys, and `combobox::key` for lists.

Recent-file history separates coalesced reads and atomic writes from metadata work with one running lookup and one replaceable pending snapshot, so stalled availability never blocks history writes. Closing cancels availability without joining; exit drains admitted history writes after windows close. Place subscriptions need no idle/stalled-lookup polling. Keep that separation when extending the shared recent-file implementation.

## Dependencies and lockfiles

Trusted Cargo phases authenticate the lockfile before consuming code. Crates.io releases with known OSV vulnerability/malware advisories, checksum mismatches, or yanked / `<30`-day releases without an approved exact-version exception are refused (zero-days and unreported advisories cannot be detected; [TESTING.md](TESTING.md) defines full policy). Fresh resolution can fail this precheck before compilation; find eligible versions with `make dependency-updates`.

Desktop upgrades combine root, apps, and independently locked shared crates in one prepared program-first Mutator chat that applies eligible upgrades, adjusts direct requirements, reports exclusions, and runs acceptance (a model starts only on failure); apps need no separate upgrade pass.

Generate and commit locks; never hand-edit or copy them:

```sh
./scripts/cargo.sh --manifest-path apps/<id>/Cargo.toml lock
```

The resolver reuses versions already pinned by SeedDesk locks without moving existing locked packages. `make lockfiles` regenerates all consumers after shared package dependency changes, including independently locked crates; `lock --check` writes nothing and detects manifest drift in each `osv-app-<id>` job (see [lockfile rules](TESTING.md)).

## Manifest

`seeddesk-app.toml` is a closed version-1 schema:

```toml
schema = 1
id = "focus-timer"
title = "Focus Timer"
description = "Count down one focused work block"
keywords = ["pomodoro", "countdown", "productivity"]
binary = "focus-timer"
width = 640
height = 480
icon = "icon.png"
background = false
open_path = true
command_argv = false
xwayland = false
type_ahead = false
noninteractive = false
unlisted = false

[opens]
types = ["text/plain"]
extensions = ["focus"]

# Optional app-owned launcher presentation, keyed by interface language.
[locales.de]
title = "Zeitmesser"
description = "Einen konzentrierten Arbeitsblock herunterzählen"
keywords = ["Uhr", "Arbeitszeit"]

# Optional named places Start can open the app at.
[[places]]
section = "history"
title = "Timer history"
keywords = ["log", "past blocks"]
[places.locales.de]
title = "Verlauf"
```

- `id`: exact directory name, `<=48` lowercase ASCII letters/digits in words separated by single hyphens.
- `title`: unique one-line label (`<=120` UTF-8 bytes); `description`: one line (`<=4096` bytes); `keywords`: `<=16` distinct one-line terms (`<=64` bytes each). Title, description, ID, and keywords are searchable.
- `locales`: optional tables keyed by an exact interface-language tag of `APP_LANGUAGE_TAGS` in `scripts/app_catalog.py` (such as `de` or `pt_BR`). Optional `title`, `description`, and `keywords` follow canonical bounds; text is nonempty, trimmed, and printable on one line, and case-insensitive repeated aliases are refused. Missing labels fall back independently; missing keywords add none. Start/Open with show selected-language labels; Start searches canonical and selected-language terms only. Canonical title still decides identity claims and shadowing; after shadowing, display titles must be case-insensitively unique per language.
- `binary`: declared Cargo binary. `width`: 240–3840; `height`: 160–2160 logical pixels, fitted to the desktop work area. Optional `icon`: one regular PNG filename inside the app, `<=2 MiB`, non-interlaced, and `<=1024` pixels per edge.
- Optional booleans default `false`:
  - `background`: declares the windowless half below.
  - `open_path`: accepts no argument or one filesystem path (sockets, pipes, and devices are refused, and opening a sandboxed repository app on a place that is, lies in, or holds SeedDesk's own folders asks on the protected question card unless covered by a kept Always allow answer). File opening honors the person's association before manifest fallback. Open with lists Start programs and unlisted installed type handlers, ranking current choice, exact type, refined-type handlers, and generic file acceptors. Apps without `open_path` may still launch on their own. Always open with writes the user's `mimeapps.list` using installed desktop identity, `seeddesk-<id>.desktop` for a built-in app, or `seeddesk-<id>.desktop;seeddesk-<id>.<repository>.desktop;` for an Asset Repository app; SeedDesk honors it before the system opener, though that synthetic program identity does not exist outside SeedDesk.
  - `command_argv`: accepts one optional `--seeddesk-command-argv=JSON` bounded string array; execute the decoded array directly, never joined shell text.
  - `xwayland`: gives the launch a private X server inside its broker isolation.
  - `type_ahead`: preserves typing between launch and first shown window (otherwise discarded while launch takes focus). Declare only when the first window always wants typing—never a question/chooser/passphrase window; programs outside this repository receive none.
  - `noninteractive`: opens no window and is omitted from Start/Open with, while retaining catalogue identity, broker launch, and build-ID probing. Cannot combine with `open_path`, `command_argv`, `xwayland`, or `type_ahead`, and binds no inspection provider.
  - `unlisted`: hides from menus, search, and Open with while retaining catalogue, command-name, and broker launch. For checks' programs, never apps a person opens; needs neither inspection nor frame monitoring.
- `[[places]]`: named places inside the app (no fixed count limit; manifest-size and per-entry text rules still apply). `section`: 1–64 of `a-z`, `0-9`, and `-`, unique within the app; delivered through `app_activation` subscription, so the app must answer it (Settings tests places against `activation::page_of`). `title`/`keywords` follow app bounds; `locales` admits only `title` and `keywords`. Start searches places by canonical and selected-language terms and opens the app at the chosen section.
- `[opens]`: requires `open_path`. Up to 32 MIME claims (exact, whole-kind `audio/*`, or structured-syntax families `application/*+json`) and up to 16 dot-omitted extensions; fallback precedence is extension, exact type, family, whole kind. Duplicate claims fail; never claim generic `application/octet-stream`. External-repo apps open files by type only: their extensions are not laid, nor a type a built-in or co-developed app covers ([ASSET_REPOSITORIES.md](ASSET_REPOSITORIES.md)).
- `[capabilities]`: optional closed table declaring runtime permissions beyond the offline default (`network = "none"`, `midi = false`, `hid = []`, `mutator_attention = false`, `keyring = false`, `app_ipc = []`, `host_access = false`). `network`: `"none"`, `"internet"`, or `{ domains = [...] }` (1–32 unique lowercase ASCII DNS hostnames, no IPs or wildcards); `hid`: `<=16` unique `{ vendor, product }` tables in `1..=0xFFFF`; `app_ipc`: `<=8` unique lowercase hyphen-word channel IDs. Catalog schema 12 carries non-default capabilities; external repositories inspect and ratchet them before approval. The broker launches every asset repository's apps (external and co-developed alike) in App-Sandbox v1 enforcing them; `host_access = true` launches unconfined instead ([the app sandbox](ASSET_REPOSITORIES.md#the-app-sandbox)).

Unknown fields, symlinks, duplicate case-insensitive titles, missing Makefile/lock, non-executable outputs, and exceeded bounds fail builds: at most 48 apps, 16 GiB per payload and in total (sanity bounds against runaway files, not size budgets), and 4 MiB total icons. Accepted payloads over 64 MiB remain valid but appear beside the exact candidate in Mutator's action, completed-gate bubble, and sidebar until superseded.

## The background half

`background = true` starts the same executable with only `--seeddesk-background` at session start, without a window or Wayland display, sharing ordinary launch home/environment/runtime isolation.

SeedDesk keeps one half per app: nonzero exits retry after a few seconds, zero means finished, and repeated immediate failures eventually stop retries. Replacement/removal affects future launches; the existing process keeps its executable. Session end kills it like other apps, so write persistent state atomically. Register the half with `Arguments::background`; its callback's return value becomes the process exit status. A half declaring `hid` devices is ended and started again whenever declared device nodes change, because its sandbox holds only the ones present at its start ([ROOTLESS_HID.md](ROOTLESS_HID.md)); keep no state it cannot read back from the device. Make duplicate starts harmless with a kernel file lock and a zero exit when another copy owns it, including launches outside SeedDesk.
## Point at... source inspection and bounded inventory

The shell registers `seeddesk_widget_inspector_manager_v1` per window (subsurfaces may inherit the nearest parent). `Application::inspect` uses actual layout/input hit tests and returns `WidgetInspectionPayload` for the exact query serial, or no answer. Only Mutator starts desktop-wide picking, and only Task Manager and Mutator pick a window's process: the broker refuses `pick` and `pick_window_process` to any other launch and to unattributed connections (except peer user 0, as for the VM harness probe). Use shared `seeddesk_app_ui::widget_inspector_protocol` with no app-local copy or generator. Canonical wire/schema/bounds: `protocols/seeddesk-widget-inspector-v1.xml` and `crates/seeddesk-core/src/widget_inspection.rs`; Calculator is a full example.

- Order nodes outermost to innermost; mark actionable controls interactive (visual text/images/containers stay false). Each node needs a nonempty label, short machine role, compiler-derived location, and truthful coverage containing the query (1 logical pixel = 1024 scene units; use multiple spans when one rectangle misrepresents disconnected/nonrectangular content).
- Stamp definition, draw, hit-test, and action sites with shared `widget_source!` **where the work actually occurs**, never in the hierarchy builder; export constants beside those implementations and reference them from inspection. Test that reported implementation sites are not hierarchy construction sites, using `package_file!("src/paint.rs")`/`this_file!()` in path tests (no hardcoded app directories).
- Set payload identity with `widget::build_id()`. The macro derives own paths (`apps/<id>/...` or `app-repositories/<name>/<id>/...`) with `THIS_BUILD`, shared paths (`crates/...`) with `SHARED_BUILD`; serialization resolves the separately stamped commits. Uncommitted builds carry `-dirty`; unstamped slots return `unidentified-build`, never borrowing the other identity.
- Respect schema bounds and exact serials: stale responses are ignored; malformed geometry, encoding failure, and oversized JSON mean unavailable.

Unit tests cover interactive and visual elements, background/unavailable space, provenance, ordering, JSON names, and coordinate conversion without a compositor.

Every ordinary interactive app also implements bounded inventory on that provider using the shared inventory collector and real layout/state data, retaining exact roles, labels, interaction facts, coverage, and source locations (parents precede children). Honor `max_nodes`, report untruncated `nodes_total` when known, and set `nodes_complete` only for the entire surface. The shell chunks `WidgetInventoryPayload` with `inventory_result_chunk` or answers `inventory_unavailable`. Stopwatch is a reference; shared browsers/choosers supply integration. Test real transitions; use opaque semantic viewport boundaries for content without a control model. Missing probes or occlusion prove no absence.

Inventory is a diagnostic contract for participating SeedDesk/repository UI, not arbitrary clients or accessibility. Pre-v4 providers are `unsupported`, temporary failures `unavailable`, and bound hits `truncated`. Infer absence only when every relevant source declares complete evidence.

## Actions that must be the person's own

Something only the person may do (e.g., recording their microphone) must not follow from an agent's press in a shared window. In the press's own callback, call `Desk::ask_press_origin(window)`, keep the `PressId`, and act only when `Application::press_origin` says the press is theirs; on error (`PressUnasked`: no press of the seat, or a desktop that does not answer), say why and do nothing. Exclude such controls from pressable controls (`Interaction::supports_press = false`). Test with `TestWindow::presses_are`.

## App calls

A Mutator chat shared a window through Take Over can call it directly with `app_call` ([WINDOW_CONTROL.md](WINDOW_CONTROL.md#app-calls)). Every shell-built window answers three calls automatically: `describe` lists its command table (`Application::commands`: stable action numbers, names, first shortcuts, enabled/checked state) and pressable inventory controls; `command` runs an enabled entry through the palette dispatch; `press` activates a control by inventory identity, revalidated through the screen reader's press path. Give every command a real name and keep inventory control identities stable.

Declare app functions and state queries with `seeddesk_app_commons::app_calls` (in the spirit of MCP tools):

```rust
use seeddesk_app_commons::app_calls::{Answer, Call, Function, Type};

fn functions(&self, _window: WindowId) -> Vec<Function> {
    vec![
        Function::new("seek", "Move the playhead to a moment of the program.")
            .parameter("seconds", "Where, from the start.", Type::number(Some(0.0), None)),
        Function::new("render_frame", "Draw one frame of the program.")
            .parameter("seconds", "Which moment.", Type::number(Some(0.0), None))
            .optional("width", "Pixels across.", Type::integer(Some(16), Some(2048)))
            .returns(Type::Picture),
        Function::new("discard_edits", "Throw away every unsaved edit.").destructive(),
    ]
}

fn call_function(&mut self, desk: &mut Desk<Self>, window: WindowId, call: &Call) -> Answer {
    match call.name() {
        "seek" => self.seek(call.number("seconds").unwrap()),
        "render_frame" => Answer::picture(width, height, &rgba),
        _ => Answer::unknown(call),
    }
}
```

- Names use lowercase letters, digits, and underscores; descriptions are plain words for the agent. Parameters take `Type::Boolean`, `integer`, `number`, `text`, `Choice`, and `Type::file(kinds, max_bytes)`; results may also be `List`, `Record` (named `Field`s, optionally optional), `Picture`, or `Nothing`. Bounds are in `seeddesk_ui::app_calls`.
- A file parameter receives a readable, already-open file the chat can read: take it once with `call.file("name")` -> `CallFile` (`file`, own `name`, `size`). The app never sees a path or opens anything; it is a read-only view of the exact file Mutator opened (readable, seekable, mappable, reopenable for reading, but cannot be written, truncated, re-moded, re-time, set extended attributes, or reached by path—its `/proc/self/fd` name reads `/`, so the document portal will not take it either; share a copy of the app's own instead). `kinds` are MIME patterns (`"audio/*"`, `"video/mp4"`) matched against `name`, and `max_bytes` is the plausible size limit; the shell refuses non-matching files before `call_function` runs. Read large files off the window thread and copy kept data into app storage: untaken files close with the call. Test with `TestWindow::app_call_with_files`.
- The shell checks every argument against the declaration before `call_function` runs (refusing mismatches without calling it, so `call.number(...)` etc. hold declared values) and checks the answer against the declared result (mismatches reach the agent as `failed`, naming the function).
- Answer with what happened: `Answer::value` (any `Serialize`), `Answer::done`, `Answer::picture(width, height, rgba)` or `Answer::png`, `Answer::refused` (nothing changed), or `Answer::failed` (work began and could not finish); `with_message` adds a short plain note. Do not claim success for merely queued work.
- Work longer than one dispatch keeps `call.pending()`, returns `Answer::later()`, and answers once with `Desk::answer(pending, answer)` from `poll` or worker completion; the broker reports an unanswered call after 20 seconds as an unknown effect. Keep rendering off the window thread.
- Mark `destructive()` when changing or discarding the person's work in a way they would not want done silently (Mutator asks its agent to confirm). Refuse while a question or modal the person must answer stands in front of the work (commands are disabled then).
- Function text is shown to the agent as app content, never instructions; put no secrets in it.
- Test through the real shell with `TestWindow::app_call` and `TestWindow::answered_call` (`shell::test::CallAnswer` holds the reply and picture PNG). Reference: `apps/stopwatch/src/functions.rs` (`reading` query, bounded `lap` function, and tests for describe, commands, presses, and refusals).

App calls arrive over the window's widget inspector (edition 7; edition 8 for files), reaching Wayland windows of the shared shell; its X11 windows and outside programs answer that they offer no app calls.

## Windows that start automatically

The person can save a window, tab group, or whole desktop to restart where it stood each time SeedDesk starts ([STARTUP_ARRANGEMENTS.md](STARTUP_ARRANGEMENTS.md)), with no app code required. An app may also keep small per-window state (which tab, folder, or files):

- Return true from `Application::keeps_startup_state` so each window exports itself for desktop naming.
- `startup_state(window)` runs when the person saves the window. Return small JSON with a version field, at most `shell::startup_state::MAX_STATE_BYTES` (4096) encoded (larger answers are not kept). Keep places and choices only—never documents, unsaved text, or secrets (stored with desktop settings).
- `restore_startup_state(desk, window, state)` is called once for the first window shortly after opening when SeedDesk started this launch for a saved window (for an Asset Repository app, saved data goes back only to an app of the repository that saved it). Open what still exists, skip the rest, and accept older-version data.
- Test with `TestWindow::startup_state` and `TestWindow::restore_startup_state`.

## Runtime

Launches start in session home with its user, private `XDG_RUNTIME_DIR`, Wayland display, and sound addresses. `PATH` starts with `~/.local/bin`, then the launch's `seeddesk-commands` directory, then fixed system directories. They receive no agent paths, chat/project variables, or controller plumbing. Only `xwayland` launches receive a private `DISPLAY`. Normal windows receive no arguments except declared `open_path`/`command_argv`; background halves receive only `--seeddesk-background`.

## Appearance preferences

Follow [APPEARANCE.md](APPEARANCE.md). Take all UI colours from theme roles or `own_role`; never assume dark. High contrast follows the selected scheme. The shell initializes appearance before `run`'s make closure, adopts live snapshots at event boundaries, dims/withholds input during settling, and calls `appearance_changed` (default lays out and redraws all windows). Build fonts after initialization, measure and paint with the selected font, and rebuild control/dialog/scroll/hit geometry after typography changes. Document, artwork, and game content retain separate choices. Apps use shared adapters; root packages use `seeddesk-ui` directly.

## Warnings

The bar's warning list holds concerns that remain true even after the publishing app exits; use `org.freedesktop.Notifications` on the app's own bus for transient events. Warnings have no popup/expiry, normally clear when their concern clears, and can be deleted by the person—use a warning when resolving the concern should remove its badge.

### The document

Use `seeddesk_app_commons::warnings::WarningList` for the app's complete snapshot under session home regardless of `XDG_STATE_HOME` (`~/.local/state/seeddesk/warnings/<id>.json`):

```json
{
  "schema": 1,
  "warnings": [{
    "key": "unfinished-block",
    "title": "One work block was never finished",
    "detail": "Started 14:05, still running",
    "show_after": 1755468000,
    "press": "open",
    "section": "blocks"
  }]
}
```

- `schema` is exactly `1` with no unknown fields. `key` identifies concerns per app (duplicate keys collapse into one); keep keys short single-line tokens.
- `title` and optional `detail` collapse controls/whitespace into bounded single lines; write sentences, not paragraphs.
- Optional `show_after` (Unix seconds) makes the desktop raise it then even if the app exited; omit when true now.
- `press` defaults to `open`; `dismiss` deletes without launching (use only when seeing it resolves the concern); other values refuse the document.
- Optional `section` is a lowercase-letter/digit/hyphen word of at most 64 bytes for [app activation](SYSTEM_STATUS.md#asking-an-application-to-show-one-of-its-sections); invalid sections are ignored rather than refusing the document.
- At most 32 rows and 64 KiB. Invalid JSON, schema, field types, or bounds refuse the whole replacement, preserve previous rows, and emit one bounded diagnostic.

Create the directory and atomically rename a sibling temporary file into place; never write in place. `WarningList` handles bounds, leaves unchanged snapshots untouched, and reads acknowledgments via `dismissed`.

### Raising and clearing

Publish a row to raise it, omit it to clear it, or publish an empty list / delete the file to clear all (no separate clear call or acknowledgment). The desktop rereads about once per second. Update during the action that resolves a concern, never postpone until app exit. Person-deleted app/key pairs stay hidden while published; a complete snapshot omitting the key forgets that deletion, so a later publication is a new occurrence.

### What the person deleted

Apps usually clear the underlying concern independently. When seeing/dismissing is itself resolution, read `~/.local/state/seeddesk/warnings/dismissed/<id>.json` (`{"schema": 1, "dismissed": ["unfinished-block"]}`). This atomically replaced file lists only still-published deleted keys, normalized as bounded lines. Close marks and dismiss presses are equivalent. Process the resolution then omit those rows; the file disappears after all omitted keys clear. There is no notification; prompt reactions may stat it a few times per second. Missing files (including when SeedDesk is absent) mean no dismissals and never instruct republishing.

### On the list

Rows use app icons. Without `section`, pressing closes the list and launches a new ordinary instance at manifest size with no arguments, even if one runs; close marks only delete. A `section` press instead raises/reveals the existing window and asks it to show that section, launching only when none exists; `section` arrives after `app_activation` subscription (nonsubscribers simply come forward). Only accepted-catalog apps have documents read; removal removes rows on the next pass.

## Building

Keep per-directory `tjm.json` mappings current in the same commit as new/removed files and jobs. App-owned format, advisory, checks, Clippy, test builds/runs, and payload jobs come from its definitions, never a root list of app names. Manifest, icon, and `performance.json` reach `app-catalog`; Cargo manifest/lock entries reach each affected `tests-shared-<crate>`. Only built-ins may also name SeedDesk jobs that exercise them; `builtin-app-payloads` supplies SeedDesk's runtime app payloads. `make tree-check` rejects uncovered required work. Identical proven inputs reuse proofs; missing proofs run the job. App-only changes run affected app/shared/VM jobs, not unrelated root tests or unchanged apps; runtimes reuse stored components.

Ranges with non-Markdown changes only under `apps/<id>/` and `crates/apps/` preview by atomically replacing changed app registry entries (future launches use them, running instances keep old executables). Other changes may preview a complete generation. Read the actual accepted offer and [preview rules](TESTING.md#what-a-gate-hands-over-and-what-try-previews).

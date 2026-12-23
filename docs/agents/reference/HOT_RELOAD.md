# Hot-reload architecture

SeedDesk separates long-lived resources from replaceable desktop policy so generations can swap without disconnecting clients or restarting apps.

## Ownership boundary

- **Stable broker owns:** hardware/seat/session VT, DRM/KMS/renderers/libinput, Wayland connections/objects, app processes/private runtimes, canonical outputs/windows/focus/pointer/clipboard, immutable snapshots/app artifacts, credential verification, and privileged session directives. See [seat operations](ROOTLESS_SEAT.md) for the broker-adopted logind login, VT switching, lost seat authority, and audio/render device groups.
- **Generation owns:** shell appearance/scenes/menus/chrome, PolicyKit authentication policy, layout/focus/placement/window policy, ordinary input/keyboard choices, display preferences, declarative app registry, and opaque session/durable state. It is an unprivileged worker without broker resource handles; broker, generations, and bundled apps all run as the desktop user. Ordinary generation events and keys exchange asynchronously.
- **Protocol & checkpoints:** Restore sends the full serializable desktop once. Ordinary requests/answers carry deltas plus typed actions (never opaque generation state); both peers reconstruct full state before reading/validating. Answers remain proposals until adopted. On first opaque-state write, the generation keeps one checkpoint. Refused/withdrawn answers run no actions: broker prefixes subsequent work (including export) with `DiscardAnswer`, restoring the checkpoint and declaration memos; both peers keep the proposed public baseline until the next delta corrects it to canonical facts. Shared rules: `crates/seeddesk-core/src/desktop_protocol/changes.rs`; serialized contract: `desktop_protocol.rs`. Responses must not lose, duplicate, invent, or mutate canonical resources outside generation-controlled fields.
- **Theme permissions:** Broker observations only. Broker matches the active theme hint against watched decisions and sends only desktop operations as `DesktopState.theme_access`. Changes wake the generation via ordinary reconciliation, including withdrawal while idle, and reach the generation with the next request at the latest: the broker refuses an answer worked out under access that no longer holds, and with it the event it answered. Generations cannot grant or edit these rights; they verify the embedded source or exact catalogue request, commit, and preview owner against the adopted theme, and apply accessibility, exclusive-plane, and private-input restrictions. A composition discovering a protected surface retires its effects; a held text selection cannot pin artwork across withdrawal. Renderer permissions are separate and never imply desktop operations.
- **Compositions & state:** Shell compositions mix compact solids and immutable SHA-256-addressed premultiplied RGBA rasters cached within per-render-device bounds. Rasters validate at native device scale except one rearmost passive background raster per output, which may upscale only if it covers that exact output, takes no input, has ≤ 256×256 source pixels, and stays within usual raster target-dimension and total-area limits; rasterization choices remain generation policy. Ordinary opaque state migrates via export on successful or refused reloads, but is lost on dead/unresponsive workers; recovery uses canonical desktop plus bounded durable state at `SEEDDESK_DESKTOP_STATE` (`<NSS home>/.local/share/seeddesk/runtime/data/state/desktop.json`). A separate broker-owned section persists display configuration and revalidates hardware at startup ([LOCATIONS.md](LOCATIONS.md)).
- **Display Settings:** Offers advertised modes/rates, four orientations, Extend, and Mirror primary. Resolution changes preserve the rate if supported, else pick nearest. Extend remembers positions, fractional scales, primary, and bar preferences; mirroring preserves connectors' independent modes/rates and remembered Extend settings.
- **Bar edges (`bar_edge.rs`):** Per-display edge in durable `bar_edges` by connector name (omitting foot). Trials show proposed edges; only Keep stores them. Side bars are one program chip wide; displays without room for Settings beside a side bar render it at the foot while keeping the choice. Side-bar clocks lack room for digit seconds: where shown, a line under the time fills over the minute (`side_clock`). Every bar layout measures along the bar; panels stand on its inner edge (`panel_on_bar`). On actual edge changes, `settle_bar_edges` moves arranged windows to the same slot of the new work area and free windows out from under the bar.
- **Mirrors:** Reference a source rather than overlapping geometry (chains/cycles refuse). Broker fits the source's complete clipped view (popups/cursor/held frames) into the oriented destination with black letterboxes. Destinations have no independent workspace or Wayland global; clients see source geometry/transform/scale/clock while physical connectors scan independently. Relative input uses logical space; connector-associated absolute input applies inverse rotation and fit (pointers clamp at picture edges; outside touches hit nothing; contacts entering letterboxes cancel); unassociated absolute devices span the logical desktop. Captures/pickers use upright source pixels, listing mirrors once without letterboxes.
- **Display changes, trials & recovery:** Display changes preserve clients/windows: reachable normal windows stay; stranded ones move/shrink into the nearest work area; maximized/fullscreen windows follow their output. Settings protects enough primary area to reopen itself and retains scale on rotation where it fits. Apply starts an expiring broker transaction: validate live inventory, retain usable prior hardware state, stage opaque preferences, save neither. Generation picks a 15 s confirmation lease/UI; broker caps at 30 s, refuses overlapping/stale trials, and accepts Keep only before expiry against freshly queried connectors, atomically saving hardware and preferences (save failure is explicit). Expiry, exclusive scenes, worker failure, hotplug, and suspension invalidate trials independently of generation wakeups; reload cancels trials before migration. Rollback restores orientation and drops mirrors whose source disappeared. A paused seat retains rollback state until ownership returns, then recovers before publishing. Recovery re-queries modes, closes layout holes, elects a surviving primary, and tries outputs independently with bounded default/last-driven fallbacks; trials/fallbacks never persist, and no-output recovery waits for a connector and uses the accepted store.
- **Display testing:** Existing display VM scenario and headless/protocol tests cover configuration/recovery; virtual GPUs cannot prove physical EDID/link training, hotplug, touch calibration, or clock drift. Use the documented brokered VM route, not an ordinary sandbox guest.
- **Virtual desktops:** 1–10 desktops (default 4; `desktop_count`, 5th+ arrangements in `more_desktop_arrangements` so 4-long `desktop_arrangements` stays readable by older generations); membership/focus/minimize/bar order live in ordinary opaque state; per-desktop arrays serialize ≥ 4 entries. By default each display shows its own desktop (`display_desktops`, top-level field ignored by older generations): a window's display is its tile/strip output or geometry, shown windows changing display join that display's shown desktop, and `desktops.active` is the current display's. Reload preserves them; new sessions start at desktop 1. Broker-preserved opaque launch context places only the launch's authenticated first window on its requested desktop; later self-opened windows join the current one. Moving a window moves its complete family (including unmapped descendants) without changing canonical resources/geometry or switching desktops. Hidden on another desktop ≠ minimized: generation declares `WindowPresentation.minimized` independently of `shown`, and broker keeps the Xwayland frame mapped and publishes `_NET_WM_STATE_HIDDEN` and ICCCM `WM_STATE` before restoring keyboard focus (otherwise clients awaiting `WM_CHANGE_STATE` reply can ignore focus events).

## The asynchronous exchange

`src/compositor/generation/stream.rs` keeps ordinary post-restore policy waits off the broker loop so Wayland, presentation, protection, and permanent reload/VT keys continue while policy is slow/stopped. Exceptions: potentially consumed typing can still wait up to the 10 s protocol timeout before delivery/failure, and synchronous reload Commit/Restore can block the broker loop up to 2 s + worker stop timeout.

- **Queue & framing:** One ordered queue, ≤ 1 outstanding request. Bounded response reads run after dispatch and before input routing; a deadline timer detects silence.
- **Snapshotting & coalescing:** Requests snapshot state at send (never enqueue). Unsent reconciliation, wakeup, and motion coalesce; a newer unsent window-state request replaces an earlier one for its window and axis and joins the back; keys/buttons/services retain order. Wakeups measure elapsed time at send and follow keys queued behind them, preserving repeat timing. While a wakeup run stands, any other request arriving ≥ one fastest-display refresh after its last measurement is preceded by a wakeup measured to that arrival (`catch_up_desktop_wake`), so new motion starts there rather than inheriting the prior pause. Post-snapshot changes owe another reconciliation.
- **Captures:** Canonical capture removal can precede its completion event. Generation portal state persists until that event, but indicators use canonical running captures; restore refuses approval for an absent stream.
- **Validation & adoption:** Validate immutable facts against the request; adopt policy against current state. Newer broker geometry/mapping/presentation/focus/held typing wins; unchanged pointer is no placement. Departed windows skip, arrivals retain, offered surfaces match by identity; next delta corrects differences and revisions never decrease. Refused answers restore their opaque checkpoint before further work; malformed answers or broken streams fail the worker.
- **First-buffer windows:** Stay hidden until an adopted answer saw them drawn and placed them (`application_mapped` records their shown rectangle). Failed generations hold nothing back.
- **Keys:** Enter XKB only after preceding answers. Potentially consumed presses await policy and retain modifier state. Consumed/permanent releases stay hidden; client-owned releases deliver in turn without awaiting policy. Super+W and Ctrl+Alt+F1…F12 use physical held keys immediately.
- **Protection:** Drops queued typing, withholds undecided keys, abandons outstanding work, and releases input; an interrupted worker replaces from canonical state. Requests while locking have a 1 s bound.
- **Reload & restore:** Export/restore never overtake outstanding work. Reload commits only when clear: an owed answer gets ≤ 1 s once the prepared reload is ready to hand over, then ordinary failure permits replacement. A candidate's first Restore runs off-loop during warm-up; only its second (carrying current desktop) runs inside commit's bound.
- **Queue budgets:** Bound steady-state client/keyboard floods (cannot guarantee zero overflow). Per connection: waiting window-state requests ≤ 128 (1024 total); every other event its requests produce (created windows, drawn frames, activations, picks, text input) ≤ 384 (1536 total). Past either, that connection (or the largest holder) gets `wl_display.no_memory` and all its waiting items drop. Broker news and notices that something a program held ended are uncharged so client budgets never drop them; each follows a charged request/broker action or is a payload-free notice (`StateChanged`, `IdleInhibitorsChanged`, `PointerCursorChanged`, `TargetGeometryChanged`, `ClipboardHistoryChanged`, or repeated identical `ClipboardHistoryFailed`, ≤ 1 waiting: later identical ones coalesce into it, answered against desktop state at send). Desktop-service calls whose caller leaves before dispatch withdraw unseen; only dispatched calls emit `DesktopServiceRequestClosed`, bounding service items to admitted requests + one end per delivered call. Past 512 waiting keys, physical presses drop with their release after any permanent action runs; releases of queued presses stay unthrottled so held keys do not stick. Queued key releases and rapid uncharged teardown notices during stalls can still reach the 4096-item cap and fail the worker.
- **Press numbering (`crates/seeddesk-desktop/src/desktop/consent_settle.rs`):** Physical pointer, key, touch, and pen presses share one numbering assigned on input-thread receipt. Every key, event, and motion request carries the number reached when broker adopted the previous answer, so consent panels swallow presses made before enabled answers were shown, however late they arrive. Mouse-keys pointer presses carry the keypad key's number; remote-session presses carry none.
- **Failure & receipts:** Deadline/stream failure or > 4096 queued items fails pending work while preserving clients/apps; subsequent keys go directly to the focused client until replacement. Input receipts settle only after their last policy work, reporting whether applied.

`generation_transfer`, `generation_key`, and `generation_event` measure exchange latency, not blocked loop time. Stable-broker code: changes require whole-session restart.

## Generic capabilities

- **Wayland & input routing:** Broker implements standard Wayland routing, popups, grabs, regions, and callbacks. Generation subscribes to policy events, claims scene regions, returns canonical window decisions, and (except permanent broker shortcuts) decides whether ordinary key presses reach clients; consumed releases still report to policy.
- **Keyboard & LEDs:** Broker compiles/announces one seat-wide XKB keymap. Manifest, Restored declaration, and `ConfigureKeyboard` carry the same complete `KeyboardPolicy` (rules/model/layouts/variants/options/repeat). Compilation runs before touching the seat: failure keeps the entire old configuration; success updates all Wayland/X clients; startup/recovery installs before keys; unchanged policy preserves active group; shell repeats share the schedule. XKB indicators drive physical LEDs across replacements/resume: input thread retains the mask and repeats nonzero restores over subsequent seconds because kernel-equal writes can be lost before device reset; startup/resume drain queued input; independent control seats never change physical indicators. Default layout precedence: saved choices > explicit `XKB_DEFAULT_LAYOUT` > data-only `/etc/default/keyboard` > localed > US fallback with diagnostics (on invalid/missing). Lock chooser (keyboard button/F9) offers saved/host/US recovery layouts: choosing cancels credentials/partial input, survives locked reload, never changes preferences, ends on unlock, and keeps chooser keys away from credentials/clients.
- **Cursors:** Shape/surface identity and buffer lifecycle are broker facts; drawings, mandatory span fallbacks, precedence, and hide permission remain generation policy. Managed Xwayland translates standard XFixes names/aliases to the same cursor-shape protocol without app rules; unnamed/custom cursors use the generic pixel surface.
- **Typed capabilities:** Cover displays, declared app launches, session/power ops, credentials, clipboard/conversions, bounded captures/jobs, background halves, window actions, session inhibitors/participants, offered surfaces, and source-aware picking. Broker authenticates bounded callbacks to the exact active worker and derives delegated launch identity itself. A client-declared press trigger may retain a primary press from focus/grabs/policy and report it only to that client, allowing **Point at...** without closing menus.
- **Session lock:** Logind Lock raises protection without powering displays off. Unlock is only a request while the generation declares its exclusive lock screen (which sets logind's locked hint); policy decides whether to lift it. SwitchUser uses the originating display manager only while locked and available. Lock belongs to the session, not the generation: broker raises the same protection before restoring any generation without its predecessor's exported state (failure recovery, Super+W after failure, failed-worker restart) while the adopted scene shows the lock screen, and whenever it does not adopt an answer that would show the lock screen (refused, stale, or failed) — so a decided lock is never dropped, the replacement must bring its curtain, and unlocking needs the password as after suspend; only a generation dying before answering takes that request with it.
- **Semantic inventory:** Uses provider roles/labels/regions/compiler-stamped sources; broker supplies identity, bounds, coordinate translation, and mediation; generation aggregation/correlation migrates. Native provider-v4 apps enumerate explicit controls/dialogs/file panels and app-owned state in bounded UTF-8 chunks; opaque viewports stay point-only. Results are diagnostic snapshots, not accessibility trees: complete/truncated/unsupported/unavailable status makes missing evidence unknown; claim absence only from complete evidence. Mutator handles are fenced to grant/guest/broker/revision and reconfirmed via pointing before ordinary input, never direct control calls. Relay is stable; policy/selectors remain replaceable.
- **Power & clipboard reads:** Courteous logout/restart/shutdown is generation policy (close windows, query/end participants, honor inhibitors, finish recordings; Wait/Cancel/force). Saved Super+Escape policy: Ask (also over lock), Immediate (emergency poweroff without notification/inhibitors/wait), or Off (consume without action). Clipboard reads pick the first requested type offered and complete (possibly empty); field/key behaviour stays policy.

## Launch frames and kept typing

- **Launch frames (`desktop/launch_placeholders.rs`):** With `LaunchApplication`, generation draws an inert named launch frame at the expected window rectangle, rendered by the broker as ordinary shell art. A generation serial + low-8-bit desktop in `launch_context` correlates its first placed window and exit event. Frames claim pointer/picking as `launch_frame` (blocking click-through) and end on window/launch completion, desktop change, lock, or `LAUNCH_PLACEHOLDER_PATIENCE_MICROS`. None are created for background, noninteractive, known-windowless, or already-running programs; web addresses handed to the file opener name no program and get none while any `x-scheme-handler/http(s)` entry has an open window or a browser frame already waits.
- **Motion & external apps (`desktop/shell_motion.rs`):** Frames start the window's `window_open` (transition, effect, sound) on a presentation track. Its replacement window inherits that track and continues opening while the frame fades/moves into it on `launch_outline` (instant-appear themes replace immediately, moving only the outline if placement differs). Frames ending without a window exit on `window_close`; themes author no separate launch-frame motion. External frames use remembered durable sizes and ordinary placement; wrong guesses show the real window immediately (outline travels onto it, or frame fades/travels under themes with a window-opening transition). Timed-out programs are remembered as windowless. Frames take focus only for known or desktop-sized windows.
- **Kept typing (`keyboard_hold`):** Names one launch context; unconsumed nonpermanent keys stay only in broker memory until that launch's showable first placed window holds focus and has a keyboard object, then deliver in order with original modifiers. Discarded on withdrawal/replacement, `MAX_HELD_KEYS`, `MAX_KEYBOARD_HOLD_MICROS`, keymap change, keyboard removal, or protection (holds refuse under protection). Never logged, measured, migrated, or exposed to generations. Allowed only for manifest `type_ahead=true` apps whose first window always accepts typing; never external programs.

## Claimed pointer buttons, a held pointer, desktop scrolls, and returned clicks

- `claimed_pointer_buttons` excludes left, routes matching presses/releases only to policy, and retains press ownership after claims end. `ReturnPointerClick` returns the newest retained press/release once over its original canonical window via ordinary popup/intent routing (voided by later presses, lock, or VT departure; policy cannot invent clicks).
- `pointer_hold` names a shown window: while over it, client motion/enter/leave, relative motion, and buttons stop while shell pointer and policy still track movement; release reroutes normally. Protection drops holds; failed generations ignore claims/holds.
- `ScrollWindow` sends one continuous logical-pixel axis frame only to the pointed surface of its named window. Button choice, gesture timing, speed, and appearance remain policy.

## Claimed touchpad swipes

`claimed_swipe_fingers` lists distinct counts 3–5. Libinput swipes starting with a claimed count reach no client: begin, updates, and end go only to the generation as `DesktopEvent::TouchpadSwipe` (touch-clock timed), wherever the pointer stands. Unclaimed swipes and all pinches keep ordinary client routing. Failed generations ignore claims; protection ends an active claimed swipe with a cancelled end. Actions, thresholds, and finger-following presentation remain policy (`desktop/touchpad_gestures.rs`, `desktop/window_bend.rs`).

## Borrowing the pointer from a program holding it

`pointer_borrowed` temporarily lends an existing lock/confine to desktop tools (chosen by generation). Broker lifts constraints, freezes the program's motion/enter/leave/relative delivery, and claims buttons, scroll, and gestures without notifying it of release; new holds refuse. Ending borrow restores original position/constraint only if the program still holds it and retains keyboard focus. Protection or failed policy stops lending.

## Declared clipboard conversions

- **Conversions:** Bounded declarations specify source/target media types, a registered noninteractive app + argument values, deadline, and byte limit. Derived targets are offered only when a source exists and the original selection lacks that target. First demand runs the app (source stdin, bounded stdout) and caches the result across all declared targets for that exact selection. Failure/timeout closes the reader rather than hanging; concurrency is bounded. Outcomes name type/selection, never content.
- **OCR:** Produces `application/x-seeddesk-picture-text`, never `text/plain` ([APP_TEXT_FROM_PICTURE_HARDENING.md](APP_TEXT_FROM_PICTURE_HARDENING.md) covers helper hardening and large pictures). Opted-in text destinations prefer real text, then OCR; original images remain available. External text-only fields must opt in or receive text copied from Notepad. Shared across all clipboard routes: X11, `ext_data_control_v1`, wlroots `zwlr_data_control_manager_v1`, and generation reads. Conversion/UI choices remain policy.
- **Data-control & foreground access:** Data-control clients read/set selection only while the person works in their own launch (`worked_in_launch`): the keyboard-focused window belongs to that launch (`transfer_principal`), or shows its hosted content — in which case the host window's own launch does not count (`seeddesk-hosted-content-v1`, `wayland/hosted_content.rs`). Hosted content takes both launches' word: one client lends it for an unguessable token; the other binds that token on its toplevel (ending with either object, the surface, or the surface naming something else). X selections, foreground authority for a launch's helpers, and the front-named launch follow the same rule. Otherwise requires `LaunchApplication.clipboard_without_focus` (recorded per launch by broker, never inferred; set by generation for saved commands run without a terminal). Refused clients receive no change notices or offered forms: a device gets one empty selection on creation, and the current copy once its client may read it and has not yet been shown it (`WaylandState::deliver_clipboard`, once per loop turn); reads through older offers close empty and copies cancel. Only the X server of the launch being worked in is told of a copy (another is told when its launch becomes that one). Connections of no launch are refused.

One bounded generation wakeup reports monotonic elapsed time and cancels while generation/session/VT is inactive.

## Clipboard history

- **Broker storage & hard exclusions (`wayland/clipboard_history.rs`):** Broker keeps earlier copies (only it holds every form's bytes) for exactly the forms automatic backup reads (`clipboard_backup_mime_types`), so copies offering `x-kde-passwordManagerHint` are never read. Non-widening broker rules: never record while the copying client's active text-input field declares password, PIN, sensitive-data, or hidden-text content (`TextInputHandle::active_content_type`), or while the lock screen stands or protection is required.
- **Policy (`ClipboardHistoryPolicy`):** Controls retention count (`keep`) and excluded program identities (case-insensitive match against authenticated registry id or focused window's declared app id/X11 class). Manifest declares default, `Restored` effective, `ConfigureClipboardHistory` updates; active worker answers which is in force, so reload and rollback carry it without separate application.
- **Persistence & disk bounds:** Current clipboard stays in memory; replacement settles it (real copy writes to disk; owner clear, empty copy, or identical bytes drop it so password managers clearing their own copies leave nothing). One writer thread publishes each copy by rename as a directory under `runtime/data/state/clipboard-history`; startup reads records back, removes interrupted leftovers, and leaves unreadable entries untouched. Disk capacity bounds retention, never a fixed byte cap (DESIGN_PHILOSOPHY's rule against fixed limits on the person's content): kept copies hold ≤ 1% of the history filesystem size (`f_blocks × f_frsize`, measured on open and each prune, summed over record form lengths) besides `ClipboardHistoryPolicy::keep`, oldest forgotten first. Copies exceeding the whole budget stay in memory as current clipboard without writing and leave history once replaced. Before each form, writer `fstatvfs`es the partial directory and refuses the copy as `ClipboardHistoryFailed { SaveFailed }` if writing would leave < max(1 GiB, 2% of size) available.
- **Protocol & UI:** `DesktopState::clipboard_history` is the broker-owned account (newest first, bounded previews, no generation edits), announced by content-free `ClipboardHistoryChanged`. `RestoreClipboardHistory` serves kept files positionally; `ForgetClipboardHistory` removes entries. Generation shows them under Start menu's Clipboard heading (Super+V); Settings' Clipboard page edits preferences via the `clipboard_history` service.
## Third-party desktop tools

- **Ownership:** Broker owns protocol objects — window lists (`ext_foreign_toplevel_list_v1`, `zwlr_foreign_toplevel_manager_v1` v3), layer shell (`zwlr_layer_shell_v1` v4), and screen copy (`ext_image_copy_capture_manager_v1` with output/window capture sources, `zwlr_screencopy_manager_v1` v3). Generation policy owns access, placement, and keyboard choice.
- **Connection attribution (`wayland/client.rs`, `compositor::headless::launch_sockets`):** Globals expose only to launch-accounted connections. `WaylandSocketOrigin::Launch` (launch's own socket) attributes to that launch regardless of connecting process; the account socket attributes by direct process ancestry. Process groups are never Wayland evidence (any broker-session process can join any group in it).
- **Access & prompts (`wayland/desktop_tools.rs`):**
  - `LaunchApplication.desktop_tools` (per-launch like `clipboard_without_focus`, never inferred) grants all three families; generation sets it for saved commands without a terminal and Startup Applications entries the person marked a desktop tool outside a terminal.
  - Other launches ask once per tool family via `DesktopToolRequest` in `DesktopState.desktop_tools`, answered by `AnswerDesktopTool` until launch exit. `DesktopToolOwner` carries `launch_context`, so generation keeps startup-entry answers per entry in `PersistentState.autostart_tools` and auto-answers later prompts (`settle_startup_tool_answers`).
  - Naming (`desktop_tool_owner_name`): launches generation started for a desktop entry show its Name and id in question and indicator; unnameable generic launches read "Unknown application"; window title appears only on its own line as the title.
  - Pending: list sends nothing, panel neither reported nor configured, copy told no buffer. Refusal: finishes list (deferred to next loop pass because wlroots `finished` destroys its object), closes panel, fails/stops copy. Generation asks on camera consent route (`camera_consent.rs`, Exclusive plane).
- **Window lists (`wayland/window_lists.rs`):** Fed from canonical mapped windows, diffed every loop pass while bound (title, client app ID, activated, maximized, fullscreen, display, parent). Taskbar requests use existing routes: activation events, `record_window_state_request_for`, `request_close`.
- **Layer shell (`wayland/layer_shell.rs`, `layer_panels.rs`):**
  - Inlay record carrying `LayerFacts` (shared commit, frame-callback, scale, capture handling). Generation answers `DesktopLayerSurface.placement` and `focused_layer_surface` (validated like inlays); broker configures only allowed, placed panels.
  - Stacking/hit-test: background/bottom under all windows; top over windows under Chrome art; overlay with inlays; none ever over Modal, Inspection, or Exclusive scenes.
  - Input/popups: panel popups dismiss immediately; no panel holds keyboard under Exclusive scene or lock; focused panels get physical keys via seat focus; virtual-key routing targets windows only.
  - Policy (`layer_panels.rs`): anchors inside display minus SeedDesk's bar and earlier reservations (full display for negative exclusive zone), feeds reserved edges into `work_area`, hides top panels on fullscreen-covered display, gives keyboard to newest shown exclusive-keyboard top/overlay panel or pressed on-demand panel.
- **Screen copy (`wayland/screen_copy.rs`):**
  - Composes application capture scene (like portal capture) into client's own `wl_shm` buffer (XRGB/ARGB/XBGR/ABGR 8888; no dmabuf), completing on source display's next refresh (wait-for-damage copies after client's first finish only at page flip). Nothing copies while either scene plane is Exclusive.
  - Any copying connection is a `ScreenCopier` until disconnect; generation shows it with portal sharing indicators.
  - `StopScreenCopy` stops the program: every copier of its launch fails copies, launch's screen copy withdraws even from `desktop_tools` (asks again), and generation forgets startup entry's kept screen-copy answer. Locking stops every copier's connection.
- **Headless coverage:** `compositor::headless::desktop_tools`.

## Questions about a link on an opened path

- Broker holds any sandboxed launch whose opened path traverses a link root did not place (`ask_about_open_path_link` in `lifecycle.rs`), publishing `OpenPathLinkQuestion` in `DesktopState.open_path_links` (not generation-editable); `LaunchWaitsForAnswer` retires the launch's frame. Max 8 wait (oldest given up).
- Generation asks on camera consent route (`camera_consent.rs`), shows both paths whole via `OpenPathLinkQuestion::shown_path`, and offers **Open** only when both fit.
- `AnswerOpenPathLink` ends it: on yes, launch re-prepares from the app as registered then, re-asking if the path now leads elsewhere. Headless: `compositor::headless::user_applications`.

## System PolicyKit authentication

- **Agent & isolation:** Active generation registers one system-bus auth agent for the real logind session. Workers inherit account broker's cgroup; exact-active-PID service auth prevents candidates registering during validation.
- **Verification & secrets:** Agent verifies PolicyKit's unique owner, bounds values, records subject start time, prefers signed-in account only if offered, and sends account + cookie via installed PolicyKit helper transport. PAM conversation stays in worker; method completion lets helper's independent result decide authorization. Only nonsecret prompt metadata crosses broker; delegated identity comes from live kernel UID/launch ancestry, not names/details. Credentials submit via wiped local buffer directly to helper (pasted credentials arrive first through ordinary clipboard reads) and stay out of saved state, diagnostics, and captures. Approved streams continue with underlying scene while prompt/input stay private; lock retires portals first.
- **Limits, reaping & reload:** Max 1 active + 8 distinct FIFO waiting conversations (excess/duplicate cookies refuse). Cancellation, authority replacement, exit/PID reuse, socket loss, timeout, and session exit reap helpers. Lock cancels active work and refuses waiting work. Reload closes active service calls before export (failed preparation closes newly arrived calls too); success destroys old queued work, and new worker discards serialized prompt metadata and registers after acceptance. Broker-owned clients/private buses survive.

## Application capture and file portals

- **Desktop intent:** `RetainDesktopIntent` preserves correlated deliberate-local-input evidence for async policy (max 8 refs) without renewing its original 5s deadline. `WithDesktopIntent` consumes one ref for exactly one launch or service event (nested/batched/synthetic/token requests refuse); worker birth, input epoch, and unlocked state must still agree; refusal consumes it too; wrapped executable refs validate with the whole proposal. Proof/refs never enter canonical or migrated state; idle history creates no timer; policy rechecks source/action/recipient before redemption.
- **Private session bus:** Each launch's session-bus holder binds exactly one private filesystem listener (overriding stock listeners, keeping distribution auth/policy includes) and removes its socket post-shutdown only if type/device/inode match; unconfigured launches get a new private directory. Bus follows descendants (including detached): remains after declared process exit while an outside-service-group process inherits its address; protected `/proc` callers also resolve via authenticated bus PIDs. Services/desktop observers cannot retain their own bus forever; shutdown is the final boundary.
- **Portal & relay:** Unprivileged portal implements Settings, Inhibit, FileChooser v4, ScreenCast, RemoteDesktop v2, Request, Session, and Screenshot v2/PickColor; D-Bus parsing, Documents calls, and FD transfer stay there. Bounded credentialed `SOCK_SEQPACKET` relay carries typed policy; kernel peer/sender ancestry must agree on launch scope (missing ancestry uses generic wording with exact process/launch scope). Caller labels, parent strings, handles, and tokens never authorize; bounded sanitized kernel executable descriptions may explain who asks, never serve as identity/policy inputs.
- **Relay limits & subscriptions:** Relay allows 16 finite policy calls + 16 queued complete packets (excess closes; progress retains admission). Passive `EstablishDesktopServiceSubscription` owns a separate exact-socket lease with no unused FDs; cancellation, owner exit, invalid/undeliverable messages, or exhaustion close only that stream. Startup reads `~/.config/seeddesk/desktop-service-subscriptions` (absent = 256; else regular ≤64-byte positive integer with optional newline), fitting half available FDs minus reserve of 66; invalid config refuses startup, changes require Restart SeedDesk. Idle lease: one socket + small record (no body/worker/userspace queue); kernel send budgets ≤130 KiB each (32.5 MiB default, allocated as queued; final packet/socket overhead may exceed accounting); full sockets close instead of blocking input. Compatible reload pauses subscriptions, restores one at a time over ordered stream, requiring establish for same ID with fresh initial message (idempotent establish resumes without another lease; progress does not). Unsupported streams close post-response; failure ends transports before recovery; cancellation records cannot resurrect them.
- **[Remote assistance](REMOTE_ASSISTANCE.md):** Requires fresh local consent. Policy chooses devices/video; broker owns bounded authenticated source-tagged input; public libeis/D-Bus adapters remain unprivileged. Compatible reload preserves grants/held inputs. Lock, seat/endpoint/owner loss, display geometry/keymap change, or required capture ending revoke synchronously; physical presses revoke before routing; `InputAccess.local_only` revokes grants. Injected input creates no physical intent and cannot invoke VT/reload escapes or answer protected prompts.
- **FileChooser:** Validates complete OpenFile/SaveFile/SaveFiles shapes, then opens shared File Explorer panel (worker never browses) and stats confined program's chosen paths (`chooser_walk.rs` link walk) only on its own walk thread, never the draw thread. Shared `seeddesk-ui` owns glob/MIME/suffix models. Launch-only `SEEDDESK_DESKTOP_REQUEST` ticket binds first authenticated chooser launch (claims from another launch refuse). Answers must match counts, absolute paths, offered options, SaveFiles names, and actual overwrite destination; portal later opens and revalidates paths.
- **Foreign parents & dialog hints:** Broker-owned, not generation-editable, survive either reload outcome. Caps: 64/client, 256 overall, 256 active relationships; revoked/refused objects become inert, invalid handles aren't retained, stale destruction cannot clear newer assignments. Policy owns placement/focus/workspace; late children follow parents without desktop switches or recentering placed windows. No desktop-wide modality or X11 forwarding; foreign edges never authorize Take Over.
- **Portal parents & file questions:** Parents must match handle, application, and exact instance (missing/revoked handles may be unparented; cross-launch handles refuse); visibility is policy, not caller identity. Launched file questions are separate windows surviving parent unmap/disappearance; request, owner, raw folder, ticket/claimed launch, and remaining claim timeout migrate (impossible tickets refuse; failed reload leaves standing requests). Lock, caller/chooser exit, Request.Close, transport loss, or claim timeout retire them and close any orphan chooser. Print remains an overlay ending with its parent.
- **URIs & Flatpak grants:** Native replies use exact percent-encoded file URIs. Flatpak identity comes from kernel PID + protected `/.flatpak-info`. Distribution Documents/permission-store helpers receive no-follow FDs and persistent AddFull/AddNamedFull grants, returning `/run/flatpak/doc` URIs when a grant is needed; each FD-bearing call reauthenticates helper executable/domain and targets its unique owner. Preflight requires these immutable services; holder starts and authenticates both before the app in the bus daemon's separate process session. Provisional grants commit only after exact launch-bound liveness verification and bus delivery; lock/suspend withdraw completion; close, owner/bus/caller loss, policy failure, or unflushed reply revoke only additions from that unfinished request.
- **Capture & sharing:** Policy owns capture sessions, fresh pickers, ownership, indicators, and Stop; persistence requests get fresh consent and no restore token, except ScreenCast [remembered screen sharing](REMOTE_ASSISTANCE.md#remembered-screen-sharing). Sources: exact monitor geometry/identity or isolated canonical windows with chrome/popups. Broker renders raw frames only to bounded FDs; capture records carry identity, geometry, and status; pixels stay out of desktop JSON and content-free diagnostics; caller executable descriptions are consent-only, excluded from performance records. Approved sharing starts private PipeWire/WirePlumber/video production, returning preconnected remote FD + node ID/serial. Paced timestamped RGBA uses normal SPA buffers (slow/disconnected consumers drop frames without blocking scanout; no mic/audio); composition omits portal/credential surfaces and includes cursor only on request. Monitor streams follow desktop switches; isolated windows stay shareable on inactive desktops without overlap. Screenshots use exclusive no-follow mode-0600 files in caller's private runtime.
- **PickColor:**
  - Single attended encoded-sRGB `(ddd)` in [0,1] (no alpha, image URI, or remembered grant). Native local Begin freezes public composition without cursors/drag icons; overlaid picker is never sampled. Pointer/arrow native-pixel steps, Tab between unique source outputs, and fresh confirmation select; Escape/Cancel disclose nothing. Native button provenance and positive physical-modifier keyboard receipt are mandatory (remote control, OSK/accessibility, and `remote:false` alone cannot consent; missing provenance = protocol error).
  - Source custody: upright dimensions, logical rectangle, scale, orientation, and exact `PhysicalOutputTarget` name/incarnation/capability revision/fingerprint (missing fingerprint ≠ wildcard); completion/reload recheck fresh inventory even post-encoding. Point must lie inside half-open logical rectangle; OutputGrid rounds/clamps source-local scale once, then arrows step native pixels; never remap retained pixels through a later layout. Mirrors sample unique source, excluding letterboxes/resampling. Value = final opaque SDR sRGB before monitor/night-light/display effects (untagged uses sRGB, no extra transform or HDR claim; see [DISPLAY_COLOR.md](DISPLAY_COLOR.md#source-aware-sdr-composition)).
  - Limits & checks: 1 color workflow generation-wide (separate from helper and generic held-frame limits), ≤2 min and ≤128 MiB retained raw sources. Only a bounded 1×1 PNG reaches private helper FD; temp files always removed and never returned. Broker rechecks source/geometry/admission after encoding; policy rechecks request/owner before delivery. `local_only` revokes grants from question admission (including background prompts); queued remote input cannot promote inner native provenance; cancellation never revives grants.
  - Reload & teardown: compatible reload preserves pending phase, frozen pixels/geometry, target/presses, owner/parent, and remaining wait (incompatible candidates refuse). Lock, VT departure, caller/parent/source loss, close, or timeout retire color work (late replies cannot rearm). Request.Close sends no Response; cancel = code 1, failure = code 2, never a color. Screenshot stays v2; surviving helpers retain compiled interface.
- **Request/session path history:** Public request/session paths remain exact one-use client token paths while the unique D-Bus sender exists (no session age/count quota or probabilistic token membership). Helper keeps ≤1,024 recent exact paths (one session admission may add a second path), spilling owner-scoped sorted runs to anonymous files in its cache filesystem (12 index/length bytes + path bytes/record; compaction temporarily retains old and new runs). Dedicated helper thread does indexed lookup (≤logarithmic records/run, never full-history scan) and streaming binary-level compaction with synchronous backpressure (no unbounded history-job queue); desktop/broker threads do no history I/O. Storage/thread failures refuse new handles explicitly while preserving existing exact identities. Unique-name disappearance reclaims that sender's cache/files; helper exit closes every anonymous file.
- **Capture migration, teardown & veiling:** Capture IDs/exact sources/owners/wire/indicators migrate with standing helper's PipeWire graph; compatible reload preserves consent/node/source (incompatible candidates refuse without disturbing it). Lock (before curtain), source/owner/bus/process loss, close/Stop, VT departure, and transport failure converge on idempotent teardown; unlock/VT return restores no ended approval. Consent questions/pickers end nothing: running captures keep composing `capture_scene` (never holds the question); only Lock, protection, sleep, and session end close them all. While an application share runs, `capture_scene` shows a veil and a notice that some question waits (never which); questions still revoke remote input grants (`InputAccess.local_only`).

### Capture admission and retained rendering payloads

- Capture denial preserves accepted scene/resources/clients/worker and reports retry guidance. Scratch grids retire after success/failure; temporary capture layers retire before encoded readback allocation.
- Physical scenes remain output-owned; raising limits does not repair proposal/adoption divergence.
- Headless regressions cover refusal, continued input/services, retry, withdrawn answers, and scratch cleanup. Client protocol-object lifetime is separate; see [Display color](DISPLAY_COLOR.md).
## Application registry

Launches resolve opaque IDs via the active registry. Specs declare an exact absolute system
executable or bundled artifact, arguments, working-directory policy, bounded environment, and named
byte parameters—never shell commands. Undeclared or missing required parameters refuse the whole
launch; absent optional values omit their entire argument/environment entry.

### Desktop identity and activation

Broker-fixed app/login env (unoverridable by specs) sets `XDG_CURRENT_DESKTOP`,
`XDG_SESSION_DESKTOP`, and `DESKTOP_SESSION` to `SeedDesk`, plus `XDG_SESSION_TYPE=wayland`.
`GNOME_DESKTOP_SESSION_ID=SeedDesk` routes xdg-utils 1.1.x fallback opens to GIO without
advertising GNOME or changing menu/portal identity. SeedDesk's opener handles D-Bus associations
itself to preserve activation data.

Start-menu visibility parses case-sensitive `OnlyShowIn`/`NotShowIn` escaped lists (including final
separators/empty values): `OnlyShowIn` defaults hidden, `NotShowIn` shown; disjoint lists may
coexist. Duplicate keys, bad/dangling escapes, and contradictory names fail closed.
`Hidden`/`NoDisplay` remain independent; no foreign desktop alias is published.

`xdg_activation_v1` desktop-focus tokens require recent physical input delivered to the focused
requesting surface, matching seat, client, and authenticated launch. Bounded random opaque
short-lived tokens are consumed before target checks (preventing retry/replay); diagnostics record
rejection classes only, never tokens or app text. Newly issued service-launch tokens name an exact
pending authenticated request: focus and fresh unused physical input are captured before reply,
minting a token only when the child starts.

Interactive launches scope tokens to the registered app, exact desktop-file ID, or
broker-authenticated system MIME handler (system-selected scope goes only to the resolver launch).
Bus holders strip activation vars before bus start and pass them only to the declared process;
native frontends strip them before first-surface redemption or handing a newly requested token to
one child. For valid `DBusActivatable` entries, D-Bus activation ignores `Exec` and calls the
case-preserving app's `Activate`/`ActivateAction`/`Open` with `activation-token` and
`desktop-startup-id` (bounded private-bus scan reuses existing instances; else ordinary service
activation starts one). The session-bound opener validates bounded regular desktop entries and MIME
associations; non-D-Bus opens run `/usr/bin/xdg-open`, restoring activation vars only for that
child.

Broker emits canonical activation/arrival events; generation chooses focus/stacking. Current
Windows-style policy lets the active program and what it starts come forward; other arrivals stay
behind and signal attention until selected. Foreground evidence includes shell launches,
focused-family dialogs, same-connection declared toplevels, X11 on the focused launch's server,
authenticated service launches, and valid tokens (token-dropping Wayland children receive
attention). With no focused window, new windows may focus; within-family arrivals keep natural
front position. On the active desktop, valid activation restores/raises/focuses even before first
draw; locked or other-desktop windows receive attention. Bounded attention/focus state survives
accepted/refused reloads without replay.

X11 `_NET_STARTUP_ID` uses the same redemption checks; missing/invalid IDs have no force-focus
path. Each X server gets adopted managed stacking (shown windows ahead of hidden desktops) while
unmanaged menus/tooltips/drag icons keep client order, matching compositor pointer routing.

SeedTerm's optional path and bounded JSON argument-vector slots implement Open Terminal Here and
`Terminal=true` without shell construction; its private X server and descendant-aware bus holder
preserve launch namespace/lifetime. Broker only prepares argv/environment and owns authenticated
processes—no terminal/app/shortcut-specific launch branch.

Registry entries may declare a background half (manifest/catalog policy chooses entries; broker
owns lifetimes): one per session, same recipe without an unused Wayland socket, restarting
unexpected exits while leaving success or repeated immediate failures alone.

Repository apps are independently locked packages with declared
supply-chain/format/Clippy/unit/release-payload jobs and bounded build-ID probes. Catalogs carry
metadata/icons and combine with static generation entries; removing/replacing entries never stops
running instances. See [docs/agents/reference/APPS.md](APPS.md).

SeedDesk builds pinned Xwayland from sources/checksums and two patches in
`scripts/xwayland_server.py`: cursor shapes and `-handofffd` (adopts broker-accepted client sockets
under ordinary server access control; upstream's open-descriptor routine skips authorization),
distinguished from unpatched same-version binaries by a SeedDesk banner. Explicit synchronization
is required for repaint ordering on drivers without implicit fences. Installed protected artifacts
and startup validation select the server until session restart; missing/unusable/unpinned servers
disable X11 for affected launches with reasons (Wayland/session continue, no host-server fallback).
Stable changes are explorable via an exact clean `make vm-build` lab bundle, still requiring gate
acceptance and host restart after landing.

Every X11 launch gets its own server at `DISPLAY=:0`: broker owns session-view `/tmp/.X11-unix/X0`
and routes each client to the launch server of the client's (or nearest matching ancestor's)
control group. Servers bind their own `X<N>` in the session view with a machine alias; nested
containers carry their given filesystem socket. The session guard marks abstract numeric X
endpoints unavailable for filesystem fallback without affecting other Unix/network connections.
Same-UID processes remain one security principal (routing, not an application security boundary).

XRandR primary follows desktop selection before and after app start: repeated publication skips an
already-primary output (avoiding Smithay's idempotent `OutputUnknown`); changes publish and read
back synchronously (headless regression coverage includes repeat, clear/restore, unknown output).
Whole-number server scale stays fixed per launch for consistent Wayland-region input shapes; new
launches take new scale while existing windows rearrange/render correctly.

Drag/drop uses one unprivileged bridge per running X server on a broker-opened Wayland connection:
the pointed server's bridge receives ordinary drag and forwards XDND; missing/failed bridge
disables drag for that server.

Private-bus Inhibit/session-manager request handles and participants stay local; only bounded
machine-readable summaries from live producers of the tracked launch cross to broker-owned app
identity (never labels/reasons). Generation policy chooses query/wait/cancel/override/session
directives.

### The user application layer

Broker persists one source-independent catalog/executable layer over the generation catalog at
`user-applications/` beside `SEEDDESK_DESKTOP_STATE`. `layer.json` stores `RepositoryApplication`
entries with build identity and one `executables-<uuid>/app-<id>` directory.
`src/compositor/applications/user_layer.rs` implements ownership/real-directory, identity, race,
and atomic-publication checks. Unconfined account code can write it; source sandboxes cannot.

Only a missing document initializes an empty writable layer; unreadable/unsupported documents
preserve every file, start with generation apps, and refuse layer reads/updates. Cleanup of
unreferenced versions runs only after successful read. Startup copies/probes executables in their
launch paths, journaling and omitting unusable entries without blocking login. Every later registry
transaction reapplies the layer.

No layer entry may stand in for SeedDesk's own applications (started by system flows, authorized by
services via ID): entries with a static-generation ID, an unattributed (built-in) catalog entry's
ID or case-insensitive title in any language, or declaring `unlisted` refuse beside that
generation. Co-developed entries take built-ins' file claims; external ones keep only what
[ASSET_REPOSITORIES.md](ASSET_REPOSITORIES.md)'s user-layer rule leaves. Layer entries replace by
ID or hide by title only preview-brought repository catalog entries (`repository` set), leaving
them underneath so removing the layer entry restores them. Duplicate layer IDs/titles/claims refuse
the whole change. Exceeding `MAX_REPOSITORY_APPLICATIONS` or `MAX_APPLICATIONS` sets the layer
aside without refusing a generation. Refused and set-aside entries stay installed, journaled, and
eligible for later generations.

Explicit repository previews use `activate-scoped-apps` (control v7), checking each named
persistent absent/build/build-input identity before preparation and commit; static IDs refuse. Only
named IDs are suppressed during composition (bounded, including removals); all persistent
executables stay linked with document/install record unchanged, and effective
metadata/claims/builds must exactly match the preview. Later scoped previews supersede tokens;
affected persistent changes or generation-only previews end suppression and invalidate tokens at
registry commit even if persistence then fails (unrelated changes retain them). Full/canonical
activation or broker start clears the map; refused preparation changes nothing.

```sh
seeddeskctl update-user-applications \
    --catalog /absolute/catalog.json \
    --application sketchpad=/absolute/seeddesk-app-sketchpad \
    --removed calculator
seeddeskctl user-applications
```

The catalog lists exactly installed/replaced entries with matching executable build IDs;
removal-only updates omit it and require installed IDs. Replies are `user_applications` with
ID/repository/build_id/build_inputs/laid_over/preview_suppressed (`build_inputs` always present:
known job key or null). Suppression differs from capacity exclusion: installers retain offered
state while suppressed.

Desktop-user peer credentials authorize these unattended operations. Mutator's repository installer
changes only its owned entries; Settings' **Remove** and **Add** also change owned entries, only
those of an unlisted repository. Armed/preparing registry changes refuse; reload supersedes
preparation, allowing retry. A worker copies/probes/stages a complete layer; the loop restores the
worker under the composed catalog, atomically switches the registry, then renames the saved
version; directory flush and old-version cleanup run off-loop. New refused entries refuse the
change with one `user application "<id>" may not stand beside SeedDesk's own applications: <why>`
line each; new set-aside entries refuse it too. Precommit failure preserves the active layer and
registry; postcommit save failure keeps the live update and reports persistence is not guaranteed.

Layer changes preserve generation candidate/build and unrelated activation tokens, but end
bundled-replacement confirmation. Running instances retain old registry leases; changed executables
affect future launches.

Without Mutator, broker (`src/compositor/applications/repository_listing.rs`) withholds entries
whose `repository` is absent from `~/.config/seeddesk/app-repositories.json`, plus external
entries outside what the person approved: laid only while catalog declarations stay within that
app's `~/.config/seeddesk/app-repository-approvals.json` entry and the record matches the list's
`approved_commit` (`seeddesk_asset_approvals::installed_build_may_run`, whether `build_id` is that
commit or an older build kept while it builds)—so an unreadable record withholds all external
entries, and nothing lays while no commit is approved
([ASSET_REPOSITORIES.md](ASSET_REPOSITORIES.md#trust-external-and-co-developed-repositories)).
Broker reads approvals solely via `seeddesk-asset-approvals`, reading list and record at session
start, on `~/.config/seeddesk/` changes (inotify on that folder alone, or `~/.config` until it
exists), and before every layer change. Withheld entries stay in the layer/document with probed
executables and `laid_over=false`, excluded at every lay site (start, activation, preview, layer
change) like preview suppression. List changes re-lay the current layer via ordinary catalog commit
once no reload or registry preparation is in flight, retrying after 30 s on failure. Installing an
unlisted repository's entry refuses. A missing list lists none; an unreadable or newer-schema list
withholds nothing, treating every repository app as external (none takes a file claim from another;
each lays with external trust). Background halves record their start repository: a now-withheld
half has its process group killed, is reaped without a crash incident, and is not counted as an
ending; other running instances keep their processes.

Asset-repository entries with a background half and a build-input key start that half only once the
guardian confirms its build targets the running broker's SeedDesk build. `current-builds.json`
beside `layer.json` records, for one broker build, each confirmed entry's key and each failed
rebuild notified to the person; another build's record confirms nothing, so starting into a new
build holds those halves (journal `background_halves_held`) until `confirm_user_applications`
(`seeddesk`, `current` ID→key, `failed` IDs) confirms them. Broker refuses confirmations judged
against another build, ignores keys not matching the installed entry, and returns the layer. A held
failed entry raises one `OperationalNotice` per entry and broker build. A new key from a rebuild
waits for its own confirmation; an already-standing half keeps running. Window launches are never
held (the person asked for them; an incompatible build ends once with one notice instead of a
restart loop).

## Publication

Canonical `make check` runs unproved jobs, builds the complete runtime, publishes one generation
bundle, and atomically advances the candidate without activating it. After fast-forward landing,
the manager publishes the exact retained runtime via its matching retained controller under the
canonical-operation lock; recorded publication errors retry on a later landing or canonical check
without reopening that landing.

Bundles at account `runtime/staged/bundles/<SHA-256>` hold exactly `seeddesk-desktop` and
`applications/`. `generation_bundle.rs` owns layout/content identity and contract token, reported
by the controller via `--seeddesk-generation-bundle-version` and compatibility identity; Mutator
refuses an unexpected predicted bundle ID. Each executable carries its own build ID. Publication
privately copies/probes/validates manifest, artifact set, build IDs, types, and digest, then
renames the complete durable bundle. Newline-terminated `runtime/staged/canonical` selects
canonical; preview publication never moves it.

The published catalog is a collected source cache: canonical retains its current source, and
installation holds its transaction lock through commit/readiness/rollback. Installed runtimes,
retained predecessors, accepted builds, and active app registries own independent copies, retaining
no bundles by identity alone.

`generation_bundle::lifetime::CatalogLease` holds shared `.bundle-lifetime.lock` from before
source resolution through the last read: control admission holds one while activation waits, the
snapshot worker through copying, full-generation Try across publication/activation (republishing
accepted artifacts every attempt), and merge recovery through promotion (republishing each
attempt). Approve confirms the active snapshot without needing the source; remembered content IDs
retain no historical entries.

Collection takes the installation lock, exclusive catalog lease, and nonblocking launcher
publication lock, rechecks canonical/immutable metadata, journals and renames unreferenced bundles,
then releases locks before unlinking payloads outside the candidate namespace; live reader/handoff
leases prevent retirement. Authenticated `bundle_lifetime` binds support to the running broker's
actual catalog inode; older brokers disable collection until **Restart SeedDesk**, even if
canonical cleanup scripts advanced. See
[cache maintenance](CACHE_MAINTENANCE.md#published-generation-bundles) for bounds, retry, and
recovery.

Mutator gates retain exact clean-commit receipts. Built full-generation previews use protected
runtime snapshots; registry previews use protected copies of accepted app payloads, catalogs, and
theme deltas (no bundle). A separate accepted VM composition may overlay built-in apps on copied
canonical runtime; Try never reads it. Only the person's **Try this version** activates previews.

Registry previews replace/remove changed entries. With on-demand builds, accepted unbuilt payloads
first offer **Build preview** (already-built/removal-only ranges skip it; disabling on-demand
builds keeps eager preparation). Generation-only apps use `activate-apps`/`activate-app-builds`;
configured-repository apps always use scoped activation with exact persistent identities. Mutator
computes capability/ownership refusals off its UI thread per accepted commit/broker, disables Try
with a reason, and rechecks at press—never falling back to unconditional overlay; Shift retains
Merge untested.

Full-generation previews stage repository payloads/catalogs at
`target/seeddesk-app-preview-repositories/` and freeze them into the accepted proof: activate
generation, then scoped replacements/removals against its exact candidate/build/token at admission
and commit. Any intervening activation (even same build) stales that overlay; refusal changes/rolls
back nothing later and never auto-retries. Approve needs both steps to succeed. Stable-boundary
ranges cannot preview.

Literal lowercase `.md` paths do not affect mixed-range preview classification. Nonempty
Markdown-only ranges gate mapped jobs (possibly none), accept their exact clean commit without
runtime handover, and offer **Merge documentation** (never Try). Retained VM runtime records its
actual source separately; the manager classifies/gates combined ranges itself and carries prior
runtime provenance through documentation landings. Markdown reached by the standing closure
(embedded by a program) is not documentation: it is a stable-boundary change offering **Merge
untested** and handing over one complete runtime.

`make vm-build` uses a separate diagnostic directory and always-unaccepted receipt—never read by
publication, proposals, or acceptance, only by the same exact clean commit's human-granted lab.

## Activation transaction

`Super+W` resolves canonical at activation time. Full previews name managed content IDs on the
desktop-user-only socket and cannot supersede pending physical canonical reloads. Preparation never
adopts candidate policy.

A bounded worker opens no-follow, copies/hashes/seals a candidate snapshot, and compares standing
bytes. After shortcut release, metadata contract preflight precedes candidate start: validate
API/schema/key/build, artifacts/registry, keyboard/libinput, and system executables; export
standing opaque state if available, migrate current canonical state, validate, activate
registry/policies, and stop the old worker. Snapshot copy/probes/comparison share one absolute
deadline (including startup/output collection). Session-lifetime copies skip durability sync;
publication bundles sync. Performance records expose these phases without changing admission.

Full reloads run in three phases:
- **Snapshot**: copies/seals the candidate off-loop.
- **Warm-up**: after shortcut release, starts the candidate on its own thread under the snapshot
  deadline with a first Restore (standing desktop) to prepare live session services while the
  standing generation keeps serving. Publishes nothing; failure refuses and keeps the standing
  generation; superseded/cancelled reloads drop the candidate once warm-up ends. App-only
  candidates skip warm-up. Events: `candidate_warmup_started`, `candidate_warmup_finished`
  (`warmup_ms`), `candidate_warmup_abandoned`.
- **Commit**: on-loop within the reload transaction bound (at most 2 s), sends a second Restore
  with current desktop state (capturing warm-up changes), validates, activates, and swaps.

Account installation separately stages/validates the complete runtime before atomic exchange, keeps
its predecessor through readiness, and leaves data outside artifacts. Account-owned bytes are
protected from source sandboxes, not the account. Before starting each broker, the session
supervisor empties `active-applications/` and `generation-snapshots/` so every start copies into
empty folders and nothing outlives a broker.

App-only Git ranges use direct registry transactions (no generation bundle or accepted-VM source).
Acceptance freezes affected executables/catalogs in its protected store while preserving
incremental outputs for future builds; Try supplies those retained inputs, affected IDs, and
explicit removals (shared `crates/apps/` changes affect all apps). Mixed ranges use full-generation
activation plus scoped repository overlays. Off-loop copy/probe precedes a short hard-linked
complete registry, standing-worker restore under the merged catalog, and one pointer switch;
byte-identical full-generation workers/static apps may use this optimization after normal bundle
validation. Running instances retain their directories; only future launches change (the person
closes/reopens apps to use them).

`seeddeskctl replace-bundled-applications` is a generic operator-only primitive changing executable
bytes only for existing bundled generation entries: refuses system executables, layer overrides,
bad/relative/nonregular paths, bounds, or mismatched build IDs; takes no catalog/policy and
adds/removes no identities. Every recipe sharing an artifact must name one source. Worker
copy/probe verifies exact inodes; one registry switch links those bytes. Failure removes only
uncommitted state; no running process is restarted, signalled, or retargeted.

Its `applications_replaced` response returns request, build, sorted app IDs, and a fresh token.
`confirm-bundled-applications` confirms that entire tuple only while that exact registry stands:
any later registry commit invalidates it (failed preparation does not), armed/preparing registry or
reload refuses it, and it never changes generation candidate/build/token or `confirm-active`.

Session registry copies are complete/probed without pre-switch fsync (restart reconstructs them;
writeback must not block the short loop deadline); initial unbounded preparation may sync.
Superseded directories stay leased until their last child exits. Preview cancellation works only
before commit begins; afterward wait for its definitive answer. Successful activation mints a fresh
token bound to candidate and build; Approve reconfirms exact identity.

## Failure and compatibility

Preparation, handshake, policy, registry, or migration failure preserves active canonical resources
and returns one structured rejection / typed preview error. An invalid active worker loses policy
control while clients, input, and the last valid scene survive. Optional bounded
`recovery_arguments` starts its recovery entry off-loop after reaping it, revalidating
protection/outputs/held pixels before activation while keeping registry/windows/apps. Recovery
changes the token (never approving under the failed worker's identity) and uses canonical/durable
state rather than lost opaque state.

Shipped recovery selects Original from another failed appearance, waiting within its startup
deadline for the preference lock, preserving other settings, notifying fallback, and preparing a
dormant Mutator investigation of the abandoned theme
([MUTATOR_WORKSPACES.md](MUTATOR_WORKSPACES.md#automatic-appearance-crash-investigations)).
Original refuses automatic self-recovery (bounding retries; a later deliberate choice may recover
again). Without recovery, reload/VT escapes remain available.

Generation-control messages require exact version equality: adding disjoint commands leaves
existing wire unchanged; changing existing messages advances it. Only read-only `broker_identity`
(used by `broker-identity`) bridges versions: on refusal, retry its fixed query once at the
reported nonzero version, require matching version and valid build identity, and stop before
installing on further disagreement. Mutating commands never negotiate.

One desktop contract exists without mixed-domain fallback. Broker/controller/manager or transitive
stable changes require whole-session restart; compatible generation policy may hot reload. API
epochs advance for wire changes and schema for canonical state changes, neither proving
compatibility. Mandatory `ContractKey` is a 32-byte digest / 64 lowercase hex manifest value
requiring exact equality, separate from commit/build/artifact identities.

Key producer and trusted revision inspection share `seeddesk-contract-source`
(`crates/seeddesk-contract-source/`): `crates/seeddesk-desktop-contract/`'s build script derives
the key from the checkout into `seeddesk_desktop_contract::current()`, while Mutator backend
derives it from a committed revision. Core holds only the `ContractKey` value type so no contract
input (including the lockfile) reruns core's build; only broker/controller, desktop, and Mutator
packages link the producer crate. Runtime carries only the key; inspection reads regular committed
blobs without candidate execution/build, caching bounded successful commit observations only.
Algorithm `seeddesk-desktop-contract-source-v6` hashes sorted length-delimited source records:
production protocol/local owners/reexports,
declarations/serde/codecs/validation/migration/constants/macros, producer/generated inputs, reached
package/features/library configuration, and locked production/build dependencies with features,
sources/checksums/edges, excluding comments, doc attributes, test-only items, and unrelated
lock/source inputs. Core production defaults stay empty (three test-only features only);
nonstandard producers and ambiguous/unsupported forms refuse rather than omit provenance. Literal
producer declarations and discovered rebuild directives remain distinct.

Known build producers are core's table generator and the key producer: their full production
scripts and locked build dependencies (including the normalizer's source) participate, plus core's
literal input declarations (generated `OUT_DIR` bytes do not replace those sources). The key producer
declares the walk's own inputs as its rebuild set, computed as it runs. Core reaches the toolkit
solely via `crates/seeddesk-ui-contract/` (no build script), so no font, shaping, or theme source
is a contract input. Other local build producers and computed input declarations remain
unsupported.

Conservative provenance is not semantic equivalence: reached implementation bodies may change the
key without wire changes. Extend the shared normalizer and deterministic fixtures before adopting
unsupported forms. Projection changes advance the algorithm ID, `DESKTOP_CONTRACT_ALGORITHM`, and
trusted-reader support, requiring coordinated restart. Older readers record no key for unsupported
algorithms; no manual hash or whole-commit substitute is allowed.

Before normal startup, metadata-only `--seeddesk-desktop-contract-key` runs on the retained
executable with bounded output inside the existing absolute deadline. `Hello` validates the
manifest, then `BindContract`/`ContractBound` must succeed. Startup/`Hello`/binding perform no home
adoption, warning/media work, discovery, or appearance initialization. Premature/duplicate
handshake, wrong key, or `Restore` schema permanently refuses the candidate. First bound `Restore`
performs live initialization; binding alone does not authorize service publication (see
[Accepted runtime service publication](#accepted-runtime-service-publication)). Reload attempts
cancel authentication; entering generation replacement also reverts active display trials.

`seeddeskctl desktop-contract` reads the authenticated broker key off-loop; controller
compatibility includes its compiled key. Frozen restart/identity queries retain shape. Receipts may
retain independently derived runtime keys; legacy receipts remain readable with source
compatibility recomputed. Claimed keys disagreeing with exact runtime source refuse. Mismatch
disables Try even when numeric epochs agree: Shift exposes Merge untested for the accepted commit,
then Restart SeedDesk after landing. Matching VM binaries do not prove host compatibility.
## Restarting the stable boundary from Mutator

Plain `make run`/`make run-fast` stop before building when root-work checks require installation/policy updates, naming the matching `sudo` command. On a host already in account mode, that `sudo` route runs only due root work with account-native compilation (no runtime build or launch); when current, it names the plain command. Spawner upgrades take effect in the running or next login, never asking to log out ([updating a running login](ROOTLESS_LAUNCH.md#updating-a-running-login-in-place)). SeedDesk runs only in account mode: setup and console login treat any launch record not selecting account mode as damaged, refuse it, and preserve `/var/lib/seeddesk` ([Rootless launch](ROOTLESS_LAUNCH.md#account-activation-and-the-split-update-command)).

Account restart installs before the account session supervisor signals its broker (no PolicyKit or password). Readiness proves the requested build, keeps the adopted login, and leaves locked or uncertain final confirmation locked. Due root work disables the control with its exact terminal remedy; compatible logins keep running with a notice. Atomic/build checks prove complete identity, not protection from unconfined account code. Source sandboxes mask runtime/aliases; helper AppArmor exceptions remain package-owned.

For broker-compatible published canonical changes, **Reload SeedDesk** activates that exact bundle, replacing preview while preserving running apps/chat hosts; reopened apps use new code. Same-runtime docs create no reload. The control clears on own success; external reload observation follows performance snapshots. Restart and root-work requirements take precedence.

Stable-code differences offer **Restart SeedDesk** (kept canonical build), **Build and restart** (otherwise), or disabled (dirty canonical source). Hover explains; first press asks confirmation and warns all apps close. Build-first runs account `scripts/canonical-runtime.sh` under the canonical lock, retaining an unaccepted build; failure names the error and leaves session/restart untouched. Fast launches and restart builds run foreground outside the worker pool with normal concurrency/cancellation; acceptance always uses background pool jobs. Every kept identity-bearing component must answer the same build ID (including reused components in app-only landed runtimes); retention refuses mixed builds.

### What reaches a running session without restarting it

A landed change's route follows what holds its code:

- **Desktop generation & bundled apps** (apps, Mutator, recorder): arrive as a published bundle, published only for gate-accepted runtimes (Merge Manager landing or `make check` in the canonical checkout). Commits reaching canonical any other way have no bundle until that check runs, so Reload SeedDesk offers nothing. Activation is the person's: Reload SeedDesk or `Super+W`.
- **Running Mutator**: keeps its launch executable across guardian, window, and chat hosts; runs an activated bundle after its window is closed and reopened. A guardian with working chats stays beside the new one until they end.
- **Standing binaries** (broker, controller, merge manager, native test scheduler `sdscheduler`): replaced only by install + broker restart (**Restart SeedDesk**, or `make run-fast` whose last step is that restart), closing every session app including terminals and what runs in them. `root/` additionally requires `sudo make run-fast`. Mutator Guardian supervises installed `sdscheduler --service --repo <canonical>`.

### The frozen historical restart handoff

Minimal contract between an installed worker and its target build, fixed in `src/restart_handoff.rs` (every installed worker keeps its built-in copy):

- **Where:** `<git common dir>/seeddesk/canonical-builds/<commit>/` (full lowercase hex commit).
- **What:** Flat desktop-user-owned directory of regular files only, including executable `seeddeskctl`, within module file-count, file-size, and total-size limits. Copied byte-for-byte under original names into a root-owned `0555` directory (`0555` if execute bit set, else `0444`). Symlinks, subdirectories, or mid-copy changes refuse the copy.
- **Exclusion:** Worker holds the canonical-operation lock from before reading checkout until restart ends; all kept-build writers hold it while writing.
- **Login:** Worker keeps the running login open via its own version-formatted record at `/run/seeddesk-restart-keeps-login` from pre-handoff until restart ends. The new controller finds the login from the running session, stops only the broker (whose exit hook reads that record), and never writes or removes it.
- **Invocation:** As root: `<staged copy>/seeddeskctl --seeddesk-restart-v1 <staged copy> <project root> <commit> <uid>`, env strictly `PATH=/usr/bin:/bin`, cwd `/`, stdin `/dev/null`, stdout/stderr inherited from the restart service. Staged copy persists until controller exits.
- **Answer:** `0` = new version running; `75` = refused before stopping anything; anything else or signal death = running SeedDesk may have stopped.

Mutator's restart probe and post-restart-build check locate kept builds the same way (never via receipt), so older windows still offer restart.

Keep this wire and its validation unchanged (`AGENTS.md` standing rule; pinned by module literal tests since older installed workers may still send it). Current controllers keep parsing `--seeddesk-restart-v1` and refuse with `75` before stopping anything; recognizing the marker restores no root restart worker or launch.

### Chats the restart interrupts are told so

Before requesting restart, Mutator durably records working chats' session/model in `<identity>.restart-notice-v1`. A surviving requesting window withdraws its notices after the restart request returns and the grace period elapses. Same-session hosts deliver nothing, preventing false restart claims after refusal, crash, or frontend closure.

The first post-restart window resumes interrupted chats a few at a time, durably queues the notice before releasing the model, and deduplicates by notice identity. Gate-parked chats receive it above their continuation; trusted-card waits remain for the person's answer; mixed chats resume the active/last-recorded model. Every new window also restores saved gate/diagnostic/landing/restart waits without requiring a notice unless a host already runs.

Terminal runtime launches call the running Mutator's `mutator-cli --seeddesk-mutator-launch-restart arm REQUEST` (bounded wait) for the same notices. Answering windows hold a shared presence lock while running; with none held, the client asks nobody and launches immediately. Failed launches withdraw only their own notices after the grace period; post-handoff signals settle nothing (session shutdown may have killed them). Absent/older sessions change nothing. Records/client live in `store/launch_restart.rs` and `launch_restart.rs`.

Automatic delivery respects holds: Queued/Merged work, unapproved previews, or an unreported stage stay stopped with notice retained (landed stages impose no hold). Once automatic continuation becomes eligible, Mutator queues the retained notice.

## GPU scene primitives (desktop API 81)

`DesktopAppearance.gpu_scene` is optional. The broker owns GLES programs/framebuffers; generation policy owns shapes/shaders/schedules. Changing these broker-owned primitives (tracks, run/window effects, `particles`, `background_program`, etc.) alters the stable broker: **Merge untested**, then **Restart SeedDesk**.

- **Layers & units:** `background`, `scene`, and `capture` are painter-ordered: `background` below clients, `scene` below legacy shell art, `capture` replacing `scene` in public output to exclude credentials. Backdrops sample everything below them. Geometry uses `1/1024` px; gradients use a relative `0..1024` square; primitive colors are straight RGBA premultiplied by the broker (unlike legacy literals). Shaped boxes combine fill, interior border, and analytical shadow; backdrops use separable 17-tap Gaussian + tint.
- **Boxes (`scene_boxes`/`capture_boxes`):** Interleave `SceneBox` at nondecreasing `solid_elements_before` indices within front-to-back solids (equal index: front-to-back, rasters above; minimum-alpha markers can separate). Empty lists preserve legacy serialization/painting. Retained and direct fallback shaders agree and damage complete old/new shadow extents. Optional `clip` permits ≤`16` disjoint rectangles on one output (empty = whole box must fit one output); damage intersects clips.
- **Backdrops (`scene_backdrops`/`capture_backdrops`):** Same index/clip scheme; shared slot orders rasters above, boxes below. Per-output layers retain art + cached blur, refreshing on underlying damage or blur/tint/shape/clear/grid changes; clip-only moves damage differences. Captures blur afresh; held frames occupy the deepest layer. Each backdrop counts 2 textures; policy drops backdrops before exceeding budget, retaining square tint as a solid.
- **Presentations (`scene_presentations`/`capture_presentations`):** Isolate runs of solids `[start,end)` plus rasters/boxes strictly inside, with opacity `0..1000`, thousandths scale about scene-grid pivot, and translation; endpoint markers separate boundary art. ≤`8` nonempty disjoint front-to-back runs/list, no backdrop strictly inside; shared slot order: run end, backdrop, run start. Each output retains run + art-behind textures (2 budgeted textures/run), reusing content across motion and damaging old/new locations (drawn in place without retained texture). Input claims stay at original art; policy unclaims departing runs. Moving runs keep texture/cut, replacing only presentation. A run's optional `effect` carries only a native morph crop (`material` must be `None`) with its frame moving alongside (chrome + client surfaces crop together). Runs join only when motion, track, and effect match.
- **Windows (`windows`):** Transforms canonical surface trees/popups: opacity `0..1000`, scale `1..8000` thousandths before translation. Chrome must match; configure/layout geometry stays unchanged. Nonidentity windows release retained input then block pointer/touch/keyboard input, except eligible `keeps_input` deformations. Generation decides opening, closing, minimizing, and movement, supplying frames/wakeups or (since API 158) a complete presentation `track`.
- **Tracks (API 158+):** `WindowVisualTransform`/`ScenePresentation` may carry `track`: `id`, `1–128` samples (`opacity`, `scale`, `translation`, window-effect `progress`), `step_micros` `1,000–50,000`. First adoption starts its clock; adopted states naming `id` retain that start (including run-to-window handoff); omitting retires it. Broker linearly mixes neighboring samples (rounding to nearest unit), holding the last sample after completion. Display sampling uses 1 refresh period after rendering; software frames/captures use observation time. Moving tracks draw each affected display every refresh; changed transforms/presentations damage every display. Pivot, range, and effect frame stay fixed; values beside `track` describe generation's composed presentation. A tracked transform is never identity.
- **Screen `effect`:** GLSL ES 1.00 `seeddesk_effect(uv, composed)`; broker supplies `main`, `tex`, `time_seconds`, `output_size`, `pointer_position`, and `16` `/1024` fixed-point parameters. Runs after composition/magnification/mirror fit, before scanout rotation. Sources spelling `time_seconds`/`pointer_position` (even in comments/strings) draw every actual refresh; others draw only on underlying damage (reduce-motion/still theme layers avoid those names). Screenshots/streams omit effects and magnification; exclusive/credential planes never run effects.
- **Compilation, bounds & safety:** All fixed shaders and declarations compile during state preparation before adoption (never during frame composition); failure refuses the entire answer/reload, keeping the active program. Renderers retain active effect + 1 candidate and prepare active declarations on attachment. Cross-list limits: `1,024` boxes, `32` backdrops, `1,024` window transforms, `32` particle emitters (`1,024` live particles), `64 KiB` effect source, `16` parameters. Boxes: positive, ≤`16,384` logical px; corners/borders ≤ half shortest side; blur/offset ≤`128` px. Validate identities, duplicates, gradients, and output containment; invalid declarations never replace accepted state. Admission limits intermediate texture estimates to `64 MiB` each, `256 MiB`/output, `512 MiB`/desktop; oversized backdrop captures refuse. `3` consecutive submission overruns or owed-frame missed scanout budgets drop that output's effect (CPU/GPU independent; idle gaps do not count; changed shader source rearms). Broker-owned `Ctrl+Alt+Shift+E` disables effects for the session (unconsumable by policy). Counters exclude shader text.
- **Window effects & morph crops (API 195):** Legacy `GpuScene::window_effects` GLSL programs, `WindowEffect::{program, parameters, more_parameters, overlay}`, and broker GLSL window-effect compilation/rendering are removed. `WindowEffect` carries `progress` (`0..1000`), scene-grid `frame`, `time_ms` (`<= 60,000`), optional `material: Option<WindowEffectMaterial>` (the theme bundle WGSL shader for the render daemon: `shader`, `16` `/1024` `uniforms`, optional `margin` left/top/right/bottom in scene-grid units, `reads_backdrop`, `quality_cost`), and optional `morph: Option<WindowMorphCrop>` (`reach: [i32; 2]` in `0..=4*1024`, `stagger: [u16; 2]` in `0..=800`). At least one of `material` or `morph` must be set; `ScenePresentation::effect` permits `morph` only (`material` must be `None`). `WindowMorphCrop::crop_rect` decodes `<500` holding / `>=500` travelling progress and computes the axis-staggered logical crop rectangle applied as desktop-space `clip` (plus `SurfaceWindowChrome::{clip, opacity}` at renderer protocol minor 22) on the render daemon and as pure physical-pixel geometric cropping on broker GLES fallbacks. Effect transforms are nonidentity, damage whole surfaces each frame, claim no opacity, and are omitted from isolated-window capture.
- **API 160 `WindowRedrawn`:** Broker sends `WindowRedrawn { window, width, height }` when a window on a nonidentity transform is redrawn by its program at another window-geometry size (logical px), preceded by a wakeup measured to that moment so generation's motion clock stands at the redraw (only on change, never for stationary windows). Shipped morph holds maximizing/restoring windows in place until redrawn at the new size (≤`300 ms` past theme's hold), then travels on a new track.
- **API 161 `particles`:** Optional, ≤`32` emitters, each with `id` clock (started on first adoption like a track, shared with same-ID track), seed, fixed-library sprite, layer (over windows / on desktop / over shell), birthplace (point / line / rectangle edges / area), optional carrier track moving it, burst/steady births, and bounded life, speed, direction, gravity, drag, wander, target pull, size, stretch, spin, tumble, `1–4` colors, fade, and glow. Limits: ≤`256` live particles/emitter, ≤`1,024` scene-wide (max quads/frame). Broker computes every particle in closed form from emitter, seed, and presentation moment (no per-particle history) and owes frames while an emitter has live particles (looping emitters while declared). Never drawn in captures, on exclusive planes, or after `Ctrl+Alt+Shift+E`.
- **API 162 `deform`:** Optional on transform or run: `2–9` × `2–9` control-point lattice evenly laid over scene-grid `frame`, each moved by scene-grid offset and optionally shaded `-1000..1000` toward black/white, interpolated straight or (`smooth`) Catmull-Rom; outside `frame` follows nearest edge. Single lattice stands still; up to `64` every `step_micros` (`1,000–50,000`) ride the presentation's track clock, resolved like samples, ending ≤1 step past track's last sample (display stays moving until both finish). Scene bends cap at `65,536` points total. Broker renders each texture via vendored Smithay `GlesFrame::with_texture_mesh` (one zero-default vertex attribute, unbent drawing unchanged) targeting `12` physical-px cells (capped at `64`/side), sampling corners unbent and placing them via lattice before presentation scale/move, clipped to frame damage; window effects keep points in window space. `keeps_input` lets a bend-only transform (opaque, unscaled, unmoved, no effect, identity track samples with zero progress) keep receiving input where the window stands unbent (e.g., post-drag wobble); any other bend treats input like any nonidentity transform.
- **API 190 `AskSleepModes`:** Power operation without a request identity, sent once each time the desktop begins to show its sleep actions; the fresh answer arrives as an ordinary power observation ([POWER_MANAGEMENT.md](POWER_MANAGEMENT.md#costs-and-scope)).
- **API 191 `WindowEffect.material`:** The theme bundle WGSL shader the render daemon draws the window transition through (carried alongside optional `WindowMorphCrop` on morph transitions from API 195; `ScenePresentation::effect` carries `morph` only and never `material`).
- **API 192 `custom_particle_sprites` & `ParticleEmitter.custom_sprite`:** Optional bounded table (`<= 16` content-hashed `4..=64` px premultiplied RGBA8 template bitmaps with a 1-texel transparent border encoding tint/highlight/rim/alpha weights plus `tumble_shade`) on `GpuScene` and optional `custom_sprite` ID on `ParticleEmitter` referencing an entry in that table. Broker GLES samples them with 4-tap bilinear filtering, and render daemons at minor `>= 16` receive them in `SDP2` `particles_ring_slice` payloads.
- **API 163 `background_program`:** Optional GLSL ES 1.00 `vec3 seeddesk_background(vec2 uv)` drawn opaque behind desktop art and every window, with broker-supplied `time_seconds`, `output_size`, `16` `/1024` `theme_parameters`, and `step_millis` `50–60,000`. Time advances in whole steps; one loop timer wakes at step boundaries, damaging only displays not yet drawn for that step; each display keeps one quad identity so frames from other changes repaint only where changed; fully covered backgrounds draw no pixels. Sources not naming `time_seconds` never step. Compiles pre-adoption (failure refuses answer), ≤`4` kept, omitted under `Ctrl+Alt+Shift+E` and exclusive planes; captures draw afresh.

## Camera permission and socket lifetimes

One generation `CameraAuthority` owns permissions. Only explicit local consent writes `Ask`/`Allow`/`Block`; remembered keys require broker-verified principals, while unverified callers get exact process/helper/sender/runtime scope only. Settings edits stay `Pending` until local confirmation (cancellation, owner/window loss, or stale revision writes nothing); authenticated native Settings `Stop` revokes immediately. See [CAMERA_PORTAL.md](CAMERA_PORTAL.md) for the public Camera protocol, consent settle, host prerequisites, Camera app, and recording inset.

Confirmed decisions queue one tagged `SavePersistentState`, waiting for that exact durable receipt/preferences. Post-confirmation owner loss withdraws only the reply (not decision/write) across either reload outcome. Failure restores only old Camera preferences, revokes target access, and applies session `Block` (failed `Block`) or `Ask` (failed `Allow`/`Forget`). Settings exposes the failed target/old permission (which may return after restart); only editing that target resolves it—other preference edits wait while `Snapshot`/`Stop` still work.

Camera exposes `Requests`, no `Sessions`: successful `Access` removes its `Request` and service registration anchors the grant. Every `OpenPipeWireRemote` reauthenticates sender. Authorization registration anchors an unconsumed ticket; descriptor commit owns a separate broker registration. Recheck permission revision, caller, principal, and backend incarnation before adoption. Revocation shuts every issued socket, including returned FDs.

The standing helper's native manager keeps a camera-only PipeWire scope. Observation opens no client remote and starts only on Camera/Settings use or retained work (never generic activation/version/idle polling); one observer uses graph/socket events and existing bus wakeups. Compatible reload validates exact lease/registration/runtime, preserving helpers/windows/sockets without reopening; rejected reload leaves them. Lock/VT/suspend/owner loss retires grants, and unlock recreates nothing. Durable preferences survive restart; tickets/remotes do not. Approval/presence proves no frame delivery.

## Accepted runtime service publication

Binding permits preparation; acceptance permits publication. `Metadata`/`Hello` name planned paths without creating them. First bound `Restore` prepares runtime and private notification listener (refusing errors); `RuntimeExports` returns bounded declarations. Desktop policy owns services, activation, bridge availability, document verification, and bus configuration.

Cooperation declarations are immutable content-addressed session data: bound initialization may create, never overwrite, them; acceptance alone selects relevance to future launches, and old holders retain old paths until session cleanup.

The broker retains the exact worker executable FD, materializes a private catalog, and atomically selects `/run/user/<uid>/seeddesk/accepted-services` (`bus.conf`, services, and notification host together) at accepted start/reload/recovery. Stale epochs or rename failures keep the prior catalog; candidates clean own preparations. Registry-only or already-accepted `Restore` does not republish; compatible reloads keep private buses/helpers.

Lazy D-Bus activation uses a fixed descriptor launcher + catalog recipe (a short exec stage, not a resident supervisor):
- The session owner retains one separate-inode launcher (clone or one copy); installed runtime binaries stay single-linked. A child owns its writer so other forks cannot delay exec. Broker `/proc/exe`/`fd` credential protection stays intact.
- Recipes bind the owned worker's readable entry to recorded executable device/inode; acquire recipe and executable from one catalog, retry retirement races, and verify final selected catalog inode. Held FDs defeat process/path reuse and pin exec across cleanup.
- Running helpers keep code, connections/prompts/inhibitors/graphs; after worker death new activation may fail until recovery publishes.

Only the broker's acceptance-socket endpoint authorizes the notification host (shutdown revokes even with forked descriptor copies). Prepared hosts wait without timers/client service; accepted hosts poll retirement. Publication grants no consent: lock/owner/bus/cancel/source revocation remains unchanged, including authentication cancellation on attempted reload.

Login-bus availability changes request `RefreshRuntimeExports` via ordinary ordered responses (discarded answers retain pending observation). Descriptor-woken resource work rebuilds the catalog off-loop; the compositor validates its epoch and atomically selects it. Failure keeps the current catalog and logs, retrying on later availability/reload (no per-request repair or polling). Reload waits for bounded declaration/materialization before commit. Catalog leases govern cleanup; live services retain executable references rather than every intervening catalog. Orderly workers unlink their own notification socket after inode check; abrupt exits may leave private entries for owner cleanup, never authority/proofs.

Existing helper wires stay supported across compatible reloads (contract keys do not negotiate arbitrary mixed helper versions):

| Retained owner | Contract preserved across compatible reloads |
| --- | --- |
| Portal | `PolicyCall` v3: wallpaper, chooser capabilities, legacy/paged selection, resume/pull/fail/complete transfer, print choice/completion + accepted-job registration, remote-session/device/input, capture session/source/start/stream, screenshot/color write/completion, cancel and close operations/replies retaining exact authenticated launch/request/transfer identities. |
| Camera | `CameraRequest` v1 `Access`/`Cancel`/`OwnerLost`/`AuthorizeOpen`/`AbortOpen`/`CommitRemote`, exact sender/request/grant/revision/backend checks, existing replies/registrations. |
| Notifications | Instance-tagged `ServiceWire` `Hello`/`Notify`/`Closed` and `HostWire` `Close`/`Invoke`; reconnect restates IDs without replaying popups. |
| Session manager/screensaver | Producer records, inhibitors/participants, `Query`/`End`/`Cancel`, idle-inhibitor FD/count lifetimes. |
| Login bridges | Secret Service/accessibility destinations, replies/signals, bounded discovery. Keyring bridge relays nothing until private bus confirms it is the Secret Service name's primary owner; earlier calls wait in order (bounded by bridge pending-call limit) and end with the bridge on refusal. Forwards only standard Secret Service interfaces (`Service`, `Collection`, `Item`, `Session`, `Prompt`), `Properties` calls naming one of them, `Introspectable`, and `Peer`; every other call (including one without an interface) answers `UnknownInterface` and never reaches the login keyring. No provider prompt ever starts (unlock, new keyring, password change, or any other): bridge forwards `Prompt` calls as `Dismiss` and returns the provider's answer (program hears prompt dismissed); every other `Prompt`-interface call except `Dismiss` answers `UnknownMethod`. A prompt's `Completed` signal routes to the program whose call on that prompt is still unanswered; other signals broadcast on the private bus. Desktop asks no keyring question; the desktop immediately answers `keyring_unlock` requests from earlier-generation bridges (sent until their program restarts) so that program hears `"declined"`. A saved authentication question's retired `recipient` field is still read and never written. |
| Documents/capture | Existing executable/domain checks, selection finalization, capture descriptors, approved PipeWire graphs; retained portals start later producers via `/proc/self/exe`. |

Future incompatible helper changes need their own compatibility design or restart. No independent supervisor/service executable is introduced; launch holders still retire service groups. Only future activations acquire the newly selected catalog. Executable custody stays separate from consent.

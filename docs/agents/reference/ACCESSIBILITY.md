# Accessibility

Records implementation and limits of the
[accessibility baseline](DESIGN_PHILOSOPHY.md#accessibility-baseline). Removing
existing support is a regression; feature-specific limits below remain explicit.

## What exists

- AT-SPI descriptions for repository applications, shell, and Mutator.
- Screen-reader control from Settings' **Accessibility** page (**Read the screen
  aloud**) or `Super+Alt+S` when `/usr/bin/orca` is installed, with command-key
  and echo forwarding.
- Keyboard rings for shell (`Super+B`) and Mutator (`F6`), including deliberate
  1-second `Enter` approvals.
- Text size 75–130%, separate from display scale (SeedDesk interfaces follow it;
  X11/toolkit programs receive font-scaling settings).
- WCAG 2.1 contrast floors across declared palette pairs on SeedDesk-drawn UI
  for shipped themes, tested with high contrast off and on. Targets declared
  contrast rather than full WCAG 2 AA conformance (text scaling caps at 130% vs
  200%, third-party toolkits draw themselves, and screen-reader gaps below
  remain). Themes declare no accessibility rules they skip, and SeedDesk makes
  no ordinary-contrast promise for non-shipped themes; the checker refuses any
  theme whose declared pairs fail under high contrast so the person's setting
  holds across SeedDesk-drawn UI. See [APPEARANCE.md](APPEARANCE.md) and
  [THEMING.md](THEMING.md).
- High contrast, pointer size 100–300%, Reduce motion, Screen effects,
  magnification 150–800%, bounce/slow/sticky/mouse keys, and optional dwell
  clicking.

## The shell and the screen reader

- **Control:** `Super+Alt+S` is generation-owned across unlocked and locked
  SeedDesk surfaces while generation runs, except during modal confirmation or
  PolicyKit input shields; Settings offers **Read the screen aloud**. Choice
  persists across sessions. One `--seeddesk-screen-reader` supervisor starts
  host `/usr/bin/orca` through the session-bus holder on its private bus.
  Disabling answers its desktop watch and asks Orca to leave; clean exit
  disables the choice, while abnormal exits retry while enabled. Without Orca,
  Settings disables the switch and the shortcut starts nothing.
- **Description:** Generation discovers the accessibility bus through the login
  launcher under `org.a11y.Status`, using `seeddesk_ui::accessibility`. Each
  visible shell surface is a frame from the Point at... provider; applications
  describe their own windows. Descriptions include complete notification text,
  icon filenames, clock time/date, and keyboard row focus beyond diagnostic
  summaries. Lock and PolicyKit credentials are password fields publishing no
  text.
- **Gap (keyboard window resizing):** `Super+R` resize mode is fully keyboard
  operable, and focus moves/swaps show via the focus ring and window order, but
  the reader is not told resize mode started, which edges move, or the size
  reached (edge marks and size label are painted only and contribute no
  described surface).
- **Actions:** Reader actions revalidate the current control and use its
  ordinary action path; refused when a protected surface owns pointer or
  keyboard (locks, password prompts, confirmations, permission prompts require
  the person's own input).
- **Orca keys:** Uses AT-SPI's legacy device registry on the private bus (no
  `org.freedesktop.a11y.Manager` or SeedDesk `KeyboardMonitor`). Calls
  `org.a11y.atspi.DeviceEventController.NotifyListenersSync` with a symbol
  reconstructed from seat keymap, layout group, Shift/lock state, X11 keycode,
  and modifier mask, waiting synchronously up to 250 ms per key event on the
  generation turn. Keys Orca consumes are not delivered elsewhere. Signature is
  `(uiiiisb)`: at-spi2-core's registry refuses unsigned hardware code and
  modifiers despite introspection naming them. Forwarding requires the setting
  on and the screen-reader supervisor holding its desktop watch.
- **Key forwarding privacy:** While running, each forwarded key (character
  included) crosses the host accessibility bus, where any unconfined account
  program can read it (monitoring is open to the bus's own account regardless
  of config, and any connection may register a keystroke listener). Lock-screen,
  administrator-prompt, and consent-question keys (shortcut requests included)
  are never forwarded; password fields inside applications are forwarded like
  other typing. SeedDesk's app sandbox has no route to that bus. Flatpak's proxy
  refuses listener registration, monitoring, and eavesdrop rules; its
  reply-serial bypass (CVE-2026-94422, `xdg-dbus-proxy < 0.1.9`) is Flatpak's
  to fix.

## The keyboard ring

- `Super+B` enters the shell ring over the frontmost panel/menu, lock,
  confirmation, or permission prompt; otherwise bars, notifications, and desktop
  icons. `Tab` and arrows follow reading order, `Home`/`End` reach the ends, and
  `Enter`/`Space` click. A 2-pixel outline and screen-reader focus identify the
  target. `Escape`, shortcuts, or typing return the keyboard; opening a panel
  with its own keys hands it over.
- Permission-granting buttons (Share, Take screenshot, Use suggestion, Reassign,
  Save) require `Enter` held for 1 second after reaching them. A progress bar
  fills; early release, another key, or ring movement cancels, and `Space` cannot
  grant. `Super+B` must explicitly bring the ring to the prompt; pre-held/reflex
  keys grant nothing. Reader names append “hold Enter for one second”. During
  shortcut capture the prompt owns the keyboard.

## The Mutator window

- `F6` enters a ring over described chat-list, header, composer, panel, and menu
  controls. In the ring, `F6`/`Shift+F6` go to the first control of the next or
  previous landmark that has one: chat list, header, main content, composer
  (`Landmark` in `frontend/accessibility.rs`). With a card open, `Tab` also enters, walking only card buttons;
  cards never seize the keyboard. `Tab`/`Shift+Tab`/arrows follow reading order,
  `Home`/`End` reach the ends, `Escape` returns input, and other keys return it
  and operate normally. `Enter`/`Space` click the target's middle.
- The Menu key or `Shift+F10` opens the chat menu of the row the ring stands on,
  else of the open chat, with the ring on its first item. Its rows include
  **Rename** and **Archive**/**Unarchive**. `Escape` closes the menu and returns
  the ring to the row.
- `Ctrl+N` opens New chat, `Ctrl+,` Settings and `Alt+A` the next chat waiting for
  the person; `Tab`/`Shift+Tab` walk the Settings pages.
- A header too narrow for its controls in two rows (`HeaderLayout::collapsed`)
  shows one compact **Actions** button instead, named with a waiting offer and
  described with its expanded state. `Enter`/`Space`/`Down` opens the panel,
  whose controls follow it in the ring; `Escape` closes the panel and returns
  the ring to it, and leaving the panel with the ring closes it. Closed, the
  panel's controls are neither drawn, hit, nor described.
- Approving/granting actions — Try, merges, Restart, diagnostic sharing, soaks,
  test sign-off, chat preparation/archive, window-control allow/resume, repair
  acceptance, and dependency approval/decline — require 1 second of `Enter`
  after reaching the button (progress bar, early-release cancellation, and
  refusal of `Space` or pre-held/reflex `Enter` match shell permissions).
- Uses the login accessibility bus and `seeddesk_ui::accessibility`, describing
  drawn controls through the Point at... provider, visible transcript messages
  within the description budget, and ring focus. Granting buttons announce the
  hold instruction. Reader actions revalidate location and click normally, but
  cannot approve or grant anything.

## High contrast and pointer size

- High contrast transforms SeedDesk-drawn colours by semantic
  `seeddesk_ui::appearance::Ink`, preserving hue and the theme's light/dark
  scheme. Dark-theme areas support light text above 7:1 (edges/marks rise clear,
  text approaches white). Light-theme areas support dark text above 9:1 while
  preserving surface steps (edges/marks go <=1/3 per channel, reaching 3:1 on
  the darkest area and 7:1 on white; text approaches black, including accent
  text). Checker uses explicit-scheme `contrasted_in` for themes under test.
- Drawing code declares ink roles; unclassified boxes <=2 px across are edges,
  wider ones areas. Cut-out marks invert area/mark roles to stay separate. The
  pointer keeps its theme's contrasting fill and outline. Shell, shared app
  canvases, and Mutator update immediately; pictures never change. X11/toolkit
  programs and app GPU surfaces render themselves. The private Settings portal
  exports `org.freedesktop.appearance` / `contrast` (`0`/`1`) and
  `org.gnome.desktop.a11y.interface` / `high-contrast` (`boolean`), with
  `SettingChanged` only on preference changes; toolkits choose how to respond
  (this does not recolour their content).
- Pointer size scales SeedDesk pointers and informs X11 cursor size; custom
  application pointer images retain their own sizes. Both preferences use the
  appearance service and serialize only when non-default.

## Reduced motion

- **Reduce motion** finishes every SeedDesk transition immediately regardless of
  theme: menus/popups, notification slides, window opening/closing/minimising,
  control hover faces, Menu-mark movement, travelling launch outlines, and
  pointer shake growth/shrink. Waiting buttons stay lit instead of flashing;
  requested closes reach programs immediately. Shared app widgets and Mutator
  skins also change in one step. Screen effects freeze. Themes' lock, unlock, session-end, and resume scenes and title-bar
  light sweeps do not play at all (high contrast omits them too).
- Third-party programs receive portal `enable-animations=false` and live
  XSETTINGS `Gtk/EnableAnimations=0`; animations ignoring those settings
  (spinners/caret blinks) retain motion. See [APPEARANCE.md](APPEARANCE.md).
  `Preferences.reduced_motion` saves through appearance and serializes only when
  on.

## Screen effects

- Settings (**Accessibility**) or broker-owned `Ctrl+Alt+Shift+E` (session-only;
  survives broken generation/effect code and cannot be taken by themes) turns
  off a theme's screen overlays (its Theme Bundle 2.0 `screen_post` materials:
  scanlines, grain, vignettes, glass) and living backgrounds (its
  `living_background` materials, replaced by the theme's plain desktop colour)
  while retaining the theme. `Preferences.screen_effects` defaults to on, uses
  the appearance service, and serializes only when off. A theme's own
  WebAssembly program answers these settings itself
  ([THEMING.md](THEMING.md#what-stops-a-themes-own-program)).
- High contrast removes effects and every bundle material.
- Reduce motion freezes every bundle material's clock at time 0.
- Readability is checked through each screen material at every declared pair's
  worst position using the same contrast ratios as without effects.
- Lock screens, credential prompts, screenshots, recordings, and shared screens
  have no screen overlay effects.

## Screen magnification

- `Super+Alt+8` toggles zoom; `Super+Alt+=`/`-` step through 150, 200, 300,
  400, 600, and 800% (below 150 turns off). Settings does the same. Both work on
  the lock screen and persist across sessions.
- Generation declares `DesktopAppearance::zoom_percent` and source anchor;
  broker draws it. Pointer follow magnifies the pointed-at display around the
  pointer, keeping its screen position while moving the picture (moving to an
  edge reveals it; other displays stay whole). Desktop input coordinates stay
  unchanged: relative pointer aiming stays aligned while cursor is inside the
  zoomed viewport, whereas Focus/Caret follow can place cursor outside the
  zoomed view and absolute touch/tablet still targets unmagnified output space.
  Capture, recording, and sharing remain unmagnified.
- Keyboard focus and Text cursor follow use the current owner's actual visible
  rectangle; missing/offscreen geometry falls back to pointer follow (Settings
  labels tracking as last checked). External Wayland caret needs `text-input-v3`;
  external focus/X11 geometry is unavailable without an owner supplying it.
  Changing follow preserves zoom amount/on-off state. See
  [MAGNIFICATION_FOLLOW.md](MAGNIFICATION_FOLLOW.md).
- While a magnified display's microphone, camera, or screen share is in use, an
  unmagnified, non-interactive box with one sign for each stands in front of
  everything at a bottom corner of the magnified view and moves to the other
  bottom corner when the pointer or followed target comes close.

## The keyboard aids

- Settings chooses each aid/timing persistently. Standard modifier-key positions,
  Caps Lock, and Num Lock bypass bounce/slow filtering; seat-keymap state
  belongs to the broker.
- **Bounce:** Default “Only the key just let go” rejects a repeated key within
  300 ms, 500 ms, or 1 s of the keyboard's last release (another key's release or
  a modifier event ends that interval). “Each key on its own” times each key
  separately. Rejected press/release reaches no program, shell control, or
  shortcut; device timestamps measure the interval.
- **Slow:** Admit presses only after 300 ms, 600 ms, or 1 s; earlier releases
  reach nothing. Admitted presses run shortcuts/shell handling, or
  `DesktopAction::DeliverHeldKey` delivers once to the focused app only while
  physically held and originally retained. Concurrent holds preserve order and
  deadlines; repeat starts afresh at acceptance without debt. Recipient, keymap,
  or effective-modifier changes retire pending holds.
- **Sticky:** Tap/release Shift, Control, Alt, Super, or keymap Level Three
  (often AltGr) without another key to latch until the next key releases;
  tapping again unlatches. Multiple modifiers may latch. Broker keymap state
  informs apps and shortcuts. Lone Super latches instead of opening Start;
  `Super+B` reaches Menu. Roles respect remapping. Rejected bounce/slow strokes
  do not consume latches (only the exact admitted local stroke does).
  Protection, focus, or keymap changes retire old authority, preventing delayed
  acknowledgements from consuming new latches.
- **Mouse keys:** Keypad `8/4/6/2` move cardinally, `7/9/1/3` diagonally
  (accelerating over 1.5 s); `5` clicks, `+` double-clicks, `0` holds for
  dragging, `.` releases all keypad-held buttons (as does disabling); `/`, `*`,
  `-` select left/middle/right. Keypad reaches no app regardless of Num Lock,
  except `Enter` and keys under Control/Alt/Super. Generation-timed broker
  motion and button presses use the normal mouse path only while the broker
  retains a consumed keypad press. Button presses carry the number of the
  triggering key press (under Slow Keys too) so consent panels judge by when the
  key was pressed.
- **Dwell clicking:** Off by default, with rest time/tolerance in Settings. Rest
  over a supported control to activate; move before activating again
  (replacements inherit no elapsed rest). Assisted title-bar holds never release
  physical buttons and retire on protection or owner loss. Pause leaves ordinary
  targets inert and shows Resume/Cancel above windows/menus, with backgrounds
  blocking click-through; resting there provides pointer-only recovery. If no
  output fits readable recovery controls, stay paused and report unavailable.
  Supports Start launches, bar/window choices, title-bar movement, and
  participating Settings/Controls primary actions; copy, external/custom
  controls, secondary clicks, and custom drags have no general provider, and
  head/eye hardware support is not promised. Disabled dwell has no recurring
  wakeups; enabled rest uses one deadline, not a countdown. Contract (including
  recovery controller) is in
  [POINTER_ASSISTANCE_HANDOFF.md](POINTER_ASSISTANCE_HANDOFF.md).
- **Mouse page:** Reversible touchpad Off/On where supported (`F7` re-enables
  selected device; keyboard selection reaches disabled ones). Independent wheel
  amounts/reset scale wheel events with fractional motion, not finger scrolling
  or pointer speed. Failed saves leave applied changes visibly unsaved; retry
  adds no relative step.
- **Keyboard page:** Optional layout per open window (shared layout is default).
  Only the mode persists; window choices survive generation reload in memory,
  disappear on close/keymap change, and are never restored next login.

## Finding a character

- Settings' Keyboard command sheet's **Find a character** searches local
  Unicode names/aliases or codes (e.g., `U+00B1`). Review then **Copy
  character**; search/selection alone never changes clipboard. Results page
  without hidden limits; pending searches never retarget prior Copy presses.
- Pinned Unicode 18 data loads only while open and releases on close/page leave,
  without network/background service. Preview uses window fonts; missing or
  invisible glyphs do not change scalar name, code, or copied UTF-8.

## Screen-reader access in repository applications

- `seeddesk_app_commons::shell` exports described windows/controls to AT-SPI,
  including configured-repository apps, by shell/application identity rather than
  source location. Holds for `host_access = true` apps outside the app sandbox;
  sandboxed apps cannot reach the bus and are not described. Hosts supply
  session D-Bus, at-spi2-core's `org.a11y.Bus` and `org.a11y.atspi.Registry`
  activation services, and a reader such as Orca (not linked app dependencies).
  Discovery calls `org.a11y.Bus.GetAddress` at `/org/a11y/bus`. See
  [AT-SPI architecture](https://gnome.pages.gitlab.gnome.org/at-spi2-core/devel-docs/architecture.html).
- Reloadable generation relays only bus discovery and `org.a11y.Status`
  properties on private buses of non-sandboxed apps to the login launcher.
  Sandboxed apps receive neither launcher nor bus because launcher status
  properties are account-wide settings that `Set` changes for every program of
  the account across logins; without the launcher, the app toolkit ends its
  accessibility session quietly. Generation authenticates the current unique
  owner for live `IsEnabled`/`ScreenReaderEnabled` changes and retires
  replaced-owner signals/reads. Live status changes are relayed; external
  toolkit AT-SPI support is not guaranteed. Apps/readers share only the
  accessibility bus, not general login-session access. Without a login bus, the
  override clears, leaving ordinary activation. Discovery/registration failure
  is reported without stopping windows.
- Apps register/describe only while `org.a11y.Status` requests access via
  `IsEnabled` or `ScreenReaderEnabled`, or explicit `AT_SPI_BUS_ADDRESS` is set
  (bus worker checks every 5 s off the window thread). Disabling closes
  accessibility, invalidates queued/collected actions/reads, drops snapshots and
  text deltas/replies, and wakes idle owners to release journals. Re-enable
  starts fresh activation/description (even an off/on pair coalesced before UI
  wake retires the old activation).
- Exports include root/frames/hierarchy, standard roles/names,
  enabled/editable/checked/selected/expanded/focused states, complete public
  text, and supplied numeric ranges, with cache/object/window events for
  lifetime, state, name, text, caret, and value changes. Object paths are never
  recycled; stable provider `control_id` keeps identity through
  relabelling/layout changes. Presses use normal fields/pointer handling after
  UI-thread inventory and point revalidation; removed, changed, covered, or
  disabled controls cannot retarget stale actions.
  `Application::accessibility_action` supplies semantic operations without input
  serial or clipboard authority.
- Active public shared `Field`s support caret/selection/replacement/insertion/
  deletion using normal normalization, limits, and undo; Unicode scalar offsets
  convert to UTF-8 at the field boundary. Secret/sensitive fields expose no text
  or editing operations, retaining names/editable/focus/press. Numeric `Range`s
  in `Application::accessibility_snapshot` come from the painted model, never
  parsed translated labels; updates use existing model operations.
- Semantic collection is independent of Point at... diagnostic
  node/probe/payload limits, but cannot invent unprovided virtualized controls.
  Unavailable descriptions are explicit in frame description/`seeddesk:complete`.
  Opaque documents, terminals, games, and pictures/charts are not fabricated as
  text/tables. Undescribed controls, 2-D colour surfaces, global Wayland
  positions, rich-text geometry, window activation, and clipboard methods are not
  promised. Components support window-relative coordinates; unsupported systems
  error.
- Enabled fields use incarnation identities, current-owner queries, and
  span-change journals without the diagnostic 4096-byte cap. Document/terminal
  adapters may provide `TextState`, revision-fenced queries, and ordered
  `TextUpdate`s instead of whole-document copies. Truthful unchanged
  `accessibility_controls_revision` reuses the graph for text-only changes;
  otherwise collection is conservative (`Desk::damage` / `redraw` re-collects
  the window first on the draw thread; `Desk::damage_look` for look-only changes
  such as pointer-lit rows collects nothing). Invalid/missing sequences recreate
  only the affected text object for initial read/resynchronization. Text beyond
  signed 32-bit AT-SPI scalar offsets is explicitly unavailable. Visual-line
  queries require real layout info; document/terminal support depends on
  adapters.
- Deterministic Rust tests cover real D-Bus wire signatures, tree/cache/state,
  object lifetime, focus/value/text events, Unicode edits, secrets, and
  invalid/stale/disabled actions; shared-window tests use real press/focus/edit
  routing (including ordinary input and held-physical-press refusal); desktop
  tests cover publication, discovery allowlist, and replies without live
  services/VMs. Real third-party screen-reader interaction is not covered.
- Export worker retries temporary bus failures after 5/10/20/30 s, then every
  30 s, with one message per continuous outage. Successful `Embed` registration
  resets backoff; socket opening does not. Invalid discovery, missing launcher,
  authorization refusal, and unsupported/malformed replies stop instead of
  retrying. Each attempt owns socket interrupters/expiring connection tokens;
  retirement invalidates before discarding transport. Collected requests and
  delayed answers check tokens; begun actions complete once without replay.
  Reconnect uses a fresh bridge/current description, never a retired snapshot.
  Shutdown interrupts backoff. Existing pre-interrupter connection budgets
  remain; no `Embed`-registration timeout is added.

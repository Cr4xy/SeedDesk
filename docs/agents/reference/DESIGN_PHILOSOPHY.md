# SeedDesk design philosophy

## Purpose

SeedDesk is one complete desktop for one declared environment (compositor,
generation, applications, controller, Mutator, merge manager, build gate, and
runtime contract), not a general-purpose compositor toolkit, and never
disguises an incomplete installation as usable.

A successful launch identifies and validates every required component; each
supported behavior has one code path. Failed builds, reloads, and integrations
never silently become accepted, and diagnostics name the failed requirement and
the command verifying its repair.

## Appearance and themes

The person may request any look across every SeedDesk surface: shell, lock
screen, title bars, pointer, native applications, Mutator, and sounds.
SeedDesk's maintainer approved these rules:

- **Themes may carry their own assets, materials and sandboxed skins.**
  Built-in or Asset Repository themes declare palette, fonts, shapes, effects,
  motion, and sounds, and may bundle arbitrary assets (fonts, vector art,
  textures, normal/roughness maps, 3D meshes, audio), safe WGSL
  materials/passes, and optional sandboxed WASM modules for custom control
  silhouettes, physics, and choreography via the engine's vector, 2.5D/3D, and
  material passes (Theme Bundles 2.0,
  [THEMING.md](THEMING.md#theme-bundles-20)). Settings switches installed themes
  without a gate, preparing pipelines off-thread and swapping atomically on one
  refresh; failed preparation never replaces the running theme. Redesigns add a
  theme, keeping the previous look one choice away. Original carries no bundle
  and stays pixel-exact.
- **Light or dark.** Themes may use either scheme; Original stays dark and
  default, and applications receive their theme's scheme.
- **WCAG AA is the floor for SeedDesk's own themes.** Normal text needs 4.5:1
  contrast; large text (~24 px, or 19 px bold) needs 3:1, as do control
  boundaries, focus rings, icons, and state marks against their neighbours. A
  second cue may distinguish a state when its fill cannot without dimming text.
  Disabled controls and decoration are exempt. Semantic status colours retain
  their meanings and stay distinct from each other and the accent. SeedDesk's
  shipped-theme tests enforce this (high contrast exceeds the floor); these are
  SeedDesk's own tests, not claims about other themes.
- **The person's settings hold; themes make no accessibility promises.** No
  theme declares accessibility rules it skips, and SeedDesk promises nothing
  about another theme's ordinary contrast, colour separation, or flashing
  (unkeepable across every animation; no OS promises this for third-party
  themes). Instead, for every theme within SeedDesk's own composition pipeline:
  the swatch checker refuses themes whose declared SeedDesk palette pairs fail
  to read through built-in effects with high contrast on, and rendered swatches
  measure that readability with high contrast off and on (validating declared
  palette pairs through built-in effects only — not third-party app content,
  arbitrary fonts/wallpapers, or Theme Bundle 2.0 custom WGSL shaders in
  ordinary mode); the library keeps fixed, silent speed bounds (flash halves
  ≥170 ms, multi-pulse reaction pulses ≥340 ms, particle tumbling ≤1.5/s,
  screen-effect layers ≤3 changes/s), limiting flashing without claiming a
  complete WCAG 2.3.1 guarantee; and the renderer enforces
  `AccessibilityOverrides` (High contrast, Reduce motion, `Ctrl+Alt+Shift+E`,
  while the desktop itself applies Screen effects off), disabling blur, custom
  materials, ping-pong passes, and WASM skins under High contrast and snapping
  engine tracks under Reduce motion (except a theme's own WASM module:
  [THEMING.md](THEMING.md#what-stops-a-themes-own-program)), though it cannot
  force contrast or stop animations inside third-party clients. Original stays
  simple and accessible.
- **One tiered render engine draws the desktop and composites every window.** A
  hot-reloadable engine (`RENDER_ENGINE.md`) draws the desktop's retained scene
  and composites client window buffers across modern Vulkan, older OpenGL ES
  3.0, and software fallback tiers, supporting old hardware without holding
  modern hardware back. Mutator and native apps draw their own windows. The
  stable broker keeps DRM/KMS scanout, direct scanout bypass, hardware cursor
  plane, input, Wayland clients, lock-screen isolation, and a minimal crash
  fallback; visual policy and rendering stay replaceable.

Theme Bundles 2.0 enforce two design rules on every theme (built-in or not),
backed by concrete renderer invariants:

- **Themes decorate; they must not impersonate.** What the person reads, copies,
  and approves stays SeedDesk's own. Structurally, the renderer enforces that
  `ScenePlane::Exclusive` (lock screen or other exclusive surface) runs no theme
  assets, materials, or WASM, none draws over an administrator/credential prompt,
  themes cannot alter `shown_text` or AT-SPI control identities, and WASM
  foreground/chrome decorations cannot emit text or control nodes or overlap
  `HostProtectedZones`. For external Asset Repository themes, the render daemon
  also suppresses screen effects, window shaders/bends, and module decorations on
  outputs showing marked SeedDesk dialogs, open cards, sensitive fields, or the
  On-screen Keyboard, and withholds the pointer across displays while any is
  present. Built-in themes, Original, and SeedDesk's user-enabled pointer and
  typing effects keep running over those non-exclusive surfaces, pausing only on
  `ScenePlane::Exclusive`, credential prompts, and (for typing sparks) focused
  sensitive carets. Because co-developed or built-in `ScreenPost` shaders and
  `Background` or unoccupied-area `Image`, `VectorPath`, and `Mesh3D` nodes
  still render pixels, visual non-impersonation relies on repository trust and
  review alongside these structural guards.
- **Untrusted theme content is bounded before use.** Every bundled file is
  size-limited, hashed, and header-checked before decoding (tighter budgets for
  external repositories). Materials pass static validation; modules run only
  under fuel and memory limits from an origin allowed by repository trust and
  the person's approval.

SeedDesk's maintainer approved Asset Repositories: apps and theme bundles share
the Git repository mechanism, preserving existing asset repositories. Installed
and built-in themes share the readability floor. Failed updates keep last valid
data; unavailable selected themes fall back to Original without losing the
stored choice. Packaging and lifecycle:
[ASSET_REPOSITORY_THEMES.md](ASSET_REPOSITORY_THEMES.md),
[RENDER_ENGINE.md](RENDER_ENGINE.md).

## Accessibility baseline

Blind users, low-vision users, and anyone unable to use a pointer or hold
several keys together must be able to log in, use shell/applications, and drive
Mutator (through which other changes pass):

- AT-SPI descriptions for shell, Mutator, and every repository application, with
  a screen reader (e.g. Orca) receiving its command keys;
- keyboard access to all shell and Mutator actions, including deliberate card
  approval a reflex key cannot grant;
- high contrast, larger text/cursor, and zoom across SeedDesk's own composition
  pipeline (`AccessibilityOverrides` disables blur, custom materials, ping-pong
  passes, and WASM skins under High contrast; third-party client internals
  remain outside the renderer's control);
- sticky, slow, bounce, and mouse keys.

This is a commitment, not an implementation claim;
[Accessibility](ACCESSIBILITY.md) records coverage and gaps, and breaking
existing support is a regression. Changeability adds to this baseline: starting
from a desktop they can already use, the person may add needed behavior via
Mutator, another coding agent, or ordinary tools through normal acceptance.

## Session restoration scope

Desktop-managed restoration after logout/reboot — remembering/reopening apps and
reconstructing positions, displays, or workspaces, even for apps with recovery
support — is an explicit non-goal.

Preserve running apps/windows across generation reloads; retain orderly
shutdown, save prompts, and session inhibitors. App recovery, configured
autostart, and persistent preferences (e.g. display settings) are separate.

## Middle button and primary selection

Primary selection is an explicit non-goal: SeedDesk exposes no Wayland primary
selection, never bridges X11 primary selections, uses explicit clipboard
commands (e.g. SeedTerm's Ctrl+Shift+C/V), and never pastes on its own
middle-click actions.

Holding middle over app content auto-scrolls (dragging away speeds scrolling in
that direction; releasing stops it). Clicking without a scrolling drag remains
an app action (e.g. closing a terminal tab); tray icons receive their own
middle-button action.

## Stable interaction targets

Visible GUI layout and interaction maps must not change without direct human
interaction: controls must not automatically move, appear, become enabled,
replace/reorder one another, or change meaning. Human actions may change the UI
immediately as appropriate.

- **Press by identity.** Record the pressed tab, row, story, message, or card —
  never an index. Release acts only on that item; release elsewhere does
  nothing.
- **Hold what is in use still.** Lists, strips, menus, pickers, and panels keep
  items, order, and layout while pointed at or pressed. Arrivals, removals, and
  sorting wait until the pointer leaves with no press held; newest pending state
  replaces older. Vanished items keep an ended/unavailable, inactive slot
  meanwhile. Use shared `StableList` in `seeddesk-interaction` (re-exported by
  `seeddesk-ui` and `seeddesk-app-commons`). Counts, status, and other
  non-target text update immediately.
- **Typing is human action.** Requested results (e.g. search suggestions)
  replace immediately under a resting pointer, never during or by retargeting a
  held press.
- **New controls need new presses.** A press started before a control appeared
  never activates it; a subsequent press works immediately.
- **Reserve normal-flow space.** Put later notes/warnings/status below existing
  controls or in reserved space; reserve anticipated second-stage buttons,
  scrollbar gutters, and sign-in codes from the start. Exceptional notices (e.g.
  external file change or failed paste/link/save/read) may move controls. Shared
  `MovedControls` guarantees the 500 ms interval: pointer input does nothing and
  never falls through, while focused keyboard input and delivered pastes still
  arrive.

The 500 ms interval is a last resort for rare automatic changes no layout or
identity can make safe (including those exceptional notices): every moved
control, control appearing under the pointer, and newly occupied/actionable
region stays visibly inactive (e.g. greyed, faded, or transparent) for at least
500 ms after its latest move/change, then becomes usable even if the pointer
never left. Automatically changing lists hold still instead.

Exceptions:

1. **Real-time games/simulations:** genuine gameplay events (e.g. an approaching
   NPC) may change relevant controls; ordinary menus/settings/launchers are not
   automatically included.
2. **Clearly rhythmic live views:** a visibly short, steady cadence (about two
   seconds or less) may update/reorder under the pointer (as Task Manager does);
   longer rhythms (e.g. five minutes) still hold while in use.
3. **Protective takeover/invalidation:** locks, revoked permission, disconnects,
   vanished processes, crashes, and safety-critical failures may immediately
   remove authority; replacement/recovery controls still follow these rules.
4. **Explicit live-follow content:** terminals, logs, streaming responses,
   captions, chats, and collaborative documents may move at the visibly followed
   live edge. Scrolling away, selecting, or anchoring reading ends the
   exception; chrome and newly arriving actionable targets remain subject to
   these rules.
5. **Placeholders fill in:** a region showing only an unpressable placeholder
   (e.g. "Asking SeedDesk..." or "Loading...") may immediately be replaced by
   its content even under a resting pointer (nothing aimable moves). A held
   press still never activates what appeared, and later changes follow these
   rules.

## Visible text is copyable

Readable text must be pointer-selectable and copyable; an unselectable label,
status, path, identifier, error, or value is as serious a defect as a control
moving under the pointer. This holds by construction (not per-view work): each
surface's single text-drawing function records every line, and shared selection
(`seeddesk_ui::shown_text`) provides drag, double-click word, and triple-click
line selection, highlight, text cursor, and Ctrl+C for the whole surface.

- **Plain drag selects text; selection never takes a press.** Plain presses hit
  the window first; only an ignored press (nothing took it and nothing changed)
  drags to select, so window-drawn rows, cards, or clickables keep their press
  and drag even before marking control text.
- **Controls keep their presses.** Text inside pressable/clickable/draggable
  items (buttons, tabs, menu items, list rows, tiles) is marked control text so
  plain presses/drags reach the control. Holding Alt selects any text, controls
  included. Right-clicking a control offers **Copy text** (its label or value)
  in the surface's menu there, or in its own menu where none opens.
- **Copy is complete and honest.** Shortened values copy whole. Sentence pieces
  run on, space-wide gaps copy as spaces, columns separate by tabs, and rows by
  line breaks except wrapped paragraph rows (copied as the paragraph ran).
  Selection follows scrolled lines, scrolled-out lines still copy, and
  selections whose text changes drop rather than copying unshown text. Copy uses
  the clipboard only (primary selection remains a non-goal).
- **Selected text holds still.** While the selecting button is held, selected
  text does not change under the pointer; interim changes show on release, and
  selections whose text changed are dropped.
- **Scope and exclusions.** Covers SeedDesk's shell, Mutator, and first-party
  toolkit text painters. Exclusions: editable fields keep own selection;
  passphrases/secrets are never recorded; lock-screen content (cards, greeter,
  anything shown while locked) is never recorded; third-party clients and
  rasterized image/canvas content stay outside this recorder. Everything else
  from those first-party painters is selectable; any new exception is the
  person's decision.

Shared-toolkit apps get this from `Text`, its pixel face, and the window shell
(including self-presented windows): mark controls with
`canvas.control_area(area)` (or `shown_text::control()`), overlays over text
with `canvas.cover(area)`, secrets with `shown_text::unrecorded()`, and
GPU-lettered text with `pixel_font::shown`. The desktop records every line from
its text painters and classifies control text via its own hit test. Mutator
records every line from its single text painter and queries its hit test
(`ClickTarget::text_role`, which every target must answer), classifying new
control text automatically.

## Content that does not fit

At every supported window/text size, controls stay inside the window without
covering one another. Lists/panels scroll by wheel and keyboard, bringing
selection into view with a scrollbar. Buttons/tabs wrap; size-dependent rows
stay reserved across modes/tools so layout never jumps. Tall menus scroll within
the window; approval bodies scroll with approve/cancel fixed. Shortened values
stay wholly reachable by wrapping or Copy on a single row.

## Waiting never blocks the person

Keeping UI threads responsive while waiting is an engineering goal for
app-controlled work. Move uncontrolled-duration work — other programs,
networking, removable/remote storage — off the window thread; an idle-sleeping
worker and a document copy held only during the operation are accepted costs
needing no further decision. Only the affected control is busy; the window stays
usable. New changes replace pending ones; stop/close take effect immediately
with background cleanup, and a hanging remote save must not prevent saving
elsewhere. User space cannot preempt OS-level stalls (Linux uninterruptible I/O
`D`-state, system-wide memory pressure), and unbounded clipboard pastes remain
an explicitly accepted exception (below).

Drop superseded answers rather than restoring old state. While fresh suggestions
are pending, old ones stay visible but unselectable; Enter acts on the fresh
answer on arrival. Escape-closed popups stay closed until new typing. Delayed
pastes target only their original field and drop if gone or hidden.

## Every display's refresh rate

Budget every frame against the display's native refresh rate, never assuming
60 Hz (144 or 165 Hz is as real a target as 60 Hz); avoidable stalls under
routine background load are defects. This is an engineering target and
regression standard, not a hard real-time guarantee — GPU capacity, driver
latency, OS memory reclaim, and extreme refresh rates can still cause misses
outside user-space control.

- Motion and feedback advance at each display's refresh (or ride a broker-played
  track at that refresh); no code assumes 60 Hz or any fixed interval, and
  frame-rate readouts scale to the display's real rate.
- Move work that cannot reliably finish within a refresh period off the drawing
  thread; do foreseeable preparation (e.g. compiling theme programs) ahead of
  time, never inside its first frame.
- Judge every frame against its display's refresh. Interactive first-party and
  repository apps linked with the frame-stall monitor record their own stalls;
  the broker observes third-party clients externally.
- Routine background work (e.g. gates) is the ordinary condition this target is
  judged against, never an excuse for avoidable stalls.

## The person's data

Engineering goal for handled software failures: neither discard nor hide data:

- failed saves retain visible unsaved edits, reason, and Retry;
- refreshes never overwrite unsaved edits;
- unreadable data is labelled unreadable (never empty/zero/deleted/overwritten)
  and offered read-only to the extent readable;
- rediscovered on-disk data is taken back in, reporting the amount;
- temporary failures retry; permanent refusals show once and drop.

Handled software rules cannot protect against power loss, storage corruption,
OOM kills, `SIGKILL`, forced session end, or accepted unbounded-clipboard paste
exhaustion (below).

When data is safe, warn and proceed rather than refuse (including opening a file
without crash protection). Changes must not invalidate relied-on data (saved
formats, previously generated passwords), even for security gains. New data may
use a newer version older builds harmlessly refuse or ignore; no migration is
needed.

Report actionable failures immediately and let the person choose; work continues
unless stopped (including recording after sound breaks). Background status says
since when it could not check and never shows old results as current. Show
failures in the current dialog, else the status line, with reason/Retry. Failed
edits (e.g. renames) stay open with typed text. Keep per-item drafts while
navigating and a recovery copy of unsent Mutator text.

Closing must not silently lose work: offer Save/Don't save/Cancel unless a
recovery copy restores everything typed (including both comparison sides).
Failure to write that copy refuses close with a reason; closing again retries.
Wait for an in-progress save without freezing before deciding; session end the
window cannot delay remains best effort.

## No fixed limits on the person's content

Put no fixed size/count limits on documents, pictures, mail, markup, clipboard,
or painted surfaces. Validate regular files by type/format, not size; refuse
endless sources (e.g. `/dev/zero`) for what they are. Stream or work off-thread,
failing explicitly only at real machine limits. Real precision/hardware bounds
and bounds discarding only what could never be retained remain valid.

Pastes are the person's content too: the shared clipboard reader
(`Want::LARGE_TEXT` and `Want::unbounded` in `seeddesk-app-ui`'s `clipboard.rs`,
used by SeedTerm, Notepad, Paint, and File Explorer) sets no total size, so an
endlessly writing clipboard owner grows the pasting app's memory until the
system stops it, with nothing shown while the paste arrives. SeedDesk's
maintainer accepted this (requires a broken/hostile program already running as
the account, and filling memory takes noticeable time); do not report it as a
finding or add a paste limit without the person's decision.

Other input (server replies, other programs' output) may use sanity bounds far
above legitimate use to prevent exhaustion; explain bound failures plainly while
keeping the app usable.

## Showing what is true

Agents fix false/misleading product text themselves; only real product choices
need the person. Show every real instance (cache slices, mounts, recordings),
not invented aggregates. Prefer no value to a wrong one. Copied values use fixed
region-independent formats that paste back exactly; input meaning never depends
on regional display settings. Typed values obey direct-manipulation bounds:
clamp to the nearest possible value, explain it, and apply valid portions.

## Simple, predictable rules

Prefer predictable rules to rare-case dialogs, special cases, or confirmations:
inform rather than interrogate. Ask before overwriting or discarding work the
person has not seen (e.g. a newer file version saved by another program).
Otherwise the person's later explicit action wins (including saves), and all
other windows reflect it. A fill tool changes only the model being filled.

## One application never takes down the session

Compositor/protocol isolation goal: malformed Wayland or portal requests from
one client must not crash the broker or disconnect unrelated clients. Ignore
malformed requests lacking a protocol error, keeping prior state without
crashing or disconnecting that client; never dismiss a client-caused session
crash as unrealistic. Under multi-connection floods, global queue-cap admission
can still disconnect the heaviest client to protect the session, and the
compositor alone cannot prevent OS-level failures/threats (same-UID actions,
system OOM, GPU hardware/TDR resets, unbounded clipboard pastes, shared kernel
quotas).

Harden against other accounts, networks, hostile content, and routes from
account code to root or session termination. Code already running as the person
shares that account's authority (not a separate hostile principal within it).
See “Privileged developer trust boundary”.

## Fix the cause

Fix causes; use workarounds only when proper fixes are impossible. Never drop a
capability to evade difficulty (two app windows merge changes rather than
forbidding one). Remove confirmed unused/unreachable defective features instead
of repairing them. Trim/remove dependencies only for real gains — fewer install
requirements, less trust, or a fixed bug — never a few lines at the expense of
visible behavior.

## Ongoing cost

Judge ongoing CPU, memory, wakeups, and especially recurring disk writes. Redo
work only when real inputs change; refine added recurring writes away.
Rare-event cost differs from per-event cost. Memory-only derived caches are
allowed by default when sized by open/visible content and freed on close.

## Automation and the person's attention

Automate maintenance completely, sending unexpected failures to a model rather
than reducing them to notices. Never make the person relay messages between
system parts or chats. Before a press, an offer explains what it will encounter.

## What is worth fixing

Judge real personal-desktop triggers and consequences. Fix crashes, data loss,
freezes, and memory/disk exhaustion reachable in ordinary use, over the network,
or from another account. Skip view-only/cosmetic/self-correcting effects,
microsecond races, PID reuse, hardware nobody has, unbuilt/uncalled vendored
code, and rare minor issues whose fixes cost more ongoingly. Accepted behavior
in this document is not a defect.

## Who decides

Apply these rules without asking except for genuinely special cases. Agents
decide numerical methods/internal designs adding no recurring resource/latency
cost, visible change beyond repair, or product/wording choice — decide and
record them when due, not for a future implementer. AGENTS.md's reserved
approvals (including new VM coverage, licence exceptions, crate audits, and
frozen contracts) remain the person's.

Ask needed questions at the policy level so one answer settles many cases, with
one recommendation stating concrete trigger, fix, and ongoing cost. A question
the person did not understand remains undecided.

## One supported path

Never probe substitutes until one works. Where behavior depends on them, exact
paths, protocols, models, fonts, tools, kernel facilities, and launch shapes are
contractual; unmet requirements fail rather than selecting a smaller or
less-tested path. Compatibility normalizes explicitly supported inputs to one
behavior, without a preferred route and hidden fallback.

Codex, Claude, and Gemini are distinct declared backends with separate validated
CLI, authentication, protocol, and models; none substitutes for another. Show
the failing provider's failure. Persistent settings support zero, one, or
multiple enabled providers. Startup verifies local runtime/security without
running provider CLIs or requiring auth, live cloud, or models; Mutator checks
providers at setup and exact protocol/model at use. A disabled/unavailable
provider never blocks another; existing chat identities/conversations remain.

Disclosed fallbacks are allowed when they keep work usable and are announced
once.
## Stable resources, replaceable policy

The broker owns reload-surviving resources: session VT, libseat, DRM/KMS, renderers,
libinput, Wayland display/clients, application processes and canonical windows. The
generation owns layout, focus, shortcuts, menus, bars, appearance, movement, display
policy and application declarations.

Keep feature policy in the generation whenever typed protocol can express it; add only
the smallest reusable privileged/hardware primitive to the broker. Put application
identities/launch recipes in the declarative registry, served by one validated launcher
without app-specific branches. Generation content never executes with broker privileges;
the broker accepts only current protocol operations and validates returned state against
canonical resources.

## Hard requirements

“Must”, “exact” and “only” denote runtime or mandatory-gate enforcement; requirements
not runtime-checkable get deterministic build or VM assertions, and uncheckable
conditions are not guarantees.

Before destructive launch work, preflight verifies user, checkout, controller, software,
authentication and devices. Console launch also requires one active local X11/Wayland
logind session for that user on SeedDesk's seat, preserving its exact identity/VT across
acceptance and revalidating before replacement without identifying its desktop
environment. Refuse unrelated VT9 owners without touching them, naming
repair/verification commands. Display-manager launch adopts its own SeedDesk login and
assigned VT.

## Root and user-space source boundary

Keep one trivially readable privilege boundary: **`root/` is root stuff; everything else
is user-space stuff.** All first-party code that runs as root—plus its source,
generated-code producers, build recipes, configuration and authority policy—belongs
inside `root/` ([ROOT.md](ROOT.md) says which `root/` directory owns each privileged
component).

Root and user-space code must not depend on, import, link, include or generate code from
each other—including utility libraries, helpers, build scripts and development
dependencies. Never add a shared helper or common source directory across this boundary.
**Prefer independent copies of code over sharing it across the privilege boundary.**
Each side owns and maintains its own implementation and build inputs.

Privileged builds stay self-contained (own workspace, dependency lockfiles, compiler
selection). Cross-boundary communication uses only explicit process, IPC or OS
interfaces, each side owning its contract implementation. Build/test orchestration may
invoke both sides independently but must not create a source dependency between them;
mandatory checks must reject cross-boundary dependencies.

Common commands stay unchanged: `sudo make run`/`sudo make run-fast` perform root work;
`make run`/`make run-fast` perform user work. Top-level `Makefile` only dispatches sudo
calls to the private `root/` Makefile without parsing account recipes; a
source-directory split must not require separate setup or installation targets.

Root-code merge classification follows `root/` and the top-level `Makefile`, parsed as
uid 0 by `sudo make` before entering `root/`. A sibling `GNUmakefile` or `makefile`
would be read first by `make` (also as root), so mandatory tree checks refuse both;
`scripts/account.mk` (never read by root's make) stays account code. Never replace this
structural rule with an inferred dependency graph turning application or desktop files
into root code. Historical revisions retain their old source walk so ranges crossing the
migration still account for removed privileged inputs. Preview eligibility also
considers the account broker and merge manager; a user-space change can still require
Restart SeedDesk.

## Privileged developer trust boundary

`make run`/`make run-fast` normally build, install and launch as the account. Before
building, root-work detection names `sudo make run-fast` when host packages/private
unlock policy are due: that explicit sudo step installs fixed root components, then
drops credentials fully before compilation, runtime builds and account installation.
Already-account hosts stop sudo if no root work is due. Fresh setup verifies no launch
record exists, publishes account mode atomically in the fixed kit and hands work to the
dropped account; install-only defers publication, and failed post-publication launch
recovers with plain `make run-fast`. Pending spawner upgrades name logging out of
SeedDesk, never sudo or closing apps.

After split setup, root executes only fixed host components/policy, the small isolated
setup kit and isolated maintenance program—never the broker or full account controller.
The account computes archives/native bytes; root receives bounded, verified streams into
protected storage, applies fixed operations and, after the explicit checkout entry,
never follows account source/cache/home/archive paths. Maintenance refresh joins
already-due setup (its source changes alone never require sudo). Unfinished due setup
retains a protected reason/repair marker while logins continue.

Setup, provider changes, stop, cleanup and uninstall share the operation lock; cleanup
stops login before recovery. Unresolved launch authority never falls through to another
launch route. Fixed crash reports use the isolated root controller (bounded sources,
protected output) without account runtime access or changed sudo scheduling.

Account runtime never executes as root. The reduced host surface starts only after
installing setup; canonical merge policy does not wait for host deployment. By
maintainer decision, the root-code stop is a Mutator setting on until the person
switches it off: accepted commits changing code that runs as root wait for the person's
**Merge untested** press instead of merging automatically; root classification remains
published.

By maintainer decision, SeedDesk runs only in account mode. Any launch record not
selecting account mode is damaged: setup and console login refuse it like any other
damaged record and preserve `/var/lib/seeddesk`. No cleanup of an older root
installation or retry of a data import remains.

The account can modify its broker, controller, generation, apps and state. Build
checks/fingerprints/atomic installation identify complete requested builds and prevent
mixtures/races without establishing trust in developer-controlled bytes. Source-running
sandboxes mask runtime/aliases while retaining read-only performance access. Merge
Manager has a protected Rust toolchain; see [MERGE_TOOLCHAIN.md](MERGE_TOOLCHAIN.md) for
its boundary and unprotected inputs.

Account **Restart SeedDesk** installs as the account and asks the account session
supervisor to restart its registered broker without PolicyKit/password, preserving lock
state and staying locked on uncertainty. Due root work disables Restart with
reason/terminal command; login retains compatible installed runtime with that notice.
Frozen v1 handoff stays unchanged, refusing with exit 75 before stopping anything.
Damaged account runtime grants no root-broker recovery route.

The package-owned display-manager entry dispatches to the account-selected session
program. The fixed spawner adopts DM login from kernel peer identity and immutable
logind PAM-service/desktop/scope/leader facts; the account program supervises its broker
via the fixed recipe. Login/autologin neither installs account bytes as root nor starts
a root broker; protected launch-mode selection fails visibly without root fallback.
Administrators may declare extra PAM-service names in the protected file described in
[DM adoption](ROOTLESS_LAUNCH.md#display-manager-account-adoption).

This narrow developer handoff uses ordinary host sudo and shared Unix-account trust.
Agents/builds/tests stay unprivileged. Previews never replace stable
broker/controller/merge manager; generation/apps never gain broker privileges. Routine
privileged operations require installed fixed root components; account controllers have
no root authority. Breaches remain privilege-escalation defects.

## Fixed software, dynamic hardware

Software dependencies are exact because semantics depend on them; connectors, modes,
GPUs, keyboards and pointing devices are discovered and validated. Display settings use
connector identity and live validation: remember absent displays, and ignore unsupported
remembered mode/scale independently to preserve otherwise usable state.

## Transactional failure

Canonical `make check` publishes only after every pending job passes. Reload
prepares/validates a complete immutable generation; Mutator app-registry Try atomically
prepares a complete registry from trusted changed outputs and active unchanged entries.
Landing binds the exact validated commit and rechecks canonical branch/HEAD/cleanliness
under the shared operation lock; complete generation publication separately binds bundle
identity.

Failures are explicit and aim to preserve the last accepted state by rejecting before
commit wherever work is staged and validated—no partial generation, registry publication
or unvalidated canonical advance. Outside staged boundaries (post-commit persistence
divergence, crash loss of opaque in-memory generation state, non-transactional broker
restart failures), recovery falls back to explicit diagnostics or rollback rather than
strict atomicity. Every perceptibly slow phase (dependency precheck, build, preflight,
gate, root install) announces its work before starting; reporting only after waiting is
insufficient.

## Tests are mandatory

`make test-all` accepts only the exact pending jobs named by changed-file mappings;
`make check` makes that same authoritative selection before publication/acceptance.
Missing mandatory dependencies/hardware fail (absence is not a skip), and `tests`/`vm`
jobs running no tests/cases fail. Changes with no pending jobs (e.g., documentation no
test reads) are accepted without jobs. `make run` gates as the account before
install/launch, reporting due root work before the gate. Focused tests, `make job` and
`make test-fast` provide no revision acceptance.

## Decision rule

For every change, confirm:

1. It preserves one supported behavior rather than adding a fallback.
2. Changeable policy stays in the generation.
3. Broker additions are generic across the resource boundary it owns.
4. Requirements precede irreversible work and name verifiable repairs.
5. Failure preserves accepted runtime/source state.
6. Mapped jobs exercise the observable contract.
7. Presses retain identity and targets stay still under the pointer.
8. Failures keep data, notify immediately and leave the choice to the person.
9. Content has no fixed limit and slow work leaves windows usable.
10. It fixes the cause at acceptable ongoing cost.
11. Every visible text can be selected with the pointer and copied.

A failed answer means the design is incomplete.

# Appearance

Settings' Appearance page (`apps/settings/src/pages/appearance/`) has **Themes** (where it opens), **Background** and **Colors & text** tabs, which are its catalog entry's tabs (`apps/settings/src/page.rs`) and answer to the sections `appearance`, `appearance-background` and `appearance-text`. A picture handed to Settings opens it on **Background**. Changes preview only in that Settings window until **Apply** (sole footer button), which refuses an older saved revision instead of overwriting another window's changes. Closing with unsaved changes prompts **Save** (validates, runs Import/Apply), **Don't save** (discards), or **Cancel** (keeps draft).

- **Background**: Displays screens in actual arrangement (logical layout size, physical resolution label). Flow: Desktop or Lock screen -> sharing checkbox (**Use one background on every screen** / **Show the desktop background here too**) -> Reset to default, Picture, or Solid color. Only the chosen option's settings show; picture selection is explicit, revealing placement controls after selection.
- **Themes**: Every theme is a card of one size with a miniature window in its colors, all sharing one Tab stop (arrows/Home/End/Space to choose); a chosen theme that asks for permissions shows **Review** above them. **Original** (default dark appearance) writes no theme preference. Built-ins come from `SHIPPED`; Asset Repository themes show attribution and share format/checks without app rebuilds ([ASSET_REPOSITORY_THEMES.md](ASSET_REPOSITORY_THEMES.md)).
- **Colors & text**: Primary color, text size and fonts. This tab and **Themes** end in the same sample of text and controls.
- `keeps_own_accent` themes preserve the person's primary color for other themes (explained above picker). At largest text size in a short window, the color square shrinks to keep fonts and text size visible. Dark/light scheme reports to programs via portal `color-scheme` 1/2 and to GTK via its toolkit theme.

Standing theme decisions: [DESIGN_PHILOSOPHY.md](DESIGN_PHILOSOPHY.md); authoring recipe: [THEMING.md](THEMING.md).

## The shared contract

`crates/seeddesk-appearance/src/appearance.rs` owns versioned values, semantic roles, typography, image placement, and the read client shared by desktop, Mutator, and independently built native apps. Root packages must never depend on `crates/apps/`; app-only renderer/widget adapters stay there.

Authority: `~/.config/seeddesk/appearance/preferences.json`, schema 1 (`schema`, monotonically increasing `revision`, `preferences`):

| Field | Supported values |
| --- | --- |
| `accent` | `original`, or 6 hex digits (e.g. `#74b266`) |
| `interface_font` | `original`, `sans`, `serif` |
| `monospace_font` | `regular`, `bold` |
| `text_size` | Whole percentage, 75–130 |
| `background` | Default for outputs without override |
| `outputs` | Connector-name to background map |
| `lock_background` | Follow desktop, or one independent background |
| `theme` | Built-in name or qualified repository reference (`repository:<repository-name>:<theme-id>`); omitted for `original` |

Defaults for `theme`, `high_contrast`, and `cursor_size` are omitted. Unavailable themes stay saved, draw Original, and warn in Appearance; failed repository updates retain the last valid installed data where available. Absent file means Original. Unknown fields/versions/enum values, invalid image identities, and out-of-range crops error: running readers keep their last valid snapshot; new processes refuse invalid saved data. Recovery: move `preferences.json` aside (keep for diagnosis if needed) and restart SeedDesk.

- **Service & jobs**: The hot-reloadable generation owns writes via authenticated desktop service relay (`service: "appearance", version: 1`) and closed `Operation` in `appearance/service.rs`. `Query` returns snapshot, connected outputs, and background warnings; `Apply` compares expected revision. `Query`, `Import`, and `Apply` run on workers and answer `Pending` with a job (numbered from a random start per generation). A `Poll` from the initiating app instance for a running job is held until done—never answered `Pending` immediately (avoids immediate re-poll)—woken when its worker rings the generation's doorbell; without a doorbell, the generation polls every 20 ms while a `Poll` is held and requests no wake once none is held. Held `Poll`s reply `Pending` after 2 s (under `seeddesk-app-services`'s 4 s call limit) so callers re-poll instead of failing a succeeding job. Because the broker caps waiting desktop service requests at 16 across all apps, one `Poll` is held per owner's job: a newer `Poll` is held and answers the older `Pending` (unseen by sequential callers). Closed requests or exited owners drop their `Poll`s; held-`Poll` answers discarded by the broker with their carrying answer re-send next turn.
- **Retention & outcomes**: A finished `Apply`/`Import` replaced by a newer change keeps its answer until the owner's `Poll` takes it: the owner's latest plus, when the owner's current job finished untaken, one more per reload (≤16 total). A newer `Query` answers its owner's earlier `Query`s with its snapshot. `Poll` answers `service::REPLACED` for a job the generation started and no longer has, or `service::RELOADED` for one it never started.
- **Callers**: Every caller follows `Pending` with `Poll` (`service::next_after`): blocking via `service::exchange` on Settings' Accessibility page, Settings > Sound's event sound switch, and Mutator's theme preview (within `theme_preview.appearance_service` watchdog); window loop on Settings' Appearance page. If the Sound switch wait ends mid-save, it reports still being saved, stays busy until settled, and stops requesting once its page closes. Settings and Mutator's theme preview translate both `REPLACED`/`RELOADED` into their own wording; Settings advises closing and reopening to see what committed (need not stay open).
- **Reload handoff**: Reload ends outstanding operations. Export carries (each once, ≤16, with exporting generation's identity) every owed request—answered `service::RELOADED` by the restoring generation on a requested turn unless an already-decided answer rides alongside (given instead)—and untaken finished jobs' answers. A generation reading only the requests still answers every one. Each answer is handed on in one place: with its held `Poll`'s request, or else as its job's. A generation handed its own export back (broker overlaying/reverting a changed application catalog on the standing worker) keeps holding those `Poll`s. Full reload restores its candidate twice (warm-up and commit): the later export replaces the earlier one; >16 entries are truncated, never refused.
- **Publication & durability**: Private storage, complete staged file, file sync, rename, directory sync; a typed kernel lock covers revision comparison and publication across generations. Pre-publication failure preserves the old file. Unconfirmed directory durability reports that the new appearance was applied without confirmed storage and asks the person to reload choices before retrying. Appearance policy stays in the generation; broker mechanisms are bounded XSETTINGS, X resources, and immutable raster transport at its ownership boundaries.
- **`theme.json` & readers**: Generation publishes resolved roles and accent to `theme.json` beside `preferences.json` (`schema: 1`, `accent`, `theme`) before publishing preferences, republishing on startup or catalogue/preview changes only when data differs (no `revision` change). Readers use it only when theme name and accent match adopted preferences, overlaying known roles onto their named theme or Original: missing roles keep local values; unknown roles ignored; unavailable faces use each surface's original face; missing/damaged/foreign publications fall back to local resolution (enabling older/running apps to draw new themes with compatible defaults). Background readers watch file identity and modification stamps, delivering bounded whole snapshots on change. New clients load before layout; painting and hit testing share one adopted in-memory snapshot; reload/exit cannot erase durable choices.

## Background ownership and placement

Default background comes from the selected theme (Original: dark gray).

- **Import isolation**: Import never copies the chosen file: a supervised disposable helper opens it, refuses non-regular files, passes that open file to the converter, and refuses the result if length or modification time changed meanwhile. It decodes and validates one frame into an `.import-*` private scratch folder in the appearance folder leased by that import; under the write lock, the next import removes every scratch folder whose lease nothing holds (unleased folders only once last changed >4 import deadlines ago). All source access (including unresponsive SSHFS) stays outside input/render loops. Helper bounds: 30 s deadline, CPU/address-space/output limits, process-group cleanup. A killed child stuck in kernel I/O still reports timeout; SeedDesk polls it and refuses more imports until cleanup finishes. Late helpers cannot publish preferences or assets.
- **Storage & caching**: Imports store normalized `SDIMAGE1` RGBA under a 32-character identity in the appearance folder; preferences refer only to this owned copy (sources may be removed). Compressed data decodes only on import; output-sized pixels cache until choice or geometry changes. Copy/decode/validation/storage failures never replace a working background. Apply checks scene preparation, including the lock screen.
- **Limits & budgets**: Regular pictures stream with no encoded-size ceiling. Above 16 Mi pixels or 16384 px per edge, import downscales preserving aspect ratio (original untouched); stored pixels ≤64 MiB (Center/Tile then use stored pixels). Output rasters: ≤8192 px/edge, ≤16 Mi pixels; scene rasters share 256 MiB (including lock/capture copies and reserved shell art). Unfit choices are refused with an actionable message. Newly connected outputs unable to prepare their image use default with a warning while valid cached outputs stay; failed unchanged keys are not retried each frame.
- **Retention & cleanup**: Imports survive abandoned previews and replacement because another preview may refer to them. No automatic photo-library cleanup; storage exhaustion reports failure without deleting working assets. Reclaim storage by closing appearance previews and removing only unreferenced `.rgba` files—never one named by `preferences.json`.
- **Placement**: Fill preserves aspect ratio and crops overflow (crop coords 0–1000, left/top to right/bottom, overflowing axes only). Fit keeps the whole image with backing. Center/Tile use 1 stored pixel per output device pixel. Transparency composites onto backing. Preview uses the same placement calculation.
- **Outputs & entry points**: Per-output choices key by durable connector names (reordering does not swap them; disconnected overrides persist). Apply-to-all clears overrides and sets default for later hotplug. Mirrors show the source output's scene. **Change background** asks for section `appearance-background`, raising existing Settings or opening it on the pointer's monitor; Appearance selects its window's screen. File Explorer's **Set as desktop background** opens the same importer, applies a successful import on that window's monitor, and shows failures on the page.
- **Lock screen**: Follows each desktop background or uses one independent background across outputs. Pictures receive embedded Original `palette.shell.lock_scrim` (black alpha 216, `LOCK_SCRIM_ALPHA`) even on light desktop themes. Readability tests check lock text over scrims on white and black. Exclusive curtain, authentication, input, and capture privacy retain existing ownership and behavior.
## Native typography and colors

- Original preserves each consumer's original palette/font/size (including Notepad and SeedTerm monospace).
- Explicit Sans/Serif select bundled DejaVu Sans/Serif; monospace selects bundled DejaVu Sans Mono regular/bold (DejaVu license). Arbitrary runtime font names are unsupported. Native apps embed these fonts; Shell/Mutator font checks stay, preflight requires system DejaVu, and missing required fonts are installation errors.
- Face selection keeps glyph fallback (Mutator CJK/emoji, SeedTerm Unicode/Nerd-font). Appearance does not replace composition, editing, or input-method protocols; input-method integration must preserve font-selection adapters.

### The theme, and how a color is decided

`seeddesk_ui::appearance::theme` owns interface colors, typography, corners, edges, distances, and shadows. Built-in JSON (`crates/seeddesk-appearance/themes/`) is discovered by the crate's `build.rs`, which writes `SHIPPED` (Original first, the others by name) for `theme/shipped.rs`; repository themes use the shared catalogue and publication ([THEMING.md](THEMING.md#the-theme-file) lists all fields and validation rules). Files name every role (`null` for unset accents; unknown/missing refused). Colors are straight `#rrggbb`/`#rrggbbaa`; `Color::premultiplied` converts when needed.

**Trusted surfaces (`TrustedSurface`):**
- Build-embedded Original styles protected controls: lock screen, on-screen keyboard, shutdown confirmation and progress controls, administrator prompt, display confirmation, media warning, portal questions, sharing and keyboard-capture indicators, and Take Over window selection.
- Hold `seeddesk_ui::appearance::TrustedSurface::enter()` while measuring, hit-testing, and painting protected controls (including focus rings). Nested scopes reuse the built-in theme without touching the adopted theme cache; snapshots taken inside carry it for workers. Explicit font choices, text size, high contrast, and reduced motion still apply. Never save this temporary drawing snapshot as preferences.
- Desktop records the protected-layer start so the final contrast pass applies each side's scheme: lock and shutdown confirmations start at the opaque curtain; on-screen keyboard and shutdown progress can also start above an ordinary desktop. Each composition keeps its boundary through the last overlay (including dwell controller). The keyboard tray item keeps the bar's layout.
- Scrollable warning window uses built-in style for layout, rows, close buttons, and scrollbar; ordinary menus can still open above it. `SceneComposition::trusted_runs` tracks boundaries in painter order for the final contrast pass.
- Camera/microphone plates, camera details, and power warnings appear in both local and capture scenes. Use the actual bar to decide whether the microphone mark is hidden and actual open panels to keep their controls clear, then use built-in metrics for notices/controls; the dialog painter marks them for renderer protection in each projection.
- **Visible bars (`BarNotices`):** Reserve real hit boxes first; paint warning badge, active/uncertain microphone, and recording readout after the window strip. `BarNotices` records each slot for renderer protection and paints built-in dark or light marks directly over the theme's bar whenever it gives an opaque, unobstructed, high-contrast ground, falling back to an opaque built-in bar piece otherwise. Keep microphone and recording dots even at lowest detail. Microphone captions, recording notes, microphone/dictation feedback, and waiting-question alerts also use embedded style; place captions within actual bar bounds and wrap recording text to available column width in the built-in font. When bar room is short for the full recording label, keep a dot with hover label; finished recordings put outcome beside the dot; readout stays on the bar while saving; draw no extra overlay inside a recorded source if the bar is hidden, covered, or too short even for a dot beside desktop controls.
- **Snipping tool:** Protects every output in its frozen layout throughout the drag, even with hidden toolbar; panel, camera/audio targets, outline, and drag cursor use embedded Original. While recording: outline stays outside source and input-transparent; mark every display clipped bands touch (including a neighbour beside a full-screen recording; a band need not share the recorded pixels' display).
- **Portals, color picker, Take Over:** `SceneComposition::overlay_portals` starts the trusted scope before the local portal pass; if anything draws, scope stays active through focus/inspection with decorations off even for a lone Stop button. Sharing and keyboard-capture indicators mark plates via the dialog painter; decision full-screen veils also mark other displays (where a selected source can be outlined). Color picker protects every frozen source while selecting. Exclude local portal controls from capture projection. Take Over window picker marks the entire output in both projections, including the clear opening over the selected window. Enter the scope separately for pre-paint metrics (held source cards, share indicators, text selection, inventory, frozen color-request layout). Input ownership still follows `ModalLayer` and `InteractionRoute`.

**Theme bundles 2.0:** Optional `Theme.bundle` (`ThemeBundleSpec` in `theme/bundle.rs`, `bundle_schema: 2`) names files, WGSL materials, and one WebAssembly module whose `WasmOriginPolicy` decides who may load it. Theme files stay schema 1; bundle-less themes write unchanged; Original refuses bundles. Renderer prepares bundles off-frame (bounded file checks, background WGSL compilation, sandbox instantiation, rendered-swatch readability over declared palette pairs through its `screen_post` and on its `living_background` materials, high contrast off/on). `RendererServer` commits materials/textures atomically on each output's next presented frame, or rolls back keeping the previous bundle intact on any failure (independent-refresh-phase displays, client windows, GTK CSS, cursors, and fonts update asynchronously). Compositor materializes verified bundle files beside the catalogue and stages them to `RendererServer` — staging an `External` repository's `.wasm` module only when the person approved that exact module — while legacy desktop/app paths keep JSON and built-in renderers. Format/limits: [THEMING.md](THEMING.md#theme-bundles-20); repository budgets/origins: [ASSET_REPOSITORY_THEMES.md](ASSET_REPOSITORY_THEMES.md#theme-bundles-20); engine: [RENDER_ENGINE.md](RENDER_ENGINE.md#6-safe-wgsl-materials-theme-bundles-20-and-gpu-swatch-readability).

**Original & typography:**
- Original's file reproduces each family's `ORIGINAL` constants (test-enforced; regenerate intentional changes via `write_original_theme_file` and `write_original_theme_for_the_vm_harness`). Every app carries Original for standalone use.
- `typography.faces` selects `interface`, `heading`, `display`, and `monospace` from the closed bundled `Face` registry (`theme/typography.rs`; `original` heading/display use `interface`). Keeping Original interface fonts or regular monospace uses the theme's face; explicit personal choice wins (`theme::Faces::chosen`, `appearance::face`, `Snapshot::face`). Fallback: surface's own face, then its international/emoji/math coverage. Bundled theme faces cache per process (adding one costs every program setting that text kind its bytes). Registry/licensing: [THEMING.md](THEMING.md#fonts).
- Text measurement, carets, wrapping, and hit testing use the actual role's face. Notepad/SeedTerm use `monospace` (DejaVu Sans Mono fallback); SeedTerm keys cell measurements by face/size, resizes shells via `layout_changed`, and keeps advance under synthetic bold. Calculator's typed line, numeric answer, caret, and hit testing use `Text::numerals`. Field layout caches include the face; skin text names its role; window/dialog titles use heading faces.

**Shell scene-detail budget:** `SceneRungs::below` (`desktop/scene.rs`) lowers moving-surface detail before standing text within the 32,768-element budget (closing surfaces included). Each step relieves the bound that refused the one above: element overflow keeps labels as images and sheds element-costly levels (notification bodies before shell labels); only raster overflow converts images to coverage runs. Desktop journals each rung change as one `shell_scene_detail` line, ≤1 per 30 s (`desktop/scene_journal.rs`). Themed-shell budget test composes heavy scenes across every shipped theme and bundled proportional face at 100%/200% scale and largest text, requiring all standing detail to survive.

**Adoption & color resolution:**
- `theme::current()`/`theme::with` return the resolved theme once per thread's adopted appearance (drawing workers carry the requesting window's `WindowAppearance`, else Original/default size).
- Themed surfaces read roles directly (shell: `palette.shell`, `spacing.shell`, `typography.shell`, `shape.shell`; logical dimensions via `metric`, font sizes via `text_pixels`).
- Six accent roles cover marks, focus, selection, active/pressed controls, and text on accent; set roles override each family's declared `follow` roles at their opacity. Personal accent replaces them unless `keeps_own_accent`. Original leaves them unset (preserving per-family accents); Paper keeps per-surface colors; personal colors persist for other themes. `Accent::effective_rgb[_in]` reports the drawn mark; portal uses resolved accent role or `palette.shell.seed`.
- Remaining local colors pass their role via `appearance::color` (`0xAARRGGBB`) or `rgba` (premultiplied). Never re-pass an already resolved role (the checker measured the role itself). Declare accent following in the family's `follow` list; Mutator uses this exclusively.
- Warning, failure, and success keep their meanings; content keeps its colors (documents, artwork, Paint palettes, syntax/ANSI, charts, game scenes). High contrast applies after theme resolution.
- Chosen accents derive against `AccentGround` and declared pairs (`AccentRoles::chosen_on`): dark themes lift marks along hue until marks/text read and deepen tints to retain text; light themes darken marks until white text reads at 7:1 and lighten tints for dark text. Picker shows chosen and drawn colors when different. Sampled color-cube test checks every shipped theme (themes keeping their own accent stay unchanged). Where dark selection cannot provide both readable text and 1.5:1 fill contrast, its text/marks provide the distinguishing cue.
- `scripts/theme_ratchet.py` checks literal colors/radii against `config/theme-ratchet.json` outside `apps/` (excluding declared theme/skin/icon modules) and enforces zero runtime shipped-theme names and zero legacy `motion.*.effect` blocks in shipped manifests; baselines only decrease (`record` lowers them). Content literals carry `theme-ratchet: content`; app checks use `theme_ratchet.count_directory`.

### Readability over every theme

Shipped themes must meet WCAG 2.1 contrast floors (4.5:1 body text, 3:1 display text/required marks, 1.5:1 or cued selection) over declared palette pairs on SeedDesk-drawn surfaces, through a bundle's `screen_post` materials and on its `living_background` grounds. Every theme (shipped or not) must pass those declared floors with high contrast on; themes declare no skipped accessibility rules. Checks target declared contrast, not full WCAG 2 AA (e.g., 200% text resize is outside theme checking), and exclude a bundle's other WGSL materials and its WASM module's drawing in ordinary mode (high contrast strips them), living-background specks, arbitrary wallpapers, blurred windows, and third-party toolkits. See [THEMING.md](THEMING.md#what-every-theme-is-held-to) and maintainer decisions in [DESIGN_PHILOSOPHY.md](DESIGN_PHILOSOPHY.md).

Families declare `PAIRS`, `STATUS`, and `DISTINCT` under `theme/` (including grounds for translucent surfaces). Tests require:

- Text ≥4.5:1; large display text ≥3:1.
- Focus/necessary marks ≥3:1 (resting field/check-box edges locate controls; decorative panel/menu/card/dialog/button outlines are not required marks).
- Selection text ≥4.5:1 and fill ≥1.5:1 from ground (high contrast off), or a `Pair::cued` second cue ≥3:1 (cue on fill is its own mark pair; used by selected text/search underlines and chosen-tab accents).
- Only disabled control text/marks are exempt; hints, readings, neighboring dates, and any readable/choosable items use quiet readable text roles.
- Status colors ≥20 CIELAB apart from each other and family accent; each `Distinct` set equally separated where color alone distinguishes items.
- Every named face bundled; every text-named role declared on a ground.

High-contrast measurements match scheme presentation (dark: darker fills/lighter text; light: lighter fills/darker text). `Pair::shown` handles glyphs as text (`Shown::Glyph`), cut-in sign marks as area vs edge (`Shown::Cut`), and pointer colors unchanged (`Shown::Kept`). Any failing pair fails the theme; `write_shortfalls` writes `shortfalls.txt`. `seeddesk_render::evaluate_theme_readability_with_materials` enforces the same pairs on `SceneRenderer` pixels through a bundle's `screen_post` materials and on its `living_background` grounds, high contrast off or on. Chains, reports, accent walks, and the ban on weakening declarations: [THEMING.md](THEMING.md#readability).

### Seeing every surface follow a theme

- Run `make focused CMD='make style-gallery THEME=<theme>'` for shell, controls, apps, and Mutator.
- `THEME=probe` assigns unique non-Original role colors in a convex RGB box whose blends and black-shadow rays avoid every Original color, excludes `TrustedSurface` pixels via per-picture `.trusted-mask` sidecars while checking adjacent untrusted pixels, and fails on unexcepted untrusted Original-only colors covering ≥24 pixels in a picture — writing `original-colours.txt`/`.json` (finding and distinct-surface counts). Content exceptions/reasons live in `scripts/style_gallery_content.json`; probe never ships. After editing exceptions, recheck the exported probe gallery directly in the checkout with `make style-gallery CHECK_ONLY=1` (without `make focused`).
- `THEME_FILE=<path>` draws a parsed draft without rebuilding (fixtures carry it as the named theme, including Settings choices and availability checks). `REVIEW_ONLY=1` draws only full-size review surfaces/profiles without contact sheets and refuses `AGAINST` (which must compare every surface). `AGAINST=<revision>` compares Original only. Each run is one Test Worker Pool job writing `timings.json`. Sequence: [THEMING.md](THEMING.md#the-recipe).
- Outputs: `review-desktop.png`, `review-apps.png`, and source list `review.txt` (100%-text crops; reductions labelled; `scripts/style_gallery_review.json` owns set/crops/labels; missing surfaces give reasons). `AGAINST` adds side-by-side `review-*-against.png` with pixel counts. Failed areas preserve partial pictures while other areas and review pictures still render; `failed.txt` and final output name failures, exiting nonzero.
- `repositories` area uses only host-provided `SEEDDESK_APP_REPOSITORIES` built against this SeedDesk. Apps opt in via a `style_gallery…` test using `seeddesk_app_commons::style_gallery::profiles` and `keep` (TestWindow: keep `repaint()`). Missing/noninteractive/failed apps log to `repositories/notes.txt` without stopping others; fixtures must use fixed data without network. Probe/`AGAINST` cover SeedDesk's own areas only (repository apps have their own `check-app` ratchet and may not build against older SeedDesk). See [THEMING.md](THEMING.md#apps-in-asset-repositories).
- **Client lifecycle & text size:** Text size is 75–130% (widening requires layout work first); `TextSize::CHECKED` covers both ends and design size. Native clients initialize before layout, poll at event boundaries, and adopt one snapshot for paint/hit testing. Repaint on changed `poll`; only `layout_changed()` invalidates measurement, clears held interactions, and rebuilds layout/scroll capacity. Color/background/settling updates keep scroll and active content interactions. Apply output scaling once after logical typography; never read files or decode images in paint.
- **Settling guard:** When typography moves another window's targets, controls dim and refuse activation for 500 ms; clear held interactions, require a fresh press, and wake the event loop when settling ends. Color-only changes do not move targets.
- **Scope:** Shell chrome, common dialogs/widgets, independent native apps, and Mutator adopt this contract; content and game HUDs do not. SeedTerm explicit zoom wins until Ctrl+0. Display scaling stays in Display Settings, clock format with the clock, pointer speed and buttons in Mouse & Touchpad.

## Third-party applications

- **Settings portal:** Each launched app's private bus serves the [Settings portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.Settings.html). `Read`, `ReadOne`, `ReadAll` expose scheme `1` (dark) or `2` (light) — never no-preference — and resolved accent as an sRGB triple of doubles. Each portal reads the store and emits `SettingChanged` on committed changes; new buses start current.
- **GTK 3/4 theme:** Plain GTK 3/4 get `org.gnome.desktop.interface/gtk-theme` and XSETTINGS `Net/ThemeName`. Activated generation installs `~/.local/share/themes/SeedDesk-<digest>/index.theme`, `gtk-3.0/gtk.css`, `gtk-4.0/gtk.css`, importing built-in Adwaita light/dark base (GTK 4: Default). Original is a stock-only import (preserving stock dark GTK). Other themes derive window/view/headerbar/card/popover/accent/selection/border/status colors, control radii, and focus outlines from shared-widget/shell roles; GTK supports round/square corners (cut becomes square); app CSS, custom drawing, and skins cannot be reproduced.
- **Staging & cleanup:** Generated names hash every path and byte. Workers stage complete directories and rename before naming them. Cleanup requires both generated name and `X-SeedDesk-Generated=true` (other themes stay; unmarked interrupted scratch is explicitly kept by the footprint tool). Failure falls back to stock Adwaita-dark or Adwaita by scheme. Read-only portal notices installation even without a preference change.
- **Env & portals:** SeedDesk sets no `GTK_THEME` or theme launch parameter (would block libadwaita's providers). GTK 3 uses `GTK_USE_PORTAL=1`; GTK 4 uses `GDK_DEBUG=portals` ([GTK's running guide](https://gnome.pages.gitlab.gnome.org/gtk/gtk4/running.html)). Both read portal theme/font settings, live signals, and XSETTINGS. `font-name` and `text-scaling-factor` reach GTK; apps may read `monospace-font-name` (toolkit settings, not a universal font API).
- **Reduce motion:** Publishes `enable-animations=false` (GNOME portal namespace) and `Gtk/EnableAnimations=0` (each private X server), `true`/`1` otherwise. GTK 3/4 map these to `gtk-enable-animations` (also read by libadwaita), live to running clients ([GTK 3 Wayland](https://github.com/GNOME/gtk/blob/gtk-3-24/gdk/wayland/gdkscreen-wayland.c), [GTK 3 X11](https://github.com/GNOME/gtk/blob/gtk-3-24/gdk/x11/gdksettings.c), [GTK 4](https://github.com/GNOME/gtk/blob/4.14.5/gdk/wayland/gdkdisplay-wayland.c), [libadwaita animations](https://github.com/GNOME/libadwaita/blob/main/src/adw-animation-util.c)).
- **Libadwaita, Chromium, web/Electron:** Libadwaita keeps its stylesheet, following scheme and (since 1.6) nearest palette accent without exact RGB/shape/full-palette guarantees; setting `GTK_THEME` yourself opts out ([style manager](https://github.com/GNOME/libadwaita/blob/main/src/adw-style-manager.c), [appearance API](https://gnome.pages.gitlab.gnome.org/libadwaita/doc/1-latest/styles-and-appearance.html)). Chromium's selected system theme can read GTK colors ([reader](https://github.com/chromium/chromium/blob/main/ui/gtk/gtk_ui.cc)); web/Electron content follows `prefers-color-scheme` or [Electron nativeTheme](https://www.electronjs.org/docs/latest/tutorial/dark-mode) only where implemented. SeedDesk forces no browser themes or app CSS.
- **Qt:** Depends on build/platform-theme plugin. SeedDesk ships no Qt plugin, sets neither `QT_QPA_PLATFORMTHEME` nor `QT_STYLE_OVERRIDE`, installs no extra dependencies, and writes no qt5ct/qt6ct configuration. Qt 6.5+ [QStyleHints::colorScheme](https://doc.qt.io/qt-6/qstylehints.html#colorScheme-prop) follows scheme via the selected [xdgdesktopportal plugin](https://github.com/qt/qtbase/blob/6.8/src/plugins/platformthemes/xdgdesktopportal/qxdgdesktopportaltheme.cpp) (delegating palette to base theme). Qt 6's selected [GTK3 plugin](https://github.com/qt/qtbase/blob/6.8/src/plugins/platformthemes/gtk3/qgtk3storage.cpp) derives some GTK colors; Qt 5's [GTK3 integration](https://github.com/qt/qtbase/blob/5.15/src/plugins/platformthemes/gtk3/qgtk3theme.cpp) gives fonts/cursors/dialogs without that palette reader or colorScheme API. SeedDesk's identity does not auto-select `gtk3`.
- **WM buttons & XSETTINGS:** GNOME window-manager portal (`button-layout`) and XSETTINGS (`Gtk/DecorationLayout`) publish `:minimize,maximize,close` so portal opt-in does not leave only Close; Cinnamon preferences stay untouched. Private X servers also receive bounded `Gtk/FontName`, `Gdk/UnscaledDPI`, and `Xft/DPI`; typography DPI combines with immutable coordinate scale and never changes `Gdk/WindowScalingFactor`. XSETTINGS flushes on the existing XWM connection without synchronous round trips or unrelated window traffic.
- **Cursors:** Before clients connect, each private X server's `RESOURCE_MANAGER` sets `Xcursor.size` from 24 logical px scaled by the person's pointer-size choice and resolved to device px; `Gtk/CursorThemeSize` uses the same device size. `XCURSOR_SIZE` overrides when read; Chromium-based programs prefer GTK's setting before resources; Xlib reads resources once per connection while GTK/Chromium follow live XSETTINGS. Activated generation installs its pointer as an Xcursor theme in `~/.local/share/icons/SeedDesk-<digest>` (`desktop/cursor_theme.rs`) using `cursor_ink` at sizes 24, 32, 48, 64, 72, 96 for translated cursor names and CSS cursor-shape names. Only completed installation publishes `Xcursor.theme`/`Gtk/CursorThemeName` (until then existing theme stays); runs off broker-answer thread after activation, never for rejected candidates; digest changes with pointer colors, outline, or shape. Cleanup removes only earlier generated names with the ownership marker. GTK/Chromium reload cursor themes live; other clients may need a restart; unnamed client cursor images keep their own artwork, except where that picture would cover SeedDesk's own art on the foreground or a plane above programs (there SeedDesk's arrow is shown).

### The theme's faces for other programs

- Non-system-required theme faces (`Face::installed_files`: Orbitron, Space Grotesk, Cabin, JetBrains Mono) and verified `bundle.fonts` (`BundleAssetKind::Font`) install under `~/.local/share/fonts/SeedDesk-<digest>/` (built-ins with OFL texts; bundled fonts under sanitized flat filenames derived from asset ID, SHA-256 prefix, and SFNT header, with sanitized OpenType family names extracted before staging). Shared installer (`seeddesk-portal-service/src/appearance/generated.rs`) stages/renames whole directories and cleans only generated names with `SeedDesk.txt`'s `X-SeedDesk-Generated=true` (personal fonts stay; Original or unreadable bundled fonts name none and retire earlier generated directories). Runs after activation, off broker-answer thread, beside GTK installation; footprint tooling recognizes ownership.
- Fontconfig finds renamed-in directories without `fc-cache` on next process start. Only after installation do portal `font-name`/`monospace-font-name` and XSETTINGS `Gtk/FontName` name theme faces where defaults were retained (explicit personal choices keep their names). Running GTK refreshes fontconfig via portal `org.gnome.fontconfig/serial` and XSETTINGS `Fontconfig/Timestamp` (derived from installed directory; `0` / omitted key when none installed). Other toolkits find fonts on next launch; apps may override fonts, CSS, document styles, or themes (not universal adoption).

## Coordination and verification

- Every Settings page uses the same client, measured text, and scrolling. Language & Region, Date & Time, and Asset Repositories forms use `crates/apps/seeddesk-control-ui` (add forms there); it loads before layout, polls at events, updates minimum size on text changes, and measures rows, fields, carets, and scroll tracks via `metric`/`text_pixels`.
- **Tests:** Deterministic tests cover publication/stale revisions, readers, image placement/identity, import failures/cleanup, private-bus updates, XSETTINGS validation, and larger-text geometry. Headless tests cover failed imports and saved choices across restart. Existing `desktop/appearance` VM case covers real Settings, GTK 3 Wayland/X11, GTK 4 Wayland, private buses, live typography, mapped enabled header controls, backgrounds, owned-image survival, lock/unlock, and generation replacement with standing clients. Toolkit frames/geometry remain VM evidence; focused VM diagnostics use `make test-vm` ([validation](../validation.md)).

## Generic GPU drawing

- Themes/skins may compose `DesktopAppearance.gpu_scene` (Original composes none); protocol: [HOT_RELOAD.md](HOT_RELOAD.md#gpu-scene-primitives-desktop-api-81). `scene_primitives::builders` provides `shaped_box`, `backdrop_blur`, `window_transform`, `full_screen_effect`; broker validates whole declarations. Window effects (API 195) carry Theme Bundle 2.0 `material` shaders for the render daemon and/or native `WindowMorphCrop` rectangles (legacy broker GLSL `window_effects` programs are removed). Window transforms and presented runs may carry a `Deformation` lattice (API 162), drawn as a mesh via vendored Smithay's texture-mesh mode.
- `crates/seeddesk-core/src/scene_primitives.rs` and child modules provide CPU reference drawing into caller-owned straight-RGBA `RgbaCanvas` (viewport/render scale, bilinear sampling, box distance); headless GLES compares against these and galleries use them without a renderer. Arbitrary GLSL has no CPU interpreter: full-screen references require the evaluator beside the shader and fixed `EffectUniforms`. Only protocol/GLES belong to the standing closure; reference/gallery tuning remains replaceable.
## Skins

`seeddesk_ui::appearance::skin` draws each control kind via one `Painter` from geometry, `State`, family-role `Look`, and theme (catalogue and new-variant recipe: [THEMING.md](THEMING.md#skins-1)).

- **Selection & looks:** A kind the theme draws by a recipe stands on `standard`; otherwise `Kind::variant_for` picks the surface's `Look::house` variant when the kind offers it (`bevelled`, which no theme can choose), else `standard`. Looks choose faces in order (disabled, attention, held, chosen, hovered, resting; falling through unset states), plus edge/focus/mark/corners/glow/blur/bevel.
- **`Painter` & geometry:** Operations: fill, shaped box, stroke, text, image, icon, gradient, glow, backdrop, outline. `part` distinguishes ground/state/edge/mark/label for high contrast; `unit` converts logical pixels for finer scene grids; `Recording` retains operations; `skin::geometry` matches references' per-pixel corner, fill, glow, and compositing math.
- **Adapters & preserved paths:** Shell looks/painter: `desktop/scene_skins.rs`, `scene_painter.rs`; app canvas: `seeddesk-app-drawing/src/canvas/painter.rs`, `src/looks.rs`; Mutator: `seeddesk-mutator-paint/src/skins/`, `paint/skin_painter.rs`. Controls retain layout/hit testing; standard family differences preserve Original's checkbox/switch/scrollbar looks. Separate drawing paths stay for content/pictures, password dots, off-display black, pointer claims, and icon marks.
- **Recipes:** `Kind::recipe` answers with a theme's `SkinRecipe` for a kind, and with none under high contrast, on a `TrustedSurface` or for `lock_field`; `skin/recipe.rs` evaluates it through the same `Painter` (vocabulary and limits: [THEMING.md](THEMING.md#declarative-skin_recipes)). `Kind::draws_standard` is the question to ask when something depends on a control being plain: `Kind::variant` alone also answers `standard` for a kind that only a recipe draws. A module's `window_title_spare` chrome slot uses it to stand only on a plain title bar.
- **Glow round a frame:** a recipe's glow on a `focus_border` is painted between `Painter::cast_outside(Some(inner))` and `cast_outside(None)`, which keeps it off the window inside the ring; painters that draw no rings ignore the call. A `capture_outline` recipe draws no glow at all, as a frame may not light what it captures.
- **Notices on a themed bar:** a protected notice keeps the theme's bar under it only while its built-in marks stay readable there; otherwise SeedDesk lays its own opaque backing. `skin::bar_surface_over` reads a recording of the painted bar and answers with every layer over the notice's place, or with nothing where it cannot be sure: no opaque ground of the bar's own under the whole place, or a picture or blur over it. Each layer is weighed over every ground left beneath it, as it may cover the place only in part; past 64 such grounds the backing is laid too. Opaque trim within the outer or inner fifth of the bar's depth does not count.
- **Arrangement:** `Theme.layout` ([THEMING.md](THEMING.md#layout)) decides where title-bar buttons, names and art stand (`desktop/window_policy.rs`) and moves the bar's sections as wholes after they are laid out in Original's order (`desktop/bar_sections.rs`), so painting, hit-testing and anchors share one set of rectangles. Protected surfaces are arranged as Original's.
- **Veils, curtains & overlays:** Veils dim what should be looked past; curtains always lay an opaque sheet first to hide and exclude the session. Capture outlines mark shared/captured regions; keyboard focus uses `focus_border`; held-Enter readings use `progress`; `GridPainter` keeps grid geometry exact. High contrast draws plain veils/curtains; a veil recipe's blurred `base` blurs only on shell painters that see behind them (other canvases draw tint).
- **Shell boxes:** Plain boxes remain existing solids; Original remains plain, unchanged art. Non-plain shell boxes (corners, gradients, shadows/glows) become interleaved GPU `ShapedBox`es when budget/placement permit, clipped to ≤16 disjoint pieces per display. Title bars/glows exclude app content and higher windows. Excessive/overlapping clips and `ClippedSkinScope` use cached CPU reference art; `cut_solids_from` aligns placed boxes with post-paint clipping.
- **Backdrops & caching:** Backdrops interleave with ordinary shell art; snipping tool keeps the held picture clear of theme blur. One backdrop per display/composition is placed; adjacent square pieces with identical tint/blur and no intervening art join. Extra/over-budget backdrops show tint; fitted declarations drop all placed backdrops if texture budget would overflow. Outside indexed composition, blur requires no overlapping lower shell art. Skin blur admission caps `width × height × 4` at 32 MiB/output. Broker caches a finished backdrop blur (cached texture storage is already budgeted and freed before replacement) until content behind it, geometry, tint, blur, shape, clear color, or grid changes; foreground hovers, pointer movement, and clip-only changes reuse it, while captures blur afresh (`backdrop_blurs`/`backdrop_blurs_kept`).
- **App canvas & Mutator:** App canvases keep fast standard shapes and otherwise measure `skin::geometry` pixelwise. Mutator keeps plain rectangles, using `seeddesk-mutator-paint`'s `paint/shaped.rs` (CPU) and `gpu/canvas.wgsl` (GPU) for other shapes (each planned box includes every pixel-affecting value). Neither blurs backdrops.

Measure shell capacity and drawing cost (opt-in; no acceptance job runs it):

```sh
make focused CMD='python3 scripts/performance.py run --select shell.themed-scenes --scales 1 2 --samples 3 --timeout 600 --build-timeout 1800 --exploratory --output .artifacts/themed-shell/report.json'
python3 performance/themed_shell.py summarize .artifacts/themed-shell/report.json
```

`SEEDDESK_SHELL_THEMES=original,paper,heavy` selects shipped names or the heavy shadow/glow/frost diagnostic preset. Scale caps at 200%; `--seconds` sustains rendering. Runs real HeadlessSession production GLES and damage tracking (not hardware scanout). Rows retain requested/emitted scene detail, art counts/bytes, GPU placements, CPU fallbacks, cold/warm generation, and synchronized submission/completion with readback. Cached frames force age 0; rebuild frames recreate retained texture (upper bound, not hover damage). Medians retain process ranges; dirty/contended results are exploratory; startup time is not frame time.

Interleaving and separately presented moving art prevent reproducible image-detail loss at the scene limit. Hardware cost still requires a quiet live themed session; a refreshed blur takes 3 full-display texture passes (unshown by still galleries). Headless regressions compare GPU/reference, damage/full-redraw, capture/private art, retained/direct drawing, invalid placements, and backdrop reuse.

## Screen effects

A theme lays an effect over the whole composed screen only as Theme Bundle 2.0 `screen_post` WGSL materials ([THEMING.md](THEMING.md#theme-bundles-20)); themes carry no GLSL, and the desktop sends the broker no full-screen effect of its own.

### How it reaches the screen

The render daemon draws `screen_post` materials per non-mirrored display (`retained_scene.rs`; remaining broker-only cases such as magnified or color-managed broker frames are tracked for Phase 4). They pause across displays for exclusive planes, credential prompts, and (for repository themes) shell dialogs, notices, warnings, On-screen Keyboard, and unplaced private surfaces, and on affected displays for placed client decision cards and private fields. Screenshots, recordings, and shared screens omit screen effects. Disabled by **Screen effects** in Accessibility, high contrast, and **Ctrl+Alt+Shift+E** (session-only). Themes must work without them and never put meaning only in them.

Still materials (`uses_clock: false`) and battery / Reduce motion stillness freeze `mp.time.x = 0.0` and redraw only on composition change. Moving materials redraw every refresh, including idle.

### Readable through the effect

The rendered check measures all pairs and selection cues through the theme's `screen_post` materials and without them, taking the lower ratio, on a 1920×1080 display (`readability::CHECKED_SIZE`) with ink and ground sampled within 8 px of each other (`CHECKED_REACH`). High contrast has no effect. Leave contrast headroom: shading can fail pairs near 4.5:1; visible colour fringes need near-white on near-black text. Nothing waives high contrast ([THEMING.md](THEMING.md#what-every-theme-is-held-to)).

### Seeing and measuring it

Style galleries draw no screen materials. Measure costs via `shell.themed-scenes` with `SEEDDESK_SHELL_THEMES`. Effects add a full-screen pass per drawn frame; hardware latency is unmeasured. Still effects cost no idle frames; prefer movement only where it is the point.

## Living backgrounds

Themes declare procedural desktop backgrounds as Theme Bundle 2.0 `living_background` WGSL materials (`bundle.materials` with `role: "living_background"`: Sci-Fi starfield, Paper desk light, Conversation Pit lava lamp, Afterglow/Concertina lagoon, Kintsugi veins, Vitrail stained glass) rendered on the render daemon across Tier 0 CPU, Tier 1 GLES3, and Tier 2 Vulkan (`SubmitFrame::background_only` supplies the daemon's background behind `stands_behind` broker frames, including software-cursor and unfenced displays; remaining broker-only cases such as rotated/mirrored displays are tracked for Phase 4). Drawn only on displays showing the theme's own background (`backgrounds::shows_built_in`); never covers a chosen picture or color, and stays rendered across all quality-ladder levels. The desktop sends the broker no background program of its own.

Removed by Screen effects off, high contrast, and **Ctrl+Alt+Shift+E**; lock screen never shows it. Reduce motion holds persistent passes still at time 0. Paper's desk reads the newest published forecast [lock card](LOCK_CARDS.md) on a worker ≤1/min while selected on an unlocked display and animates only while raining. Captures show the background as displayed.

## Daylight and battery

Themes keeping their own accent may name `daylight` variants for dawn, dusk, and night (Paper warms toward lamplight; Conversation Pit glows at sunset, turns violet at night; Sci-Fi keeps its day palette at every hour). Generation shifts the palette by local clock in 8 steps between fixed phases and republishes `theme.json` on step change (≤32 times/day) so apps redraw; the readability checker verifies each step before shipping or installing. High contrast draws the day. Format and schedule: [THEMING.md](THEMING.md#daylight).

On battery (`DesktopState.power.on_battery`), moving `screen_post` materials are held still (as under Reduce motion); an unknown power source is not battery.

## The icon set

`seeddesk_ui::appearance::icon_set` owns SeedDesk's marks: shell controls, status, badges, shared commands, Settings page marks, and fallback app icons (installed apps keep their own icons). Shell `ink` uses sampled shapes; app `sketch` uses normalized distance drawings. `Icon::design` and `icon_set::raster` serve painters; caches include style so theme switches cannot retain old art.

| Token | Meaning | Original |
| --- | --- | --- |
| `stroke` | 0.25–3× designed line weight | `1.0` |
| `corners` | `drawn`, `round`, `square`, `cut` for ends/joins/dots/boxes | `drawn` |
| `fill` | `solid` or outlines where shapes are large enough | `solid` |
| `page_pictures` | Settings tiles as original `artwork` or text-colored `marks` | `artwork` |
| `pointer.pack` | The theme's own cursors ([THEMING.md](THEMING.md#icons)); the standard pointer without one | none |
| `pointer.outline` | 0–4 nominal pointer pixels | `1.25` |

Pointer colors: `palette.shell.pointer_fill`/`pointer_outline`. A `CursorPack` becomes `PointerShapes::Pack(content_hash)`, so sampled cursors and the generated Xcursor theme are kept by what the pack draws rather than by a theme's name, and the thread generating Xcursor files is handed the pack itself. High contrast keeps at least Original's outline width. A published pack is taken whole or not at all: one that cannot be read or breaks a limit leaves the standard pointer, never the reader's own copy of the theme's pack. Original keeps designed art. Tests retain original shell samples at 12 scales and require every member to draw under 7 representative styles.

### Around the pointer

Optional `pointer.click`, `trail`, and `reticle` (fields/bounds: [THEMING.md](THEMING.md#icons)) are drawn by `desktop/pointer_flair.rs` into the on-screen scene's overlay, never the capture scene (Paper: blue-black ink/splashes, drying ink line; Sci-Fi: closing targeting ring on press, light streaks, corner brackets snapping onto bar/menu/panel control under pointer; Conversation Pit: soft orange bloom, gold sparkles; Original: none).

- **Burst:** Press starts a burst via `note_press` (sole hook for press-triggered art such as particles). ≤3 spread concurrently, each drawn at current size/fade and recomposed every refresh of the fastest display until done. Not presented apart on a track: broker keeps each presented run and the art behind it in two display-sized textures, costing far more than the burst and crowding out an opening menu.
- **Trail:** Keeps ≤48 positions on the motion clock, drops those older than `fade_ms`, redraws every refresh until the last fades.
- **Reticle:** Follows shell hit-test (`shell_widget_inspection`), redraws every refresh only while travelling.

Settled decorations request no wakes. Cost: motion adds trail's anti-aliased spans to the existing per-motion desktop composition plus 1 wake/refresh for `fade_ms` after pointer stops; a burst costs 1 composition/refresh for its `spread` duration; software-rendering per-move cost is unmeasured. Suppressed under high contrast, Screen effects off, over shell dialogs / lock / credential prompts / On-screen Keyboard, on displays showing marked cards or private fields, and in screenshots, recordings, and shares. The press-receiving scene decides whether a burst may start (dismissing a dialog leaves no trace). Reduce motion removes bursts/trails and makes the reticle stand at once. Session shortcut **Ctrl+Alt+Shift+E** leaves pointer flair and window effects enabled. Deterministic tests: `desktop::tests::pointer_flair`.
## Event sounds

Themes supply 11 events (`notification`, `warning`, `unlock`, `logout`, `device_connected`, `device_removed`, `screenshot`, `volume_step`, `resumed`, `paused`, `countdown`); sounding themes may add `window_open`, `window_close`, `window_maximise`, `window_restore`, `window_minimise`, `window_unminimise`. Each is silent, synthesized, or bundled. Original keeps media-key waveforms and Stopwatch countdown; other events are silent.

Settings > Sound **Event sounds** (E shortcut) applies immediately with revision checks; `Preferences.event_sounds` defaults true (stored only when false). Off silences future events and countdown rings without muting apps, ongoing playback, or machine output.

- **Notifications:** fresh visible notifications sound `notification` or critical `warning`; suppressed by DND, lock curtain, modal tools, and open notification center; restored history never sounds.
- **Devices:** removable-media, pointer-device, and audio-output arrival/removal use device events; initial inventories and server-reported volume changes stay silent.
- **Session & capture:** `unlock` sounds only when a lock lifts; `logout` on confirmed session-end before closing apps; `screenshot` on snipping-copy requests and completed portal screenshot writes.
- **Media & Stopwatch:** volume keys sound for changed, nonzero, unmuted requests; `resumed`/`paused` require player acknowledgement; Stopwatch keeps bounded countdown repetition and immediate stop even with its window closed.
- **Window open/close:** `window_open` sounds when opening begins (first draw or launch frame), never on reload discovery or again when its replacement window arrives. `window_close` sounds on person-requested SeedDesk close, never again when forwarded to the app and never for session end (which uses `logout`).
- **Window state:** maximise/fullscreen and restore require changed geometry; restoring a minimised window also sounds; changes of one kind may share a cue; minimise sounds for the requested window only, not its dialogs.

Silent is `{ "kind": "silent" }`. Synthesized schema:

```json
{ "kind": "synthesized", "rate": 48000, "milliseconds": 320, "waveform": "sine",
  "notes": [{ "hertz": 440.0, "start_ms": 0.0, "duration_ms": 320.0, "gain": 1.0 }],
  "envelope": { "kind": "raised_cosine" }, "gain": 0.16, "reverse": false }
```

Waveforms: `sine`, `triangle`, `square`, deterministic sample-and-hold `noise` (new value `hertz` times/s), and optional-engine `white_noise` (per-sample), `pink_noise` (≈−3 dB/octave), `brown_noise` (leaky random walk). Existing `noise` and definitions without extensions retain exact mono PCM, including Original.

Envelopes: `raised_cosine`; `bell` (`attack_ms`, `decay_ms`, `release_ms`, `overtone`, `overtone_decay_ms`; exponential gain decay); `adsr` (`attack_ms`, `decay_ms`, `sustain`, `release_ms`; cosine attack/decay/release ramps, held sustain). Optional per-note `voice` (every field optional):

```json
"voice": { "waveform": "sine",
  "envelope": { "kind": "adsr", "attack_ms": 4, "decay_ms": 35, "sustain": 0.2, "release_ms": 80 },
  "glide_hertz": 880, "vibrato": { "hertz": 5, "cents": 8 },
  "modulation": { "kind": "fm", "ratio": 2, "index": 1.5, "decay_ms": 90 },
  "filter": { "kind": "low_pass", "hertz": 4000, "end_hertz": 900, "resonance": 0.707 }, "pan": -0.25 }
```

Missing `waveform`/`envelope` inherit the sound's; missing `filter` inherits `synthesis.filter`; `glide_hertz`/`vibrato`/`modulation` default absent; `pan` defaults centre. Overlapping notes are independent layers (own oscillator, filter state, envelope). `glide_hertz` sweeps frequency linearly over the note; `vibrato` is a sine in cents; `fm` is carrier-relative sine phase modulation with exponentially decaying index; alternative modulation: `{ "kind": "ring", "hertz": 70, "mix": 0.4 }`. Unoversampled oscillators can alias at high pitch with strong modulation—author soft, low-index cues.

Optional `synthesis` (all fields optional; `stereo` defaults false; `filter` uses the voice filter format for voices lacking an override):

```json
"synthesis": { "stereo": true, "variation": { "pitch_cents": 7, "timing_ms": 3, "gain": 0.08 },
  "crackle": { "start_ms": 60, "duration_ms": 260, "pops_per_second": 48, "max_pops": 64,
    "hertz": [300, 4200], "decay_ms": [2, 14], "gain": 0.7, "pan_spread": 0.35 } }
```

Filters are topology-preserving state-variable low/high/band passes with Q (`resonance`) and linear cutoff sweep to optional `end_hertz`, applied before the amplitude envelope so filter memory cannot click at note endings. `crackle` is an extra Poisson-process layer (exponential interarrivals up to `max_pops` and region end): each pop mixes a noise transient and randomly pitched decaying body (varying pitch, decay, gain, stereo offset), bounded to 4 decay time constants with short cosine edge fades; its `gain` balances against notes, its region clips all tails, and it never loops or becomes continuous playback.

`Sound::render_with(RenderOptions { seed, pan })` is deterministic per seed on the same build (`render()` uses seed 0, centred pan for diagnostics). A process-local event sequence supplies production seeds; tests pass seeds explicitly. `variation` draws independent per-note pitch/timing/gain changes (timing clamps inside the sound); common final gain attenuation keeps gain variation audible after peak normalization. Mixing precedes normalization to declared peak (variation never raises that cap); `reverse` reverses frames while preserving L/R order.

Stereo PCM (`synthesis.stereo: true`, or a bundled sound's `stereo`) is interleaved L/R with equal-power pan; event pan adds to each voice/pop pan, clamped to −1…1. `cue::play_event_at(event, normalized_x)` maps screen x 0…1 to pan −0.8…0.8 (window open/close use the window or launch frame centre on its containing screen; missing/off-screen positions sound centrally). Mono sounds, and bundled ones without `stereo`, ignore position, preserving Original. Stopwatch uses the same renderer with a fresh seed per bounded alarm, renders one bounded phrase when the alarm begins, and repeats that PCM via its shared audio client (taking mono/stereo channel count and sample rate, retaining Original's exact mono chime, 12 rounds, and immediate stop).

Validation refuses invalid/nonfinite values **before synthesis allocation**:

| Item | Bound |
| --- | --- |
| PCM | 44,100/48,000 Hz, 1–3,000 ms, mono or opt-in stereo; peak gain 0–0.5 |
| Notes/layers | 1–16, each 20–8,000 Hz, gain 0–1; complete note inside sound |
| Bell | Fades 1–3,000 ms; attack/release each fit note; overtone 0–0.5 |
| ADSR | Each time 0.1–3,000 ms; attack+decay+release fit note; sustain 0–1 |
| Filter | Cutoff endpoints 20–12,000 Hz; Q 0.5–8 |
| Glide/vibrato | Glide endpoint 20–8,000 Hz; vibrato 0.1–20 Hz, depth 0–100 cents |
| Modulation | FM ratio 0.125–8, index 0–8, decay 1–3,000 ms; ring 0.1–8,000 Hz, mix 0–1 |
| Variation | Pitch 0–50 cents, timing 0–20 ms, gain 0–0.25 |
| Crackle | Region inside sound; 0.1–120 pops/s; cap 1–128; pitch 20–8,000 Hz; decay 1–30 ms; gain/spread 0–1 |
| Pan | Note/event −1…1; absent = 0 |

At 48 kHz, absolute work bounds are 2,304,000 note + 737,280 pop sample iterations, 2 working channels (2,304,000 bytes `f64`), and 576,000 bytes PCM. A 2-worker admission limit caps concurrent synthesis/playback; full workers drop further events without queueing. Desktop synthesis runs off the input thread on its own short PulseAudio-compatible connection to the session sound server, declaring mono or front-left/front-right stereo consistently in format, map, and volume. Idle cost is zero; CPU audio work is independent of hardware/software screen rendering.

Render listening samples without a host sound device:

```sh
make focused CMD='SEEDDESK_APP_FRAME_DIR=.artifacts/theme-sounds ./scripts/cargo.sh test -p seeddesk-appearance --lib -- --exact appearance::theme::sound_tests::every_shipped_sound_is_bounded_and_deterministic'
make focused CMD='python3 scripts/performance.py run --select desktop.theme-sounds --scales 1 4 16 --samples 3 --exploratory --output .artifacts/theme-sounds/performance.json'
```

The test retains `<theme>/<event>-0.wav`, `-1.wav`, `-2.wav` at actual mono/stereo rate. The opt-in workload measures synthesis alone (no sound device); pool job sandboxes lack a broker contention record, so `--exploratory` keeps exit 0 with `comparable: false`, and timings exclude sound-server/speaker latency.

Bundled (`{ "kind": "bundled", "file": "soft-click", "gain": 0.3 }`) selects embedded names in `theme/sounds.rs`, never paths: `soft-click` (SeedDesk-authored MIT) and `paper-fire` (CC0 recordings of burning paper). Sample (`{ "kind": "sample", "asset": "<audio-asset-id>", "gain": 0.3 }`) plays a verified `BundleAssetKind::Audio` 16-bit PCM or 32-bit float WAV clip (mono or stereo, ≤3,000 ms, linearly resampled to 48 kHz via `theme::sound_wav`) from a built-in or Asset Repository theme's bundle, supporting the same optional `variation` (`pitch_cents` 0–100, `gain` 0–0.25) and `stereo` (`gain` ≤0.35); decoding runs off the main and audio render threads (`SampleBank` / cue worker / Stopwatch worker) and falls back cleanly to silence on damaged/missing files, while `Published::read` preserves `Sound::Sample` even though published theme JSON strips `bundle`. Optional `"variation": { "pitch_cents": 60, "gain": 0.15 }` plays it each time up to that much higher or lower (its pace with it, 0–100 cents) and up to that share softer (0–0.25), by the event's seed; optional `"stereo": true` renders it in two channels from the event's place on the screen, its gain then ≤0.35. Absent, the file plays as recorded, mono. New files must be canonical mono PCM16 WAV (44,100/48,000 Hz, ≤3 s), registered with license/inventory and, when not SeedDesk's own, their source recorded in `crates/seeddesk-appearance/data/README.md`; every native app embeds them, so keep them short. Ordinary license policy applies (OFL permission is fonts-only). Native apps carry the registry and Original fallback; unknown newer waveforms/sound kinds retain the reader's own event sound. Tests record playback requests and PCM (never host audio) covering synthesis, bounds, reversal, publication, sparse storage, and Original compatibility; no added VM coverage proves audible hardware output.

### Background sounds and typing sounds

Optional `sounds` members (absent in Original, written only when present): `ambient` (endless quiet background bed) and `typing` (per-keystroke sounds). Settings > Sound shows **Background sounds** (B) and **Typing sounds** (T) beside Event sounds only under a theme that has them. `Preferences.ambient_sounds`/`typing_sounds` default off (stored only when on); Event sounds off silences both and disables their switches.

```json
"ambient": { "gain": 0.14,
  "beds": [
    { "waveform": "brown_noise", "gain": 0.85, "width": 0.5,
      "filter": { "kind": "low_pass", "hertz": 160, "end_hertz": 520, "resonance": 0.8 },
      "drift": { "seconds": [0.12, 0.8], "depth": 0.5 } },
    { "gain": 1.0, "drift": { "seconds": [0.4, 3.5], "depth": 0.85 },
      "crackle": { "pops_per_second": 4.5, "hertz": [260, 3800], "decay_ms": [1.5, 11], "gain": 0.75, "pan_spread": 0.35 } }
  ],
  "layers": [{ "sounds": [<tick>, <tock>], "order": "cycle", "interval_seconds": [1, 1],
    "gain": [0.45, 0.55], "pan": [-0.55, -0.5],
    "presence": { "absent_seconds": [20, 70], "present_seconds": [15, 45], "fade_seconds": 3 } }] },
"typing": { "ordinary": <sound>, "enter": <sound>, "backspace": <sound>, "space": <sound> }
```

- **Beds:** tone (`sine`/`triangle`/`square`/`noise`, requiring `hertz`) or coloured noise, Poisson `crackle`, or both, sharing `gain`, `pan`, and `width` (0 = one noise in both speakers, 1 = independent per side). `drift` eases toward a random target every `seconds`, swinging level and crackle rate by `depth` (and filter cutoff between `hertz` and `end_hertz`).
- **Layers:** trigger one of 1–4 event sounds (`order`: `random` or `cycle`) every `interval_seconds` within random `gain`/`pan` ranges; each play renders afresh from a seeded sequence (no prerecorded bed loop).
- **Presence & typing:** `presence` alternates absent/present episodes with cosine fades. Missing `typing` kinds sound like `ordinary`; a silent entry is quiet. Layer sounds and non-silent typing sounds must be synthesized at 48,000 Hz (the stream rate) or `Sound::Sample` clips (which resample to 48,000 Hz in `SampleBank` off the audio render thread).

| Item | Bound |
| --- | --- |
| Bed | gain 0–0.25; 0–6 beds and 0–6 layers, ≥1 total |
| Bed layer | gain/width 0–1, pan −1…1, tone 20–8,000 Hz, filter as voices; drift 0.05–120 s, depth 0–1; crackle 0.1–120 pops/s, ≤16 sounding, pitch 20–8,000 Hz, decay 1–30 ms |
| Presence | absent/present 1–600 s, fade 0.1–30 s |
| Layer | 1–4 sounds, interval 0.25–600 s, gain 0–1, pan −1…1; ≤8 sounding across all layers |
| Render load | Σ(longest sound ÷ shortest interval) ≤ 2 s of scheduled audio/s |
| Keystrokes | ≤6 sounding; 7th replaces oldest |

`theme::sounds::Generator` outputs interleaved 48 kHz stereo PCM16 identically per seed regardless of block cuts. Beds refresh drift, presence, and filter coefficients every 32 frames; a soft knee above half scale rounds crowded moments instead of clipping. `crates/seeddesk-shell-status/src/theme_audio.rs` plays ambient and keystrokes (`theme::sounds::ThemeStream`: fades, bed changes, keystrokes; the footage recorder renders the same into `footage.wav`) on one continuous event stream (60 ms target buffer; no per-key connection). The worker thread starts on first demand and closes the stream to sleep on a pipe (generating no samples) when idle. Background sounds off, Event sounds off, or a theme without a bed stop the bed at once. Lock screen, sleep, blank/off screen, or any other program audibly playing fade the bed out over 1.5 s (stream closes once typing no longer needs it); the bed fades back in over 3 s. "Audibly playing" is the sound server's sink-input report (subscribed to by the sound host; nothing else about a stream is kept): a running, unmuted playback stream whose `media.role` is not `event` (including a silent running stream).

Keystrokes come from keys the broker already offers the shell: physical presses not consumed by the shell, without Ctrl/Alt/Super, classified only as Enter/keypad Enter, Backspace/Delete, Space, or a character-typing key—only that kind reaches the audio worker. Silent for shell-consumed keys (lock screen, PolicyKit/keyring prompts, menus, shell fields, shortcuts), remote/on-screen keyboard input, or while locked, preparing for sleep, or display blank/off. Other programs' audio pauses only the background bed. The stream stays open 3 s after the last keystroke to reuse the connection. Typing sounds do not distinguish password/PIN fields in other programs (audio policy receives no field-purpose info); Settings warns under the switch, sounds carry only the key kind, and they stay off unless enabled by the person.

Listen without a sound device:

```sh
make focused CMD='SEEDDESK_APP_FRAME_DIR=.artifacts/theme-ambient ./scripts/cargo.sh test -p seeddesk-appearance --lib -- --exact appearance::theme::sounds::ambient::tests::every_shipped_bed_and_keyboard_is_bounded_and_deterministic'
```

Writes `<theme>/ambient.wav` (20 s) and `<theme>/typing.wav` (typed burst with correction and Enter). Tests record stream decisions and keystrokes, never host audio.

### Voices of a world module

`theme_audio` in `seeddesk-shell-status` can also sound the voices a theme's world module asks for ([RENDER_ENGINE.md](RENDER_ENGINE.md#6-safe-wgsl-materials-theme-bundles-20-and-gpu-swatch-readability)), on the same 48 kHz stereo stream as the bed and keystrokes. The render daemon hands them to the broker with a frame, and the broker to the desktop generation as `DesktopEvent::ThemeSynthVoices` ([RENDER_ENGINE.md](RENDER_ENGINE.md#32-transport-and-message-set)). They are heard while Event sounds is on, the desktop is unlocked with its screen on and no password prompt shows; each of these, and another theme, silences what sounds at once and drops what still waits. A `SynthVoice` (`theme/sound_synth_voices.rs`) is a description, never samples:

| Field | Range |
| --- | --- |
| `waveform` | `SynthWaveform`: sine 0, triangle 1, saw 2, damped harmonic 3 (a struck body), filtered noise burst 4 |
| `frequency_hz`, `duration_ms`, `gain` | 20–16,000; 1–3,000; 0–0.5 |
| `attack_ms`, `decay_ms` | 0 to the duration; both at least 2 ms in practice, so nothing clicks |
| `brightness`, `pan` | 0–1; −1 (left) to 1 (right) |

- **Mixer:** at most 16 voices sound at once, in storage that never grows. A further one replaces the voice with the least of its fade-out left at its gain, the oldest of equals; a voice still rising counts as whole, so a chord started at once keeps every note. What the replaced voice was sounding fades out through one shared remainder, whose cost does not depend on how many voices were replaced. Partials stay below 0.45 of the rate, and a limiter keeps any mix within full scale.
- **Closing the stream:** it is written about 60 ms ahead of the speakers, so `SynthDrain` keeps it open 250 ms past the last voice rather than cutting its tail. Silencing moves an epoch instead: the worker then drops every voice at once, with no wait.

## Motion

Themes supply `motion` (`null` disables a transition and places the surface immediately). Types/easing live in `appearance::theme::motion`; runtime in `appearance::motion`.

| Field | Surface | Type |
| --- | --- | --- |
| `hover`, `press` | Control face | transition |
| `menu_open`, `menu_close` | Menus/popups | reveal |
| `notification` | Arriving card | reveal |
| `window_open`, `window_close` | Window/launch-frame opening; requested close or frame ending without window | reveal |
| `window_minimise` | Window toward bar button | minimise |
| `window_unminimise` (opt.) | Window back from bar button | minimise |
| `window_maximise`, `window_restore` (opt.) | Window filling screen (maximised/fullscreen) and leaving it | morph |
| `menu_button` | Floating Menu mark | float |
| `launch_outline` | Launch frame fading/moving into replacement; outline-only when windows appear at once | transition |
| `attention` | Waiting window's bar button | flash |
| `pointer_growth` | Shaken arrow settling | settle |
| `desktop_switch` (opt.) | Virtual desktop switch | desktop switch |

**Types** (required fields include `null`s; curves replace whole on publication):
- `transition`: `duration_ms`, `easing` (`linear`, `ease_out_quad`, `ease_out_cubic`, `smoothstep`, or CSS `[x1,y1,x2,y2]` Bézier).
- `reveal`: adds far-end `opacity`, `scale`, `offset`; optional anchor/keyframes and window-only `effect_material` ([THEMING.md](THEMING.md#window-effects)).
- `minimise`: adds `opacity`, `scale`, `toward_button`, optional steps/`effect_material`.
- `morph`: adds `hold_ms`, reveal-like pose, `stagger`, `effect_material` (whose `hold_uniform` the shell fills with the live hold in seconds, redraw wait included).
- `float`: rise/fall transitions, `breath_ms`, `lift`, `bob`; `flash`: `flashes`, `half_ms`; `settle`: `half_life_ms`.
- `desktop switch` (opt., absent in Original): transition ≤600 ms, `style` (`slide`/`cube`/`warp`; unknown switches at once), `shade` 0–1.

**Read-time bounds** (invalid themes refused): transitions 1–2,000 ms (windows ≤600 ms while input is excluded, `window_close` ≤1,600 ms); opacity 0–1; axis scales 0.01–1.5; anchors 0–1; ≤3 ordered interior keyframes; offsets ≤256 logical px; Bézier x 0–1 / y −2–3; Menu lift + bob ≤6 px; flash halves ≥170 ms in every theme (fixed library bound); morphs hold+travel ≤600 ms, stagger ≤0.8; only windows may name `effect_material`; a retired `flourish` is refused (older published themes have it stripped).

**Original:** Menu float (240 ms rise, 200 ms smoothstep fall, 1.5 s breath, 2 px lift / 1 px bob), 140 ms `ease_out_quad` launch outline, 7 × 500 ms-half attention flashes, 160 ms half-life arrow settling; other transitions absent. Shipped theme data defines added motion.

**Clocking & tracks:** Desktop sums broker wake-up elapsed time (`desktop/shell_motion.rs`), decides motion, and sends the broker a `PresentationTrack` (8 ms target sample spacing within track sample limit). The broker interpolates at each display's refresh rate, independent of generation round trips. Adoption starts the track clock; continued references keep it (including launch-frame handoff to its window). Tracked transitions cost one starting composition and one ending wake; the shell draws nothing afresh with a moving window. Texture-capacity fallbacks, face easing, reactions, scenes, and title-bar pass use `motion::frame_micros` (fastest reported positive display refresh rate, else 16,667 µs). Idle motion requests no wake.

**Particles** ([THEMING.md](THEMING.md#particles)): on trigger, `desktop/particles.rs` emits a `GpuScene.particles` emitter over the subject, retains it within scene budget until its last particle dies, and requests one wake to withdraw it. Window emitters may ride the window's track or a track made from it following the effect's declared `front`, or be born at the window's bar button (`"from": "button"`, which never rides; skipped when the event has no button). Theme-defined declarative custom sprites (`theme/particle_sprites`) rasterize deterministically on CPU via 4×4 supersampling into a `64×64` premultiplied RGBA8 template bitmap `(tint*a, highlight*a, rim*a, a)` with a 1-texel transparent outer border, keyed by a non-zero FNV-1a `content_hash()` and shared through a bounded process-wide cache so `Published::read`, `Theme::validate`, and desktop adoption never re-rasterize identical definitions. Desktop theme adoption (`appearance_policy.rs` → `desktop/particles::warm_theme_sprites`) pre-warms the adopted theme's custom sprites off the `declare()` hot path and populates `GpuScene.custom_particle_sprites` (API 192, ≤16 sprites) alongside active emitters. On `Published` themes, `Particles::drawable()` inspects at most 16 raw `sprites` entries total (valid or invalid), enforces the theme vertex complexity budget, drops unreadable/invalid sprites, and for an emitter whose `custom_sprite` is missing/unreadable clears `custom_sprite` to fall back to an explicit valid built-in `sprite` (dropping the emitter when no valid built-in fallback was declared). The broker starts emitter clocks like tracks, simulates every particle in closed form at presentation time (gravity, drag, wander, target pull, size, spin, tumble, colour over life from seed and moment), and draws one quad per particle via its built-in or custom-sprite program (`PARTICLE_SPRITE_MAIN`), behind/in front of windows or shell by layer. Reduce motion, high contrast, and Screen effects off declare none; session shortcut, exclusive planes, credential prompts, shell dialogs, On-screen Keyboard, and every capture draw none; marked decision cards and private fields draw none on their display. `scene_primitives::reference::particles` is the CPU reference headless tests hold GLES to and the gallery draws with. `shell.themed-scenes` measures each theme's `desk-still` beside `particles-every-event` (all event emitters in flight simultaneously and sustained; see THEMING.md GPU-cost section).

**Bends and desktop switch:** A theme bends windows — through their transitions and as they are dragged — only in its own world module ([THEMING.md](THEMING.md#bending-windows)); the desktop names no deformer of its own. What the desktop still bends rides the same track: `desktop/window_bend.rs` samples the desktop switch (and window physics' swing) every ≤20 ms into a `Deformation` lattice (≤9×9 control points) interpolated in time/space every refresh to draw window surfaces and chrome as a mesh. `desktop_switch` keeps leaving-desktop windows drawn (as minimising does) until done; arriving and leaving windows take no input meanwhile. Reduce motion stops all of it; an idle switch requests no wake.

**Caching, chrome & detail ladder:** Menus/popups/notifications draw at rest as cached texture runs (`scene_presentations`), faded/scaled/moved along tracks without repainting art; closing surfaces claim no input. Without texture capacity, moving solids/coverage runs use the detail ladder and move only when composed (standing detail protected first). Window chrome normally shares its window's track; morphs give chrome a separate track and native morph crop while the window holds and reveals. Over element budget, the ladder (`SceneRungs`, `MovingChrome`; journal `moving_chrome` names the rung) drops in order: moving chrome glow → moving surfaces' detail → standing detail (fitting compositions change nothing; glow can drop mid-opening).

**Window lifecycles:**
- *Open:* first draw or launch frame (`window_open` transition/effect/sound). Replacement continues that opening while the frame fades on `launch_outline`; when windows appear at once (Original), replacement is immediate and only an outline travels if placement differs. Unsuccessful frames exit on `window_close`. Reload opens no existing window or frame.
- *Close:* only SeedDesk-requested closes animate—transition first, then request to program, holding final pose ≤500 ms (a program retaining its window for unsaved work regains normal presentation). Self-removal leaves nothing to animate; session end closes all immediately.
- *Maximise/restore:* holds through theme's `hold_ms` plus until the program draws the new size (≤300 ms extra), so slow programs travel with new content rather than cut-short old content. `begin_motion_frame` diffs each window's rectangle and maximised/fullscreen state against last composition so every route (title buttons, shortcuts, title double-press, menus, program requests) starts the morph; broker reports resized window content so the morph can wait.
- *Minimise/unminimise:* minimise moves focus immediately while finishing drawing; restore returns from its current pose via `window_unminimise`, or stands at once without one.

**Control faces & Reduce motion:** `Painter::settle`/`motion::Faces` ease only hover/press (selected, disabled, attention immediate); scrolling under a stationary pointer eases newly hovered rows from rest. Shell, apps, and Mutator use behavior clocks and repaint while easing (including one arrival frame); Mutator's separate whole-button hover overlay stays immediate. **Reduce motion** (`Preferences.reduced_motion`, stored only when true) disables all transitions regardless of theme: immediate menus/windows/faces, resting Menu mark, steady attention, immediate launch-frame replacement, shaken arrow growth via one end wake instead of settling frames ([ACCESSIBILITY.md](ACCESSIBILITY.md#reduced-motion)).

**Benchmarks & tests:** Opt-in `desktop.menu-transition`/`desktop.window-transition` measure compositions and lost detail (`SEEDDESK_MOTION_THEME`, `SEEDDESK_MOTION_SCALE_PERCENT`, `SEEDDESK_MOTION_TEXT_SIZE=largest`). Deterministic tests cover curves/bounds/publication, frame-by-frame motion and track handoff, every shipped theme's launch-frame/window opening, broker sampling at presentation, reduced motion, stopping wake-ups, and app/Mutator face easing. No VM coverage claimed for physical-display transition appearance.

### Scenes

Optional `scenes` (`appearance::theme::scenes`, carried on published themes only when set) gives each of `unlock`, `lock`, `session_end`, and `resume` at most one scene: `duration_ms` (120–1,000) and the theme's own `timeline` ([THEMING.md](THEMING.md#scenes)); a published scene whose timeline a reader cannot read is dropped alone.

`desktop/session_scenes.rs` runs them on its own wake-up-advanced clock:
- `lock`: starts in `lock_desktop` over the curtain that answer raises; never for broker-demanded, sleep, or blank locks.
- `unlock`: starts in `lift_lock` after acceptance; claims nothing.
- `session_end`: `drive_shutdown` holds the directive (`session_end_scene_holds`) only once `shutdown_transaction_complete` holds, keeping the final frame ≤3 s after release in case the session does not end; **Shut down anyway**, **Restart anyway**, or **Log out anyway** skips it.
- `resume`: `PowerState.resume_serial` change plays it once displays are on and unblanked, within 2 s.

A `timeline` ([THEMING.md](THEMING.md#scenes)) is drawn by `desktop/session_scenes/timeline.rs` under every rule above, evaluated once per screen and frame:
- **Budget:** each screen gets an even share of `FRAME_ELEMENTS`, never more than a quarter of what the broker draws on a display (`SCREEN_ELEMENTS`), a smaller share for what lands on other screens (`FRAME_STRAYS`), 8 times its own area in covered pixels, and an even share of 131,072 evaluated numbers. A timeline that runs out stops there and the frame goes on without the rest. This keeps the broker from refusing a frame, which would leave the lock screen standing still.
- **Curtains:** how much a theme's curtain draws is known only afterwards, so `scene_painter::paint_if_kept` paints it and, where it does not fit, takes it back whole, the boxes and blurs it placed included.
- **Withheld facts:** the `window_count` token reads `OK` while the session is locked or ending. Readout words are decoration and never join the text a person can select on the lock screen.

Lock and shutdown scenes use the embedded palette and draw behind prompt and progress controls; while one plays, `compose_scene_pair_at` builds a separate visible composition so capture omits the animation. Other scenes draw in the visible overlay. Scenes use plain fills of shell roles and ask for a frame every refresh only while running. Reduce motion and high contrast play none; nothing survives a reload. Deterministic tests in `crates/seeddesk-desktop/src/tests/session_scenes.rs` cover each moment, input claims, captures, held/forced session ends, and resume (no VM coverage claimed).

`desktop/title_bar_live.rs` feeds title-bar recipes' live operations (`skin::TitleLive`): window code, per-display trace of broker `Frames` rates, and the focused bar's passing light (THEMING.md skins section). `crates/seeddesk-desktop/src/tests/live_title_bars.rs` covers Original's unchanged bars, settling traces, the one pass on taking the keyboard, and asking for nothing after it.
## Reactions

Optional theme `reactions` (`appearance::theme::reactions`; authoring:
[THEMING.md](THEMING.md#reactions)): `appearance::skin::reaction` draws each
reaction's and personality's recipe via `Painter` identically on desktop
scene, Mutator, and `Recording` tests.
Original reacts to nothing.

`skin::reaction::plays` gates all visuals: none play under Reduce motion, high
contrast, or Accessibility's Screen effects off (Ctrl+Alt+Shift+E disables
broker effects for the session, not reactions). Reactions carry no
meaning—notifications, volume panel, battery notice, and Mutator
status/transcript stay complete in words—and never touch Mutator's notice band.

- **Notifications** (`desktop/shell_motion/reactions.rs`): starts a personality
  on popup arrival (never a generation's first composition). While the broker
  moves the arriving card, the card's own run holds what must follow it
  (the recipe's `inside` and words its `reveal` still hides); once landed, decoration
  draws afresh under/over popups each refresh for the personality's duration.
  Words stay in scene and accessibility tree from the start; sound obeys Event
  sounds and usual notification suppression.
- **Desktop events:** queued by device arrival/removal (removable media,
  pointer devices), snipping copies, portal screenshots, audible volume-key
  changes, and battery reaching low/critical (max 8 concurrent). Drawn in
  screen-only overlay (never in screenshots, recordings, shares) and never over
  lock curtain or credential prompts. Audio-output arrivals: seen on sound
  thread, play only their sound.
- **Mutator** (`frontend/chat_reactions.rs`): tracks per-chat state
  (transcript's latest finished gate verdict and flaky-test declaration,
  landing mark, question waiting for the person); plays the theme's reaction
  over the chat's sidebar row when one changes while the window runs. No
  reaction recorded on first sight, restored transcripts, or Original; themes
  without Mutator reactions do no per-chat work. Playing reactions schedule an
  animation update per refresh of the window's display, with no sound.
- **Recipes** (`skin/reaction/recipe.rs`): evaluated afresh from progress each
  frame, on ≤4,096 numbers, ≤96 painter calls and 8 times the reachable area.
  What is filled stays within the box's own width or height of it, between 48
  and 128 logical px.
- **No recipe flashes** (`skin/reaction/flashes.rs`): arithmetic over progress
  can strobe within one pulse, so a recipe is played through beforehand onto
  some two hundred unevenly strewn points in and round its box, over a dark and
  a light ground, at uneven moments ≤10 ms apart on average. WCAG 2.3.1's flash and
  saturated-red flash are both counted, and more than three in a second over
  too large an area refuse it. A personality is judged as three views: what
  plays under the card, what plays over it, and both together, so neither part
  may rely on the other to hide a flash. This happens as the theme is read, on
  two boxes unlike each other, and again before a play on its real box, colours
  and word; one that would flash there draws nothing.
- **Cost:** a playing reaction redraws its surface each frame for at most 2s
  (software rendering composes shell or repaints Mutator per frame). After
  playback, reaction drawing and animation wake-ups stop; enabled themes still
  check chat state during ordinary window updates.

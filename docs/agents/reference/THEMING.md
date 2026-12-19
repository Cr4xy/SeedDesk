# Theming SeedDesk: the redesign guide

Follow this guide for a requested new look (brief, theme data, optional code, review, handover). [APPEARANCE.md](APPEARANCE.md) is the runtime reference; read its linked section when a step names it.

Checkout-relative paths: theme module `crates/seeddesk-appearance/src/appearance/theme.rs` and `theme/`; skins `appearance/skin.rs` and `skin/`; effects `appearance/effect.rs` and `effect/`.

## What SeedDesk's maintainer decided

Standing decisions in [DESIGN_PHILOSOPHY.md](DESIGN_PHILOSOPHY.md), “Appearance and themes” — do not reopen in a redesign:

- **Theme is data, skin is code.** Add a built-in or Asset Repository theme; add a skin variant only where data cannot express the look. Settings chooses themes without a gate; the previous look stays available.
- **Original stays default and unchanged.** Do not edit Original or another shipped theme unless the person requested that change.
- **Light or dark, readable either way.** Shipped themes are checked against WCAG 2.1 contrast floors (`4.5:1` body text, `3:1` display text and required marks, `1.5:1` or cued selection) over declared palette pairs on SeedDesk-drawn surfaces and legacy built-in effects, with high contrast off and on. Every theme (shipped or asset repository) must pass those declared floors with high contrast on. Scope: declared contrast only, not full WCAG 2 AA conformance (non-contrast criteria like 200% text resize are outside theme checking). Unmeasured: Theme Bundle 2.0 custom WGSL materials or WASM background layers in ordinary mode (High contrast strips them), CRT resampling, living-background specks, arbitrary wallpapers, blurred windows, and third-party toolkits.
- **The person's settings win.** Themes declare no skipped accessibility rules; Apply asks nothing first. High contrast, Reduce motion, Screen effects off, and `Ctrl+Alt+Shift+E` override every theme. Of these, only High contrast stops a theme's own program ([What stops it](#what-stops-a-themes-own-program)).
- **Broker supplies drawing mechanisms** (shaped boxes, gradients, borders, shadows/glows, blur, window presentation, library screen effects). Policy remains in the replaceable generation.
- **Asset repositories included.** Every app retains compiled-in Original.
- **SIL OFL 1.1 fonts** in a `fonts` directory need no license exception; other material follows ordinary license policy.

## The recipe

**Asset Repository theme:** Open that repository's worktree first. Package the same JSON in a top-level directory with `seeddesk-asset.toml` (`schema = 1`, `kind = "theme"`, `file = "theme.json"`), validation jobs, and `tjm.json`. JSON `name` is local; installed choices are repository-qualified. No `SHIPPED` entry or application rebuild is needed. Existing faces, skins, sounds, and effects work as data; new painters, bundled fonts, and audio remain SeedDesk work. Follow [ASSET_REPOSITORY_THEMES.md](ASSET_REPOSITORY_THEMES.md) for gating/install previews; check [individual permission requests](ASSET_REPOSITORY_THEMES.md#requesting-theme-permissions) and installation/preview limits before declaring an effect. Same brief, checks, and gallery review apply.

**Built-in theme:**

1. **Write the brief before editing:** mood (3–5 words), 2–3 recognizable references; dark/light scheme; owned or personal accent; interface, heading, display, and code faces; corner/edge language; shadows/glows/blur; motion and sounds; screen effects; silhouettes requiring skins. Decide built-in effects before colors: a shipped theme's declared pairs need contrast headroom to clear WCAG 2.1 contrast floors through them. Make routine choices yourself; escalate only real unresolved decisions with a recommendation. Name chosen references when showing the result.
2. **Open worktree and survey:** Open SeedDesk via `open_worktree`, read `AGENTS.md` completely, and survey `crates/seeddesk-appearance/themes` and `crates/seeddesk-appearance/src/appearance` with `python3 scripts/sibling_changes.py`. Build on existing work.
3. **Copy a same-scheme starter** in `crates/seeddesk-appearance/themes/` (`original.json` for dark, `paper.json` for light) to `<name>.json`. Set name, label, scheme, and accent policy. Names: start with a letter, lowercase letters/digits/dashes, ≤64 bytes; reserve `probe` and `effect-*`. Append to `SHIPPED` in `theme/shipped.rs` with a one-line description:

   ```rust
   Shipped {
       name: "<name>",
       file: include_str!("../../../themes/<name>.json"),
   },
   ```

   Add `themes/tjm.json` mapping with the same jobs as `paper.json`.
4. **Write the palette first.** Pick grounds, raised/sunken surfaces, edges, body/muted text, accent/on-accent, and status colors. Derive roles by meaning with a small workspace script, then tune from pictures. Always use the checker's measurements, never a separate contrast/effect model:

   ```sh
   make focused CMD='SEEDDESK_APP_FRAME_DIR=.artifacts/readability ./scripts/cargo.sh test -p seeddesk-appearance --lib -- --ignored --exact appearance::theme::readability_tests::write_pairs'
   ```

   Reads JSON directly in `crates/seeddesk-appearance/themes/` (registered or not) and `.artifacts/theme-drafts/`; writes `<stem>.pairs.json` or `<stem>.draft.pairs.json` to `.artifacts/readability/` (invalid files get `error`). Reports include pair paths (`ink`, `ground`, `under`), need, required/actual ratios, high-contrast presentation, effect minimum, `reads`/`reads_with_high_contrast`, cues/chains, and too-close status/color sets, using resolved accents. Rerun after each palette pass.

   Preserve luminance when recoloring to retain opaque WCAG ratios (reduce saturation if the hue cannot reach it); High contrast uses its own brightness measure and still needs checking. Keep status colors distinct from accent and each other, preserving semantic hue families (go/merge green, untested amber, stop/conflict red). Follow lists identify accent-bearing roles. Readable hints use quiet text, never disabled colors.

   Plan ~7:1 body text for shading effects and ~1.5× floor for other pairs; visible color fringes need near-white on near-black. Tune actual losses from report `written`/`effect`. Check chains (e.g., a 3:1 mark carrying 4.5:1 text can require 13.5:1 end-to-end); if no middle color works, reverse polarity or split the role in code—never weaken a declared pair. Full rules in “Readability” below.
5. **Set remaining tokens:** faces, necessary size changes, shape, elevation, icons, motion, sounds, effect. Leave spacing unless deliberately changing density. Original's shell radii are zero; round/cut shell corners require nonzero small/medium/large radii too.
6. **Choose existing skin variants first.** Add code only for silhouettes data cannot express and only for the control kinds needing them.
7. **Run and repair readability checks.** Shipped theme tests also require every theme besides Original to give notifications a personality, react to each desktop and Mutator event, declare ≥1 particle emitter, and provide both background and typing sounds (the latter two stay off until enabled by the person).

   ```sh
   make focused CMD='./scripts/cargo.sh test -p seeddesk-appearance --lib -- appearance::theme appearance::effect'
   make focused CMD='SEEDDESK_APP_FRAME_DIR=.artifacts/readability ./scripts/cargo.sh test -p seeddesk-appearance --lib -- --ignored --exact appearance::theme::readability_tests::write_shortfalls'
   ```

   The first checks format, faces/sounds/icons/motion/effects, high contrast, effect readability, distinct colors, and chosen accents. The second writes `.artifacts/readability/shortfalls.txt` for shipped themes (including chains and too-close sets, excluding the accent walk). Fix followed rules in colors, never with pair exceptions. Then run repository apps' own-color tests (“Apps in asset repositories”).
8. **Render and inspect the full gallery:**

   ```sh
   make focused CMD='make style-gallery THEME=<name>'
   ```

   Inspect `.artifacts/style-gallery/<name>/review-desktop.png` and `review-apps.png`, then `index.html`/individual PNGs for all states, text sizes, and high contrast. Read final output, `failed.txt`, and `repositories/notes.txt`; fix failed fixtures before showing pictures. Compilation can be long—use `inspect_gate` with `park: true` when healthy broker work is all that remains. `timings.json` records cost.
9. **Iterate outside the build with a draft:**

   ```sh
   mkdir -p .artifacts/theme-drafts
   cp crates/seeddesk-appearance/themes/<name>.json .artifacts/theme-drafts/<name>.json
   make focused CMD='make style-gallery THEME_FILE=.artifacts/theme-drafts/<name>.json REVIEW_ONLY=1'
   ```

   Drafts use the same parser, replace the named theme in every fixture (including Settings), and halt on parser failure. `REVIEW_ONLY=1` renders only the two review pictures at 100% text without contact sheets (omit for every surface). Edit the draft since `themes/` edits rebuild all consumers; `write_pairs` measures drafts without rebuilding.

   Narrow with `AREA="shell mutator"` (areas: `shell`, `widgets`, `apps`, `mutator`, `repositories`), `APP=<id>` (one built-in app), or `APP=<repository>/<id>` (one configured repository app), e.g. `make focused CMD='make style-gallery THEME_FILE=.artifacts/theme-drafts/<name>.json AREA="shell mutator"'`. Area/app rerenders replace only those pictures when theme bytes and review/full profile selection match. `captures.json` records each retained scope's source revision and dirty-source digest: retained pictures may come from earlier code and do not prove the current revision. When settled, copy back, rerun step 7, render the complete shipped gallery, and show those pictures.

   If painting code changed, prove Original against starting base (`git merge-base HEAD refs/heads/$SEEDDESK_MUTATOR_BASE_BRANCH`):

   ```sh
   make focused CMD='make style-gallery THEME=original AGAINST=<revision>'
   make focused CMD='make style-gallery THEME=probe'
   ```

   Undo every unexpected Original pixel difference. Comparison writes `comparison.txt` and side-by-side review pictures. `AREA`/`APP` narrow both sides of `AGAINST` (comparison covers only the newly drawn selection). `AGAINST` supports Original only and refuses review-only runs.

   `THEME=probe` assigns every colour role a unique colour inside an Original-free convex RGB box (preventing probe-role blending or antialiasing from matching an Original colour), excludes pixels actually painted under `TrustedSurface` via per-picture `.trusted-mask` sidecars while still checking adjacent untrusted pixels, reports both total colour findings and distinct affected surfaces, and exports `.artifacts/style-gallery/probe/` even when exiting nonzero on findings. A clean canonical tree produces zero findings; any finding is a leak to fix or a genuine content exception for `scripts/style_gallery_content.json`. Only after editing `scripts/style_gallery_content.json` or `original.json`, recheck exported probe pictures and `.trusted-mask` sidecars directly in your checkout without `make focused` (no compiling, rendering, or worker pool):

   ```sh
   make style-gallery CHECK_ONLY=1
   ```

   `CHECK_ONLY=1` accepts `AREA` and built-in `APP`, leaving `captures.json` and original PNGs unchanged. `original-colours.json` findings and `comparison.json` diffs include tight `box` coordinates and context-crop paths beside reports (`crop_box` is the crop's source rectangle; all boxes use zero-based `x`, `y`, `width`, `height`; crops add up to 12 px of context); the gallery index links reports and labels crops. When `make style-gallery` exits nonzero after sibling app targets select no `style_gallery` tests, parked focused wakes keep the failing `make` step with its finding count and `original-colours.txt` path and label empty sibling selections separately from executed test failures.
10. **Show the two review pictures**, one send-picture call each (“Showing the person”), explaining choices and real costs.
11. **Format, commit, and gate:** `make fmt`, commit, required `make flake-gate` for flagged test changes, then final clean-commit `make check`. Read the actual offer from final output or `make gate-info`.
12. **Apply:** The person chooses the theme in Settings > Appearance > Colors & text and presses **Apply** (under Try or after landing). Choosing Original restores the old look without a gate.

## The theme file

A built-in theme is one JSON file, a `Shipped` entry, and its mapping; Settings lists `SHIPPED` automatically. Every field below is required except `effect`, `daylight`, `desktop_print`, `living_background`, `wave_field`, `flow_print`, `dimensions`, `route`, `puppet`, `optics`, `contours`, `braid`, `strings`, `granular`, `growth`, `flock`, `inlay`, `magnetism`, `photogram`, `kinegram`, `scenes`, `reactions`, `particles`, and `bundle`.

| Field | Meaning |
| --- | --- |
| `schema` | `1` (`FILE_SCHEMA`) |
| `name` | Lowercase letters/digits/dashes, starts with a letter, ≤64 bytes, matches `SHIPPED` |
| `label` | Nonempty choice label |
| `scheme` | `dark` or `light` |
| `keeps_own_accent` | Ignore personal accent here while retaining it for other themes |
| `accent` | `accent`, `focus`, `selection`, `active_control`, `pressed_control`, `on_accent` (color or `null`) |
| `palette` | Colors by `shell`/`widgets`/`forms`/`settings`/`mutator` family |
| `typography` | Faces and family text sizes |
| `shape` | `corners`, `cut_percent`, family radii/edges |
| `spacing` | Family distances |
| `elevation` | Family shadows |
| `skins` | Control kind → variant (`{}` for none) |
| `sounds` | 11 required events + optional window, ambient, typing sounds |
| `icons` | Icon-set/pointer style |
| `motion` | 12 required transition slots + optional transitions |
| `effect` | `null` or ordered library layers |
| `daylight` | Optional dawn/dusk/night palette variants (“Daylight”) |
| `braid` | Optional loom weaving ribbons as windows trade places (“Braid”) |
| `contours` | Optional height bands and contour lines around windows (“Contours”) |
| `desktop_print` | Optional still illustration on built-in desktop (“Desktop print”) |
| `dimensions` | Optional measurements between window edges (“Dimensions”) |
| `flock` | Optional bird formation splitting/regrouping in open space (“Flock”) |
| `flow_print` | Optional typeset page flowing around windows (“Flow print”) |
| `granular` | Optional grain layers collecting on windows (“Granular”) |
| `growth` | Optional branching shoots competing for light (“Growth”) |
| `inlay` | Optional fitted pieces rearranging to fill gaps (“Inlay”) |
| `kinegram` | Optional print moving with title bar (“Kinegram”) |
| `magnetism` | Optional magnetic fields and compasses between windows (“Magnetic fields”) |
| `optics` | Optional dispersive prism and window reflections (“Optics”) |
| `photogram` | Optional stencil and light-sensitive paper (“Contact prints”) |
| `puppet` | Optional articulated figure on a paper stage (“Puppet”) |
| `route` | Optional train routing around windows (“Route”) |
| `strings` | Optional tuned strings plucked by a window corner (“Strings”) |
| `wave_field` | Optional water surface displaced by ordinary windows (“Wave field”) |
| `living_background` | Optional background beneath icons and windows (“Living background”) |
| `scenes` | Optional unlock, lock, session-end, and resume scenes (“Scenes”) |
| `reactions` | Optional notification personality and event reactions (“Reactions”) |
| `particles` | Optional emitters by desktop event (“Particles”) |
| `bundle` | Optional Theme Bundle 2.0: files, WGSL materials, one WebAssembly module (“Theme Bundles 2.0”) |

**Validation & units:** `Theme::parse` refuses missing required fields, unknown fields/roles, other schemas, invalid names/labels, unbundled/wrong-kind faces, out-of-bounds sounds/icons/motion/cut depth, and invalid effect layers/parameters. Shipped-theme tests also enforce registered names, every readability rule, and every high-contrast pair; `repository::validate_theme` refuses any theme with a high-contrast shortfall. Colors are straight `#rrggbb`/`#rrggbbaa`; lengths are logical px scaled with `appearance::metric`/`text_pixels`.

**Positive denominators:** `spacing.shell.start_row_height`, `typography.shell.detail.line_height`, and `spacing.widgets.shared_row_height` must be strictly `> 0`. Source, installed/preview catalogue, and published-theme admission report the exact field and offending value. Positive values stay unchanged; zero gaps, borders, and padding remain allowed.

**Protected controls:** SeedDesk draws these in embedded Original style using identical built-in metrics for drawing and input—no preview, personal accent, or published theme named `original` can supply them ([protected controls](APPEARANCE.md#the-theme-and-how-a-color-is-decided)):
- Lock screen, on-screen keyboard, shutdown questions and progress, administrator prompt, display confirmation, media warning.
- Portal questions (including printing, colours, wallpaper), camera and background access, launcher and shortcut decisions, sharing and keyboard capture controls, Take Over window picker.
- Warnings window, camera details, camera and microphone notices, power warnings (protected both on screen and in screenshots).
- Snipping tool and recording controls (including camera and both audio choices).
- Veil, focus ring, held-grant progress, selection cursor, and outline of a selected or recorded source; a theme cannot replace a live recording frame with corners or blur a selection while the toolbar is out of sight.

**Bar protection:** The rest of the bar can follow a theme, while SeedDesk draws its warning badge, recording readout, active or uncertain microphone indicator, their captions, and notices for the microphone key, dictation, and waiting questions. Minimums at normal text size: bar height ≥34 logical px, tray item width ≥28 logical px; side bars also keep ≥28 logical px across for the marks. A quiet microphone button keeps the theme's appearance. Passive warning badges and microphone indicators can stay visible all session: built-in backgrounds (like Tidepool) may still react to ordinary window bounds under them and their captions (opening the warnings window or showing a private field stops that; no exception for repository themes or pointer input), and a library wallpaper can remain under a protected notice without running the theme's simulation or drawing over it. Wherever a theme's bar layout puts the active or uncertain microphone indicator outside its display or under SeedDesk's camera, sharing, or power plate, SeedDesk also shows the "Microphone in use" plate.

**Curtain & size bounds:** `palette.shell.curtain` must be opaque at every step `daylight_steps()` yields (`Theme::validate` refuses otherwise with `shell.curtain must be opaque (at <step>)`; `curtain_rgba` draws it opaque regardless). Every typography size role (each `TextStyle` `size` and named family size via `Typography::sizes`) must be finite and within 8–96 logical px (`Typography::SIZES`; shipped themes use 9–72). Catalogue admission checks both per theme; themes must still choose readable sizes and contrast inside these bounds.

**Scheme, lock scrim, accents & publishing:** `scheme` drives portal 1/2, generated GTK base, high-contrast polarity, and accent derivation. Keep `palette.shell.lock_scrim` translucent dark/light matching the palette's lock text over arbitrary pictures (live lock screen always draws Original's scrim and text together). With `keeps_own_accent: false`, null accents keep per-family colors until a personal color is chosen, set accent roles apply to families' `follow` lists, and a personal color replaces them with readable derived shades; `true` keeps the theme's accents (for color-tied identity). Per-family accents may differ (Paper keeps its own colors with null top-level accents); the checker measures the resolved result ([APPEARANCE.md](APPEARANCE.md#the-theme-and-how-a-color-is-decided)). The generation publishes resolved `~/.config/seeddesk/appearance/theme.json`; readers overlay known roles on local themes/Original (so older apps draw new data), unavailable choices draw Original, and unsupported skins use the variant fallback below.

## Parts and tokens

Use `paper.json` as a worked example beside each section; role definitions and exact inventories live in `theme/`.

### Palette

Family modules declare roles, Original constants, `PAIRS`, `STATUS`, `DISTINCT`, and accent `follow` lists:

| Family | Paints | Role groups |
| --- | --- | --- |
| `shell` | Desktop chrome, menus, notifications, lock, pointer, overlays | bar/button/pinned; panel/tile; menu/start; notification; lock/forecast; title/focus/launch; pointer; desktop/files; veil/portal; status |
| `widgets` | Shared controls and built-in apps | `shared_*`; table/tabs/find/chart/slider/choice/color/picker/tray; `app_*` |
| `forms` | Control UI forms | `window_*` |
| `settings` | Settings window/pages | `app_settings_*`, `page_<page>_*`, `form_*`, `preview_*` |
| `mutator` | Mutator window | Per-part groups mirroring window, sidebar, transcript, dialogs, cards, jobs, questions, other UI |

Preserve status semantics and color-only distinctions (floor below). Content colors—documents, pictures, Paint palette, syntax/ANSI, chart series, games—stay content.

### Typography

`typography.faces` sets interface (labels/body), heading (window/dialog titles), display (numerals, including Calculator's line), and monospace (code including Mutator code blocks, Notepad, SeedTerm). `original` keeps the surface face; heading/display `original` means interface. Explicit personal font choices win. Example:

```json
"faces": { "interface": "space-grotesk", "heading": "orbitron",
           "display": "orbitron", "monospace": "jetbrains-mono" }
```

Shell sizes are `TextStyle` pairs (`body`, `detail`, `reading`, `clock` with `size`/`line_height`); other families use named sizes. Change only where needed and inspect 75%/130% layouts (wider faces may overflow at unchanged size).

### Shape

`shape.corners` is globally `round`, `cut`, `scoop` (concave inward quarter-circle), or `square`. `cut_percent` (25–100) sets corner reach relative to each radius for `cut` and `scoop` only (60 ≈ a round corner's diagonal depth).

| Radius group | Surface |
| --- | --- |
| `shell.radius.small` | Controls, fields, rows, bar buttons, desktop tiles |
| `shell.radius.medium` | Menus, notifications/tooltips, lock cards, snap preview, title-bar top corners |
| `shell.radius.large` | Panels, dialogs, confirmations |
| `widgets` | Named shared/control/app radii |
| `forms`, `settings`, `mutator` | Named surface/part radii |

Original's shell radii are zero; set all three for round/cut chrome. Shell widths: `edge`, `field_border`, `outline`, `focus_ring`. The shell clamps `focus_ring` to 1–4 logical px before and after scaling (keeping the window ring visible inside the resize band); use `3` for a broad continuous edge fitting at 130% text size, and check both `focus-ring` and `title-active-idle` pictures against the surrounding desktop. `skin::Corner::themed` applies style/depth across painters.

### Spacing

Family heights, widths, padding, gaps, and margins control layout. Change one family at a time only for deliberate density changes and inspect every changed surface at 130%; layout tests cover checked text sizes.

### Elevation

Shadow: `{ "offset": [x,y], "blur": …, "spread": …, "color": "#rrggbbaa" }` in logical px; transparent casts nothing; zero-offset bright shadows glow.

`elevation.shell` has `panel`, `menu`, `popup`, `window`, and `veil_blur`. Window glow excludes its own content and higher windows. `veil_blur` acts only with `skins.veil: "frosted"` (zero draws plain dim). `widgets` holds scrim/popover/menu-shadow values (`WidgetElevation` documents units). Forms/settings/Mutator are `{}`. See the GPU-cost section before heavy use.

### Icons

`icons` sets stroke 0.25–3, corners `drawn`/`round`/`square`/`cut`, fill `solid`/`outline`, and Settings `page_pictures` (`artwork`/`marks`). `pointer` has `shapes` (`standard`/`angular`/`cathedral`), outline 0–4, and colors `palette.shell.pointer_fill`/`pointer_outline`; generated Xcursor follows it ([APPEARANCE.md](APPEARANCE.md#the-icon-set) for defaults/fallbacks).

`pointer` also accepts three optional decoration objects, written only when drawn (Original has none; decoration colors carry no meaning so have no readability pairs; unknown styles parse and draw nothing):

| Key | Fields and bounds | Styles |
| --- | --- | --- |
| `click` | `style`, `colour`, `radius` (radius × widest start/easing share ≤64 logical px), `width` 0.5–12, `start` 0.05–2 of radius (>1 closes in), `spread` transition ≤1,000 ms | `ring`, `drop` (ink pool and splashes), `bloom` (radial glow), `target` (rings and ticks), `prism` (faceted diamond starburst and shards) |
| `trail` | `style`, `colour`, `width` 0.5–16, `fade_ms` 40–800 | `ink`, `streak` (bright core), `sparkles`, `prism` (diamond crystal motes) |
| `reticle` | `style`, `colour`, `arm` 2–32, `width` 0.5–6, `gap` 0–16, `snap` transition ≤400 ms or null | `brackets` (around shell control under pointer), `prism` (bevelled Gothic clasps with diamond pips) |

```json
"pointer": { "shapes": "angular", "outline": 1.25,
  "click": { "style": "target", "colour": "#00d0f1e0", "radius": 22,
             "width": 1.5, "start": 1.9,
             "spread": { "duration_ms": 380, "easing": "ease_out_cubic" } },
  "trail": { "style": "streak", "colour": "#00d0f170", "width": 3, "fade_ms": 180 } }
```

Decorations draw on the on-screen scene only (never in captures) and are disabled under High contrast, Screen effects off, or over lock and credential prompts. Reduce motion removes bursts and trails, and the reticle stands without travelling. The reticle frames shell controls only.
### Motion

Required fields (12): `hover`, `press`, `menu_open`, `menu_close`, `notification`, `window_open`, `window_close`, `window_minimise`, `menu_button`, `launch_outline`, `attention`, `pointer_growth` (`null` disables). Optional: `window_unminimise` (minimise run backwards from bar button), `window_maximise` (maximised or fullscreen), and `window_restore` (leaving either) are written only by themes that move them (absent runs none); `window_drag`, `window_fabric`, `window_concertina`, and `desktop_switch` are optional (“Bending windows”).

Transitions use `duration_ms`/`easing` (named or CSS-style Béziers). Reveals add far-end `opacity`/`scale`/`offset` (from far end opening, toward it closing) and optional fields:
- Axis `scale: [across,down]`, each 0.01–1.5.
- `anchor: [x,y]` from `[0,0]` (top-left) to `[1,1]` (bottom-right); default center.
- Up to 3 ordered `steps` (`at`, `opacity`, `scale`, `offset`), `at` strictly between 0 (far end) and 1 (drawn state).
- Window-only `effect` and `flourish` (“Window effects”), and `deform` (“Bending windows”; also permitted on minimise and maximise/restore).

`window_minimise`/`window_unminimise` take `duration_ms`, `easing`, far-end `opacity`, single `scale`, `toward_button` (0–1), plus optional `steps` (offsets add to travel share toward the button), `effect`, and `flourish`. Effect progress = shown fraction (`1→0` leaving, `0→1` returning); restoring mid-minimise turns back from current position.

`window_maximise`/`window_restore` are morphs. Optional `hold_ms` holds at the old rect easing drawn→far-end pose (`opacity`, `scale`, `offset`, optional `anchor`/`steps` relative to the current rect); `duration_ms` along `easing` then travels old→new rect easing back to drawn. Optional `stagger: [across, down]` (0–0.8 of travel each) delays an axis (e.g., `[0, 0.35]` unfolds across then down). Hold + travel ≤600 ms. Morph `effect` takes ≤6 parameter slots (not `burn`/`wipe`); progress runs `1→0` in hold and `0→1` in travel (an effect hiding at 0 removes at old rect and restores at new).

Morphs wait for a reported redraw at a changed size, extending configured hold by ≤300 ms. The shell handles either drawn size: a growing axis stays at its own size behind a crop widening from the old place; a shrinking axis stretches from the old size. The library's morph program carries the crop; the old title bar stays at the old place on its own track. Only SeedDesk maximised/fullscreen state changes morph (never drags, program resizes, or display changes).

`notification` reveals card arrival; a personality (“Reactions”) plays once landed. Bézier overshoot can grow then settle; opacity stays clamped. Authored window transitions ≤600 ms; flash halves ≥170 ms (`MIN_FLASH_HALF_MS`) in every theme. **Reduce motion** disables every transition regardless of theme. See [APPEARANCE.md](APPEARANCE.md#motion) for remaining types/bounds.

Moving shell surfaces draw at rest and present as broker layers (including shaped boxes; alike-moving cards can share a layer); if textures cannot fit, moving solids use CPU boxes/detail fallback. Presentation tracks sampled ≤8 ms let the broker follow motion every display refresh independently of generation round trips. Opt-in `desktop.menu-transition`/`desktop.window-transition` report composition counts and lost detail under chosen theme/scale/largest text; `shell.themed-scenes` measures notifications once standing.

Author only window motion (no separate frame motion). The launch frame starts `window_open` with the same effect/flourish/sound; the replacement window continues it while the frame fades into it on `launch_outline`. A frame ending without a window leaves on `window_close`. With `null` `window_open`, replacement is immediate and `launch_outline` moves only an outline when placement differs.

### Sounds

Required slots (11): `notification`, `warning`, `unlock`, `logout`, `device_connected`, `device_removed`, `screenshot`, `volume_step`, `resumed`, `paused`, `countdown`. Optional: `window_open` (sounds when opening begins at window or launch frame, no replay on replacement), `window_close` (SeedDesk-requested close only, never session end), and `window_maximise`/`window_restore`/`window_minimise`/`window_unminimise` (accompany filling screen, going back, putting away, and bringing back, independently of whether the theme moves the window). Each is silent, synthesized, or bundled by name; Original sounds only media-key acknowledgement and countdown. Keep events short/quiet; Settings > Sound > Event sounds disables all future requests. Unknown newer waveform/envelope/voice names retain an older reader's own event sound. Add optional fields only; never change an existing field's type.

Up to 16 overlapping notes may each add an optional `voice` (waveform/envelope, swept resonant low/high/band-pass filter, `glide_hertz`, vibrato, FM/ring modulation, pan) to layer distinct timbres (e.g., low body, noisy attack, bell) in one event. `synthesis` optionally supplies stereo, a default filter, small seeded pitch/timing/gain variation, and Poisson-timed `crackle` (random pitch/decay). Absent extensions keep the old renderer and exact mono samples. Stereo is opt-in, letting the caller position window events within their screen. A supplied seed reproduces a play including crackles.

Optional `ambient` (endless background bed of drifting noise, tones, crackle, and scheduled event sounds) and `typing` (per-keystroke sound: ordinary, Enter, Backspace, Space) are toggled in Settings > Sound, default off, follow Event sounds, and are absent in Original. See [APPEARANCE.md](APPEARANCE.md#background-sounds-and-typing-sounds) for formats, bounds, and playback rules.

Built-in theme sound palettes (events | opt-in ambient bed | typing):
- **Kōhaku**: short pitch glides + slightly detuned second harmonic (water drops) | intermittent drops moving over two filtered noise layers | Space gets a lower note.
- **Paper**: close-up foley (pencil taps, layered page rustles, window fire: soft low ignition, filtered roar, seeded pops, final crumple) | flickering crackling fireplace, intermittent distant window rain, occasional ticking clock, odd log settling | typewriter clacks, margin bell, carriage return on Enter.
- **Sci-Fi**: warm console blips, sweeping FM window chirps, rising unlock hum, descending logout oscillator, glassy FM countdown bells | beating engine hum, air handling, electrical shimmer, console chatter bursts, rare acknowledgements, echoing sonar pings | soft console blips, descending Backspace, two-tone Enter.
- **Conversation Pit**: electric-piano bells, softly gliding cushion plops, brief low-level vinyl crackle (ends with each event; only opt-in ambient is continuous) | vinyl hiss, surface crackle, fat pops, warm room tone, groove scratch once per revolution at 33⅓, ice settling in glass | chunky thocks, rattling space bar, Rhodes third under Enter.
- **Afterglow**: short bell chords (unlock/notifications), paired rising/falling intervals (devices), quiet shutter chime; window transitions silent | low wash + softly breaking surf | pitched taps, rising fifth on Enter.
- **Vitrail**: C-Lydian glass-harmonica and celesta FM chimes across all shell/window events, pitched crystal clicks, bell arpeggios | quiet cathedral rain on leaded glass, warm nave drone, distant crystal resonance chimes | delicate glass-tap keystrokes, descending crystal Backspace, fifth celesta chord on Enter.

Use ADSR for held hums, decaying FM for struck bells, and coloured noise with cutoff sweeps for material; keep strong modulation below high pitches (oscillators are not oversampled); avoid sharp amplitude cuts; leave headroom between layers (final normalization caps event peak at its gain). The engine bounds notes, pops, and sample duration before PCM allocation, runs on ≤2 workers, triggers no drawing wakeups, and costs nothing idle.

See [APPEARANCE.md](APPEARANCE.md#event-sounds) for format examples, exact limits, routing, licensing, deterministic WAV export, and opt-in `desktop.theme-sounds` performance workload. OFL permission is fonts-only. Retain WAVs under `.artifacts/theme-sounds/<theme>/` and run `python3 scripts/theme_sound_audit.py .artifacts/theme-sounds/<theme>/` (with `--spectrogram .artifacts/theme-sounds/<theme>/spectrogram.png` for a compact contact sheet to inspect or share via the picture portal) to check duplicate seeds, levels, clipping, DC offset, boundary steps, and spectral balance before shipping a palette. Listen to all unique seeds when the chat can hear audio; otherwise report audit findings and ask the person to listen under Try rather than claiming to have listened. Audio tests record requests/samples and never use host audio. Sound-only changes need no visual gallery; Original's legacy PCM tests are the compatibility check.

### Effect

`effect` is `null` or ordered library layers (lengths in device pixels, times in seconds, colors `#rrggbb`):

| Name | Parameters/bounds | Example |
| --- | --- | --- |
| `scanlines` | `strength` 0–0.5, `period` 2–8 rows, `speed` 0–24 rows/s | 0.12, 3, 0 |
| `vignette` | `strength` 0–0.6, `radius` 0–1, `softness` 0.05–1, `colour` | 0.18, 0.55, 0.45, black |
| `grain` | `strength` 0–0.15, whole `size` 1–4, `speed` 0–3 grains/s | 0.04, 1, 0 |
| `aberration` | `offset` 0–2 pixels at edges | 0.12 |
| `crt` | `curvature` 0–0.2, `glow` 0–0.3 | 0.06, 0.08 |
| `sweep` | `strength` 0–0.25, `width` 0.02–0.5 diagonal, `period` 4–120 s, `colour` | 0.12, 0.12, 12, `#9ad7ff` |
| `cathedral` | `strength` 0–0.45, `arch` 0.1–0.75, `filigree` 0–0.4, `shadow`, `gold` | 0.08, 0.30, 0.16, `#040712`, `#b88a2e` |

Each effect occurs ≤1 time with exact known bounded parameters; `crt`/`aberration` precede recoloring layers. Max 16 parameter slots (a color takes 3). Each layer permits ≤3 changes/s at a point (`scanlines` speed ≤3×period) in every theme; these fixed bounds limit flashing without claiming a complete WCAG 2.3.1 guarantee.

Themes never carry GLSL. New effects require template, matching evaluator, parameters/bounds, `LIBRARY` entry, and tests. The checker measures pairs/cues through moving and still effects at worst conditions; keep palette headroom.

Disable effects in Accessibility or for the session with **Ctrl+Alt+Shift+E**. High contrast draws none; Reduce motion and running on battery fix time zero and omit `sweep`. Lock, credentials, captures, recordings, and shares never show effects. Never give an effect sole meaning; judge the theme without it.

Still layers redraw only on underlying changes; moving layers redraw every refresh even idle, adding offscreen composition/full-screen pass and possibly >1 CPU at 60 Hz in software rendering (hardware cost unmeasured) — prefer still unless movement is the point. Preview with `make focused CMD='make style-gallery THEME=effect-<name>'` or `effect-layers` (never ship). Shell pictures apply effects at 6 s; app/Mutator pictures show drawing before the broker's effect.

### Desktop print

`"desktop_print": "koi"` uses Kōhaku's illustration. Choose ≤1 of `desktop_print`, `living_background`, `wave_field`, `flow_print`, `dimensions`, `route`, `puppet`, `optics`, `contours`, `strings`, `granular`, `braid`, `growth`, `flock`, `inlay`, `magnetism`, `photogram`.

Both visible desktop and capture reserve up to 512 background image placements across all displays (each placement counts, even reusing an image); exceeding this causes SeedDesk to omit the whole reactive drawing and keep desktop controls.

To add a choice, extend `theme::DesktopPrint` and its `png` method. Desktop and Settings decode the same bytes on their respective picture workers and use `DesktopPrint::sample` for the same crop. Theme files cannot supply a path.

The desktop's background worker decodes the print once per preparation, filling each display from centre and rotating clockwise on portrait displays. It shares the personal picture cache and raster budget (4 bytes/device pixel) with no frame clock. Lock screen, high contrast, Screen effects off, and over-budget displays keep the theme's desktop colour; a display's personal picture or solid colour takes precedence. With a print enabled, desktop tiles carry their own solid ground for icon and label, including on displays with a personal background.

### Flow print

Letterpress flows a SeedDesk-written short story around ordinary windows, reflowing line breaks as windows move. Shown only on the built-in background; repository packages need `react_to_windows`, reads no window contents, and themes cannot supply words, markup, or interactive elements.

```json
{"flow_print": {"edition": "night_ferry", "size": 22, "leading": 11, "gutter": 24, "measure": 670, "illuminated": true}}
```

All fields required: `edition` (`night_ferry` or `orchard`), integer logical pixels at normal text size — `size` 16–28, extra `leading` 8–18, `gutter` 12–48, max line width `measure` 360–720 — and `illuminated` (`true` makes room for a 3-line initial where it fits). Body uses `shell.text`, rubric uses `shell.focus_border`, over `shell.desktop_background`.

Fits ≤160 words in 1–2 columns of ≤32 rows, omitting line boxes narrower than 9 em. First 4 outputs can each show a page with ≤64 window exclusions; skipped if body exceeds 96 device pixels or the shared 16 MiB image budget. No animation timer.

### Braid

Bobbin weaves ribbons between windows: dragging a window above its neighbour exchanges places, retracing undoes the crossing, and returning below puts both back at their start with a full twist.

```json
{"braid": {"material": "silk", "width": 25, "pitch": 110, "dyes": ["#eb4357", "#12c0bf", "#f4aa26", "#a781fc"], "wood": "#893f29", "metal": "#fac57b"}}
```

All fields required: `material` (`silk` or `linen`), whole design-pixel ribbon `width` 14–26 and crossing length `pitch` 72–120, 4 distinct `dyes` in initial left-to-right order, plus `wood` and `metal` (all colours opaque).

Omit `bundle`; repository packages need `react_to_windows`; use built-in background. SeedDesk counts ≤8 ordinary windows across the desktop (centres include title bars); each loom needs 2–4 centres ordered left-to-right. The host compares stationary neighbours by geometry (replacing one with an identical rect between samples is indistinguishable from leaving it in place).

During a drag, SeedDesk interpolates heights where two centres cross horizontally — higher goes over — requiring >4 logical pixels vertical separation. A stitch forms once the dragged centre passes 8 logical pixels beyond the other; reversing earlier leaves the weave unchanged.

The loom keeps the last 8 crossings after cancelling successive inverse pairs; a 9th winds the oldest stitch off the left end while preserving outgoing colours. Visible/captured picture refreshes preserve the weave; ambiguous motion, held text selection, loss of permission, suspend, a new session, or a rejected desktop change clears it. No timer.

Up to 2 non-overlapping, non-mirrored displays can each carry a loom (each ≥640 × 360 logical pixels, ≥100% scale, ≤8,192 device pixels/axis). Looms share a 4 MiB placed-raster byte limit; SeedDesk omits them when exceeding this or shared scene limits.

### Contours

Archipelago draws a nautical chart where each ordinary window raises surrounding ground and overlapping slopes add heights (moving windows closer joins seabed contours then raises land above sea level; moving apart reopens the strait).

```json
{
  "contours": {
    "reach": 30, "roughness": 84, "deep": "#06233e", "ink": "#9edada", "coast": "#172f36",
    "bands": [{"level": -38, "fill": "#115071"}, {"level": -12, "fill": "#57a9a6"}, {"level": 0, "fill": "#ffde99"}, {"level": 10, "fill": "#dab77a"}, {"level": 47, "fill": "#6d9977"}]
  }
}
```

All fields required, all colours opaque: integer `reach` 12–48 (extra radius as % of shorter display side; each hill tapers smoothly to 0), integer `roughness` 0–100 (displaces fixed survey grid), and 5–10 `bands` (each `level` is band lower edge, integer −48 to 144, successive increase ≥6, including sea level `0` with ≥2 levels below and ≥2 above). Uses `deep` below lowest band, `ink` for depth lines/highlights, and `coast` for shoreline.

The renderer evaluates the warped seabed, cubic window hills, altitude bands, directional relief, contour lines, and engraved three-layer coastline analytically at every native display pixel (`NodeKind::ContourChart`), behind the native engraved compass rose, graticule registers, and top scale comb.

Omit `bundle`; repository packages need `react_to_windows`; use built-in background on ≤2 non-mirrored outputs ≥640 × 360 logical pixels (≤16 clipped ordinary window rects/chart, ≤2 MiB instrument plates). A single worker prepares the fixed compass, graticule, and scale from output grids and recipe alone; only the desktop reads window rects, using their positions when prepared plates arrive. Changing display arrangement or revoking permission retires a pending delivery. No animation timer.

### Dimensions

Drafting Room measures gaps between facing window edges (including title bars) in real display (device) pixels on each output. When two consecutive gaps have the same device-pixel length (e.g., centering the middle of three windows), the desktop highlights both lines with paired marks; a 1-device-pixel difference breaks the match even if both share the same logical length. Another window can shorten an exposed edge or hide measurements; display boundaries never count as window edges.

```json
{"dimensions": {"axes": "both", "size": 21, "clearance": 9, "limit": 5}}
```

All 4 fields required: `axes` (`horizontal`, `vertical`, or `both`), plus integers `size` (14–26 logical pixels at normal text size), `clearance` (4–24 logical pixels from edge ends and other marks), and `limit` (1–8 labelled gaps/display). Uses `shell.text` for figures and `shell.focus_border` for matched lines over `shell.desktop_background`.

Repository packages need `react_to_windows`; the desktop measures visible ordinary windows on the built-in background. Labels contain only digits and `px`; marks take no input and never reposition windows. The solver favours chains fitting more labels, then wider shared space, running during composition without a timer. Evaluates the first 4 outputs, skipping measurement on any with fewer than 2 or >24 windows, >128 candidate intervals/axis, or type size >96 device pixels, while keeping the blueprint grid visible on each eligible built-in background. Labels share a 4 MiB raster budget across displays.

### Growth

Orangery grows a tree beneath windows: leaving a gap lets shoots reach the light, and moving the gap leaves old branches where they grew while a shadowed bud can become a new leader.

```json
{
  "growth": {
    "internode": 60, "spread": 42, "fork_every": 2, "leaders": 2, "depth": 7, "step_ms": 1160,
    "colours": ["#472237", "#c87f42", "#064839", "#92c73e", "#fff4cd", "#ff7517", "#216c73", "#ffebaf"]
  }
}
```

All fields required, whole numbers: `internode` 40–72 units on a 1280 × 720 drawing (joint spacing), `spread` 15–65 degrees, `fork_every` 2–5 joints, `leaders` 1–3 simultaneous growing shoots, `depth` 4–10 joints beyond trained arms, `step_ms` 760–2,200 ms/step, and 8 opaque `colours` in order (bark, cambium, foliage, young leaves, blossom, fruit, glass, sunlight).

Repository packages need `react_to_windows`; omit `bundle`, use built-in background. Up to 24 ordinary window silhouettes shade a temporary 128 × 72 grid from above. Light changes start the next interval then (a newly lit bud cannot spend time waited in the dark). Holds 40 joints (including 7 trained) and ≤16 buds; a dormant tree waits without a timer.

Only output grid and growth spec go to the worker preparing glass panes, planter, and trained limbs. After re-checking display and permission, the desktop starts the tree with current light (preparation time adds no growth). After a long gap, elapsed growth resolves at once; the desktop draws resulting joints trunk-out across frames at ≤`leaders × (1 + ceil(2400 / step_ms))` joints/frame (8 in example; ≤15 for any valid tree).

Runs on the primary display when eligible, otherwise the first eligible non-mirrored display (≥640 × 360 logical pixels, ≤8,192 device pixels/axis, ≤16,777,216 device pixels total; each drawing unit ≤2 device pixels). SeedDesk discards the tree on permission loss, shell text selection, or session lock; restoring a session starts fresh. Asking for a complete picture during the same session preserves the tree.
### Flock

In Murmuration, moving windows splits the swift formation into smaller groups; moving a window mid-flight redirects birds, and the contrasting traveller shows where an original member goes.

The optional `flock` object requires four fields (see `crates/seeddesk-appearance/themes/murmuration.json` for a complete 224-point formation using the upper 70% of the work area and flights up to 2,920 ms after the last target change):

| Field | Meaning |
| --- | --- |
| `formation` | 64–224 distinct `[x, y]` integer pairs in 0–1,000 per axis, spanning ≥ 100 units per axis |
| `sky` | Flight height in thousandths of work area height, 550–850 |
| `duration_ms` | Max flight time after last assignment, 900–3,600 ms |
| `colours` | 7 opaque colours in order: zenith, afterlight, sun, water, shore, birds, single contrasting traveller |

Place the most distinctive points first: smaller groups use a prefix of `formation`, so a useful outline must emerge early. The first bird keeps its contrasting plumage.

- **Permissions & scope:** SeedDesk draws the flock and estuary on the built-in background; repository packages need `react_to_windows` (without it, a package keeps the plain desktop colour). Original omits `flock`; cannot combine with `bundle` or another background.
- **Display & window limits:** ≤ 2 non-mirrored displays; each work area ≥ 640 × 360 logical px; ≤ 8,192 device px/axis and ≤ 16,777,216 device px total; extents of ≤ 12 ordinary windows intersecting each display.
- **Layout & flight:** Desktop divides the work area into 48 columns × 28 rows, excludes cells touched by ordinary windows, and seeks 2 disjoint sky rectangles. The second needs ≥ 6 columns, ≥ 4 rows, and ≥ 1/4 of the first's area; if both fit, bird counts split by their cell counts. With no useful space remaining, birds hold positions under cover. Each bird gets 1 target; desktop starts new courses from its current position carrying some velocity through turns, tries 3 direct curves and ≤ 8 detours, and flies behind windows if no passage is clear. Nearby birds ease apart in flight. Desktop spaces course changes ≥ 112 ms apart and stops requesting frames once the last bird settles.

### Inlay

In Marquetry, moving a window opens passages between wood fields so boards turn end by end, replacing two individual pearl studs with one more pair of joined cells.

```json
{"inlay": {"cut": 112, "prefer": "rows", "motif": "compass",
  "materials": ["#2b1513", "#673527", "#a65531", "#c68950", "#f1b955", "#d7fff6"], "step_ms": 320}}
```

All five fields are required:
- `cut`: integer, 64–180 logical px.
- `prefer`: `rows`, `columns`, or `basket` (alternates direction by block).
- `motif`: `compass` or `ribbon`.
- `materials`: 6 opaque colours in order: shadow, dark wood, middle wood, light wood, metal, pearl.
- `step_ms`: integer, 100–420 ms per exchange.

- **Repair & timing:** A whole repair takes ≤ 4.8 s; long paths divide this equally across exchanges. If a new window position changes which cells are free mid-turn, the moving piece returns to its old seat before halfway or takes its new seat at halfway and beyond, then the desktop replans from that arrangement.
- **Grid & matching:** SeedDesk centres the grid in the work area and enlarges square cells as needed to fit ≤ 32/axis and ≤ 192 total. Any cell a window touches is unavailable. Desktop keeps pairs that still fit, finds an alternating chain of free and occupied edges between two unmatched cells, exchanges edges along it to add one pair, and stops when no further pair is possible.
- **Permissions, scope & limits:** Repository packages need `react_to_windows`; omit `bundle` and other backgrounds; Original has no inlay. ≤ 2 non-mirrored displays; each work area ≥ 360 × 240 logical px and ≤ 24 ordinary windows; display ≤ 8,192 device px/axis and ≤ 16,777,216 px total.
- **Multi-display & fallback:** Each display keeps its own holes and pairs; displays may share wood and metal artwork at the same device pitch, never a window layout. If the assembled scene cannot fit the complete inlay, the desktop omits the decoration. Revoking access clears both boards.

### Granular

In Hourglass, side-by-side windows beneath the stream catch layers and spill lower layers through the gap when pulled apart.

```json
{"granular": {"source": 500, "pitch": 6, "strata": [480, 390, 270], "cycles": 2, "rate": 250,
  "gravity": 9, "friction": [2, 2, 1], "colours": ["#130f1b", "#466069", "#e79a39", "#ec6050", "#ffedbb"]}}
```

All fields are required; all numbers are integers:
- `source`: 150–850 thousandths of work area width from left (500 centres the stream).
- `pitch`: 4–8 logical px/grain (SeedDesk may increase it to stay within grid limits).
- `strata`: 3 minerals in pouring order, 40–1,200 grains each per cycle.
- `cycles`: 1–4 repetitions; total ≤ 3,600 grains across all cycles (example: 2,280 grains at 250/s).
- `rate`: 60–400 grains/s.
- `gravity`: 4–24 in 1/256 cell per step² (each step = 5 ms).
- `friction`: per mineral; `1` allows rolling ≤ 2 cells, `2` limits roll to 1 cell.
- `colours`: 5 opaque colours in order: glass shadow, reflected light, and the 3 minerals in pouring order.

- **Permissions & scope:** Omit `bundle`; repository packages need `react_to_windows`; use built-in desktop background.
- **Simulation & lifecycle:** Advances ≤ 32 steps/frame on previous supports and catches up on later frames while those supports stay put. When window edges move, SeedDesk discards remaining whole steps, keeps the fractional step, and displaces newly covered grains along the moving edge or into nearby open space whenever a reachable path exists without tunneling through a moving window's persistent interior (keeping trapped grains conserved underneath when no path exists, such as under a maximized window). New openings release grains only from the moment they appear; 1-cell gaps jam until widened. Primary-clicking the upper glass hopper on bare desktop (not while dismissing a menu/panel or covered by a window or desktop icon) empties and refills that display's hourglass back to its full charge. Settled piles need no timer. A request for a complete picture preserves the pile; a new session, rejected desktop change, suspend, or loss of permission clears it.
- **Display, grid & raster limits:** SeedDesk uses ≤ 2 non-mirrored displays, each with work area ≥ 640 × 360 logical px and ≤ 24 ordinary windows; display ≤ 8,192 device px/axis and ≤ 16,777,216 px total. Grid ≤ 384 × 288 cells; a 192 × 160 wash sits behind the hopper, scales, and grains. SeedDesk draws occupied parts of 8 × 8 cell tiles up to 1,048,576 native px of sand/display, omitting the pile beyond that limit. Exceeding shared scene or raster limits omits the whole decoration.

### Contact prints

In Cyanotype, carrying a window positions the stencil on the paper; pausing exposes, moving partway over the first impression gives the overlap both exposures, other windows block light, releasing washes and fixes the print, and the next carry starts a fresh sheet.

```json
{"photogram": {"mask": "dragonfly", "span_percent": 55, "half_dose_ms": 2350, "response": "steep",
  "wash_ms": 3200, "paper": "#fff4d7", "emulsion": "#082957", "stencil": "#ffc164",
  "pigments": ["#0e679e", "#5ed6e7", "#fffce5"]}}
```

All fields are required; use whole numbers and opaque colours:
- `mask`: `dragonfly` or `fern`; `span_percent`: 32–64% across the sheet.
- `half_dose_ms`: 400–6,000 ms for half development under full light; `response`: `soft` or `steep`; `wash_ms`: 600–5,000 ms.
- `paper`, `emulsion`, `stencil`, and `pigments`: 3 pigments in increasing exposure order, each distinct from the others and from the unexposed `emulsion`.

- **Permissions & scope:** Choose built-in background; repository packages need `react_to_windows`; omit `bundle` and other backgrounds.
- **Sheet & stencil:** Sheet follows the display containing the carried window's centre; moving that centre to another display clears the unfinished exposure on the first. Each display keeps its own fixed print until another carry starts there. Stencil travels 12 device px beyond the window's right edge, centred vertically on the frame.
- **Limits & exposure:** ≤ 2 non-overlapping, non-mirrored displays, ≥ 640 × 360 logical px at ≥ 100% scale; studio accepts ≤ 24 ordinary windows; each sheet ≤ 960 × 640 device px. A worker prepares blank stock from sheet widths and recipe alone. Exposure accumulates in 2 × 2 px cells over 20 ms intervals; long moves use ≤ 48 weighted positions. Shadows at interval start block light for that interval; releasing the window clears the shadow mask. Stationary stencils need no timer. After the wash, only printed pixels remain.

### Magnetic fields

In Lodestone, each ordinary window acts as a magnet: facing poles of side-by-side windows at the same height link, resizing taller than wide swaps poles under `aspect`, equal opposing fields leave the needle's pivot bare, and moving past that balance makes the needle reappear pointing the other way.

```json
{"magnetism": {"axis": "aspect", "core": 22, "strength": 117, "pitch": 14, "needle": 34,
  "probes": [[16,13],[84,13],[41,50],[50,50],[59,50],[16,87],[84,87]], "glass": "#0a1920",
  "iron": "#7bd1dc", "filament": "#fff1bf", "brass": "#f4bd65", "north": "#ff493b", "south": "#50cfff"}}
```

All fields are required; use whole numbers and 6 opaque colours (`north` ≠ `south`):
- `axis`: `aspect` (north on right when width ≥ height including title bar, left when taller), `east` (north on right), or `south` (north at bottom). Poles sit 16 logical px beyond opposite edges; the field at each point is the vector sum of pole contributions.
- `core`: 8–48 logical px (softens field near each pole); `strength`: 25–200%; `pitch` (filing spacing): 10–24; `needle` (radius): 16–40.
- `probes`: 1–9 distinct `[x, y]` probe centres as percentages of display width and height, each 5–95.

- **Permissions, scope & lifecycle:** Choose built-in background; repository packages need `react_to_windows`; omit `bundle` and other backgrounds. The instrument reads only current geometry (no clock). A ninth window removes the instrument.
- **Limits & rendering:** ≤ 2 non-overlapping, non-mirrored displays, ≥ 640 × 360 logical px at ≥ 100% scale; the instrument reserves ≤ 4 MiB of placed native metalwork images for both displays combined. A worker makes dials, pole caps, and links from display grids and recipe alone; the desktop samples current window geometry when parts arrive, places compasses, pole caps, and chain links at native resolution, and publishes dipole coordinates so the renderer shades smoky glass, oriented iron filings, and glowing flux ribbons natively per display pixel (`NodeKind::MagneticField`).

### Kinegram

In Zoetrope, dragging a wide window sideways runs the fox 1 stride per 96 logical px, dragging back reverses poses, and vertical motion leaves the pose unchanged. A print can be as small as a triangle with a moving tip:

```json
{"kinegram": {"pitch": 8, "poses": 4,
  "colours": ["#132343", "#404973", "#23737a", "#ffbd63", "#fff3d8", "#d45327", "#ff702a", "#ffa03f"],
  "layers": [{"ink": 3, "poses": [[[200,64], [258,12], [312,64]], [[200,64], [276,35], [312,64]],
    [[200,64], [258,108], [312,64]], [[200,64], [233,35], [312,64]]]}]}}
```

All fields are required:
- `poses`: 4–16; `pitch`: 6–32 logical px. The window's horizontal coordinate selects the pose (first pose at 0), repeating every `pitch × poses` px in either direction, including on displays left of the origin.
- `colours`: exactly 8 opaque colours; ink `0` covers the paper.
- `layers`: 1–32 polygon layers drawn in order, each with `ink` 0–7 and the even-odd fill rule. Each layer supplies 1 fixed polygon or 1 polygon per pose, preserving vertex count and order across the layer. Each polygon needs ≥ 3 integer points in a 512 × 128 drawing area (inclusive of boundaries); ≤ 320 vertices/pose across all layers; ≥ 1 vertex must move.

- **Interlacing:** SeedDesk interlaces poses per vertex in reverse order. Moving past a fixed 1-pitch slit exposes 2 adjacent bands whose proportions determine vertex positions before the desktop draws edges at display resolution. Needs no timer.
- **Permissions, host isolation & limits:** Outside Original only; may accompany a background; omit `bundle`; repository packages need `react_to_windows`. Only the host measures space left by the label and controls in a standard server title bar; the print receives no text. Uses a 4:1 rectangle 20–36 logical px high and skips titles without room. Visible desktop only: stays out of capture, protected scenes, and title bars under a broker transform; tabs, badges, and remote control also exclude a print. A window spanning 2 displays receives its entire visible print or none. Desktop allows ≤ 8 visible pieces, ≤ 98,304 device px of reconstructed artwork, and ≤ 98,304 device px of published artwork per composition.

### Optics

In Spectrum, a white beam hits the midpoint of a glass prism's left face; ordinary window edges in the fan reflect only the colours reaching them, and a second window can reflect the returning band.

```json
{"optics": {"centre": [280, 360], "height": 320, "apex": 60, "rise": 25, "red_index": 1470,
  "dispersion": 160, "bounces": 2, "colours": ["#040913", "#142f44", "#79b0c3", "#99e5fe", "#fff0cf"]}}
```

All fields are required; positions, sizes, angles, indices, and counts are integers; 5 opaque `colours` in order: ground, pool of light, scale, glass, source.

| Setting | Range and units |
| --- | --- |
| `centre` | Prism bounding-box centre: 220–520 thousandths of output width from left, 280–650 thousandths of height from top |
| `height` | 160–360 thousandths of output's shorter side |
| `apex` | 44–68° at prism top |
| `rise` | 15–35° above horizontal for incoming beam |
| `red_index` | Refractive index at 700 nm in thousandths, 1350–1700 |
| `dispersion` | Index increase from 700 to 400 nm in thousandths, 20–160 |
| `bounces` | 1–3 reflections at window edges |

- **Tracing:** Refractive index varies linearly with inverse squared wavelength. Tracing starts with 33 wavelengths and refines split paths up to 256 rays; each ray has ≤ 8 segments, including total internal reflections inside the prism.
- **Permissions, scope & limits:** Omit `bundle`; repository packages need `react_to_windows`. Only window geometry affects the light; the instrument needs no animation timer. ≤ 2 non-mirrored outputs with the built-in background, each ≥ 480 × 320 logical px and ≤ 24 intersecting ordinary windows.

### Puppet

In Lantern Theatre, a jointed figure follows the pointer using 1 reaching limb and 2 legs (each with 2 rigid links and a middle joint; legs share dimensions and move independently).

```json
{"puppet": {"reach": {"links": [79, 93], "flexion": [10, 142], "bend": "left"},
  "leg": {"links": [69, 82], "flexion": [8, 141], "bend": "right"},
  "stride": 72, "lift": 24, "step_ms": 490, "response_ms": 145,
  "colours": ["#20152e", "#623352", "#f89a51", "#ffe596", "#a54c55", "#fff4d5", "#bf8d88", "#f88234"]}}
```

All fields are required; integers throughout. Measure flexion in degrees from a straight limb; `bend` (`left` or `right`) chooses which side of the root-to-tip line the middle joint bends toward.

| Chain | Length of each link | Min flexion | Max flexion |
| --- | --- | --- | --- |
| `reach` | 48–112 | 4–50° | 90–155° |
| `leg` | 64–90 | 4–20° | 128–155° |

- **Motion & colours:** Link lengths, `stride`, and toe clearance (`lift`) share drawing units. Each foot travels ≤ `stride` (40–76) and lifts by `lift` (10–24). One stride is 2 steps of `step_ms` (300–900 ms) each; the planted foot stays in place even if the pointer changes direction. Reach response time constant `response_ms`: 60–300 ms. 8 opaque `colours` in order: ink, dusk, amber, sunlight, shore, feathers, folds, trim.
- **Permissions, limits & budgets:** Leave `bundle` absent; repository packages need `read_pointer`. The stage sits behind desktop content and takes no input; stationary poses need no timer. Every non-mirrored output showing the built-in background can host a stage while the desktop raster budget has room for it (stationary scenery is prepared off the request thread); each ≥ 640 × 360 logical px, ≤ 8,192 device px/side, and ≤ 16,777,216 px total. Only the final 256 × 256 wash scales to fill the output; 5 stationary pieces and the moving figure use native device px. Scenery ≤ 4 MiB/output (including the wash); moving tile ≤ 752 × 800 px; figure scales ≤ 1.5 device px/unit.

### Route

In Night Freight, a locomotive and its cars travel to a station, each car following the track at a fixed distance behind the car ahead (including on curves). A window across the track makes the train brake; after window outlines hold still for 470 ms, the planner tries a forward route around them while keeping track already under the train, and the train waits if blocked. Covering a vehicle stops the train immediately; arriving at the station releases its animation timer.

```json
{"route": {"level": 56, "speed": 37, "spacing": 58, "cars": ["van", "tank", "timber", "coach"],
  "colours": ["#0e182e", "#393568", "#fd936d", "#225064", "#ef704c", "#75d2bc", "#ffe4a1", "#a3b4ce"]}}
```

All five fields are required; numeric fields are integers:
- `level`: line height, 40–75% from top; `speed`: cruising, 24–144 logical px/s; `spacing`: 48–72 logical px along the centreline.
- `cars`: 1–6 cars from `van`, `tank`, `timber`, `coach` in any order.
- `colours`: 8 opaque colours in order: ink, sky, horizon, hills, enamel, trim, lamps, steel.

- **Permissions, scope & limits:** Repository packages need `react_to_windows`; only visible ordinary window rectangles on the built-in background reach the planner. Draws on ≤ 2 outputs ≥ 640 × 360 logical px each; > 24 windows on an output suppresses the route there. Search uses ≤ 98 vertices; smoothed track ≤ 512 points and ≤ 8,192 logical px. The planner checks every segment for clearance before replacing the track. The illustration takes no input.
### Strings

In Soundboard, dragging a window so its lower-right corner crosses the strings plucks them; only the middle 80% responds, and plucking near the bridge vs. the middle changes the sound. Omit `bundle`; repository packages need `react_to_windows`; the instrument uses the built-in desktop background. Turning off Event sounds silences new plucks without disabling the strings.

```json
{
  "strings": {
    "tuning": [50, 57, 62, 64, 66, 69, 74], "material": "bronze", "damping": 5, "gain": 14,
    "colours": ["#160f17", "#44201a", "#a0512b", "#e9a755", "#e7ae59", "#fff1bb", "#164c47", "#75d0b2"]
  }
}
```

All fields are required:
- `tuning`: 3–8 distinct MIDI note numbers (40–76), ordered left to right.
- `material`: `"bronze"` (brighter overtones) or `"gut"` (softer; upper harmonics decay faster).
- `damping`: integer 3–9 (fundamental's decay rate/s).
- `gain`: integer 0–16 (peak gain/pluck as % of full scale; `0` stays silent).
- `colours`: 8 opaque colours in order: ebony, walnut, cherry, maple, brass, ivory, enamel, abalone.

Physics & limits: 6 vibration modes/string; release selects 1 of 7 positions (plucks near either end match their mirror's spectrum); drawing slows oscillation so the shape stays visible; holding a string still requests no frame (continue the pull to sound it, or back out to relax it silently). SeedDesk draws ≤2 banks on non-mirrored outputs ≥640 × 360 logical px, with ≤24 ordinary windows total; a covering window blocks new plucks there; ≤4 strings ring per bank; ≤8 sounds/frame and ≤16/s across both banks.

### Wave field

Tidepool's `wave_field` turns moving window boundaries into wave sources. Repository packages need `react_to_windows` (without it, a package keeps the plain desktop colour); the desktop displaces water using ordinary visible window geometry (no window contents, screen pixels, or pointer input). Wave slopes reflect light and shift small ripples seen through the surface; once waves die away, the water settles to a still picture and requests no more frames.

```json
{"wave_field": {"crest": "#95cdd2", "swell": "#276781", "trough": "#010e23", "speed": 47, "damping": 1.35, "displacement": 0.23}}
```

Fields: 3 opaque colours (`crest`, `swell`, `trough`), `speed` 20–60 grid cells/s, `damping` 1–4/s, `displacement` 0.1–1. Drawn behind desktop icons; a personal background takes precedence. Built-in Tidepool needs no permission prompt; a repository theme without approval to react to windows keeps the desktop colour.

### Living background

`living_background` names one library background drawn instead of plain `palette.shell.desktop_background`, beneath desktop icons and every window, while a display shows the theme's own background (a person-chosen picture or color wins). The broker draws its GLSL in timed steps; themes never carry GLSL.

| Name | Drawing | Parameters/bounds |
| --- | --- | --- |
| `starfield` | Three parallax star layers, nebula, grid horizon | `density` 0.05–0.6; `speed` 0–40 px/s; `twinkle` 0–1; `star`, `nebula` colors; `nebula_strength` 0–0.6; `horizon` 0–0.6 |
| `desk_light` | Window light moving with the hour, lamp pool after dark, rain streaks | `light`, `lamp` colors; `strength` 0–0.4; `shade` 0–0.3; `streaks` 0–0.6; `grain` 0–0.1 |
| `lava` | Lava-lamp blobs, sunbeams, shag pile | `blob`, `glow` colors; `size` 0.04–0.2; `speed` 0–3; `beams` 0–0.3; `shag` 0–0.12 |
| `lagoon` | Striped sun, layered headlands, rippling reflection | `sky`, `haze`, `sun` colors; `speed` 0–2 (`0` holds water still) |
| `kintsugi` | Urushi obsidian lacquer, Voronoi hammered-gold veins, hairline cracks, twinkling maki-e dust | `gold`, `amber` colors; `scale` 1.5–8; `vein` 0.005–0.06; `sheen` 0–0.35; `dust` 0–0.6; `speed` 0–3 |
| `vitrail` | Gothic cathedral rose window, diamond-quarry stained glass, sculpted lead cames, hour-driven sunbeams, prismatic glints | `sapphire`, `ruby`, `emerald` colors; `glow` 0–0.5; `speed` 0–2 |

```json
"living_background": {"name": "starfield", "parameters": {"density": 0.2, "speed": 6, "twinkle": 0.6, "star": "#bfeaff", "nebula": "#2a3f8f", "nebula_strength": 0.3, "horizon": 0.22}}
```

- **Inputs & fallbacks:** Generation hands every background the theme's desktop color at the hour shown, local time of day to 5 minutes, and whether the newest published forecast says it rains now (`desk_light` only). Screen effects off, high contrast, the lock screen, and **Ctrl+Alt+Shift+E** draw the plain color. Reduce motion draws the still form (names no time, zero idle cost). On battery, steps run 4× slower.
- **Validation:** Desktop labels are checked on sampled lightest/darkest grounds drawn without specks (stars, grid lines, fibres, pile) at every third hour, wet and dry.
- **Adding one (code):** Add template, evaluator, bounds, `LIBRARY` entry, and headless GLES comparison in `appearance/living_background/`; register its URI in `desktop/retained_scene.rs` and `seeddesk-render/src/effects/mod.rs`; supply its WGSL pass and CPU evaluator in `effects/background.rs`. `lagoon` shares its CPU drawing with the appearance checker.
- **Cost:** Draws only where the desktop shows, ≤1/step (`starfield` and rain 100 ms; `lava` and `lagoon` 125 ms). Each step is one full-screen fragment pass over the visible desktop; software rendering pays that on the CPU several times/s.

### Daylight

`daylight` defines up to 3 variants of the theme's written palette (its day). Each has an optional `tint` (`colour`, `strength` 0–1) moving roles toward the tint's hue while preserving luminance (keeping pair contrast), and an optional partial `palette` setting roles outright. Status warning/error/success colors, the accent kept apart from them, and `Distinct` sets keep their hue. Because tinted/blended colors take the bytes best preserving luminance, a pair sitting exactly on its floor can still need roles set outright.

```json
"daylight": {
  "dusk": {"tint": {"colour": "#ffa24c", "strength": 0.3}},
  "night": {"tint": {"colour": "#ff9a3c", "strength": 0.45}, "palette": {"shell": {"desktop_background": "#e3d2b4"}}}
}
```

Driven by the clock, not the sun: night 22:30–05:00, dawn 06:00–07:00, day 08:30–17:30, dusk 18:30–19:30, transitioning between bands in 8 steps (32 steps total). Only a theme keeping its own accent may turn. The checker measures all 32 steps with high contrast on (`readability::high_contrast_problems`, repository validation); shipped-theme tests also measure every step with high contrast off and name the step of any shortfall. Generation publishes `theme.json` at the shown step so every reader draws it; high contrast publishes the day.

### Scenes

Optional `scenes` names a short scene per session moment (omit any moment or the whole field for none; Original writes none). Durations are 120–1,000 ms; unknown names draw nothing. Scenes use `curtain`, `curtain_rule`, `panel`, `panel_edge`, `text`, `focus_border`, and `title_button_hover` (no roles of their own).

```json
"scenes": {
  "unlock": {"name": "boot_readout", "duration_ms": 850}, "lock": {"name": "crt_collapse", "duration_ms": 600},
  "session_end": {"name": "crt_collapse", "duration_ms": 700}, "resume": {"name": "crt_warmup", "duration_ms": 600}
}
```

| Scene | Drawing |
| --- | --- |
| `boot_readout` | Ruled curtain rising off-screen with a line of light at its foot while a fixed-width readout types over it |
| `crt_collapse` | Dark closing from above/below to a bright line, collapsing to a point; over a lock screen the dark then lifts |
| `crt_warmup` | Reverse: point drawn out to a line opening into the screen |
| `book_open` | Sheet split at its spine, both halves turned back toward the person |
| `book_close` | Open book on the curtain whose right page turns over and cover closes; fades off a lock screen, or settles into the curtain at session end |
| `curtains_open` | Two pleated drapes under a scalloped valance swinging out past their mark and back |
| `lights_dim` | Warm lamp light fading off-screen while the room dims; goes dark at session end |
| `lights_up` | Dark lifting while warm light swells and settles |
| `rose_bloom` | 12 jewel-toned stained-glass rose petals and leaded mullions blooming outward around a golden oculus |
| `rose_vespers` | 12 stained-glass rose petals folding inward around a central gilded oculus before settling into cathedral vespers |

Moments:
- `lock`: plays over the opaque curtain raised by the locking answer; curtain, exclusive plane, and keyboard leave nothing to the scene. Broker-demanded locks, or locks raised for sleep or dark screens, play none.
- `unlock`: starts only after the broker accepts the passphrase and the lock lifts; keyboard is back at once and the scene claims no press.
- `session_end`: holds the end-of-session directive only once every window has closed and every program agreed; **End anyway** skips it.
- `resume`: plays when the broker's resume count changes once screens light, or not at all if they stay dark for 2 s.

Reduce motion and high contrast play none. Lock and session-end scenes use the embedded Original palette and play behind password and shutdown controls. Scenes are screen-only (never in captures, recordings, or shares), drawn as plain translucent rectangles redrawn every refresh for their duration. Runtime: [APPEARANCE.md](APPEARANCE.md#scenes).

### Window effects

Window transitions alone may name a library effect (menus/notifications may not). The broker draws surfaces via matching GLSL/Rust arithmetic at transition progress (`0` = far end, `1` = window as drawn); the shell applies it to title bars too.

| Name | Drawing | Parameters/bounds |
| --- | --- | --- |
| `burn` | Ragged front consuming bottom-up; optional fire | `ember`, `scorch` colors; `edge` 0.02–0.4 window depth; `grain` 8–128 logical px; optional (0 = absent): `spread` 0–1, `flame` 0–1, `smoke` 0–1, `shimmer` 0–6 logical px, `ash` 0–1, `brown` 0–1 |
| `wipe` | Uncover from an edge behind shaded/lit front | `direction` 0 top / 1 bottom / 2 left / 3 right; `edge` color; `glow` 0–1; `width` 1–96 logical px; `shade` 0–0.6 |
| `hologram` | Projected from top behind scanning edge; interference bands and side fringe fade as it settles | `tint` color; `bands` 2–32 px apart; `strength` 0–1; `edge` 1–96 px |
| `slices` | Horizontal strips narrowing to middles at moments of their own, ends lit | `height` 2–64 px; `spread` 0–0.8; `glow` color; `fringe` 0–48 px |
| `glitch` | Arriving block by block; some blocks flash swapped channels/tint on landing | `width` 4–128 px; `height` 2–64 px; `tint` color; `jitter` 0–1 flashing share |
| `materialise` | Gathering out of glowing grains | `glow` color; `grain` 1–64 px; `edge` 0.02–0.4 |
| `fold` | Map-folded sheet, alternately shaded panels, drawn creases, flattening at 1 (never hides) | whole `across`/`down` 1–6 panels; `shade` 0–0.6; `crease` color |
| `prism` | Voronoi stained-glass shatter with optical RGB chromatic dispersion, dark leaded cames, gilded bevel glints, flying diamond overlay shards | `sapphire`, `ruby`, `gold` colors; `shard` 18–128 px; `dispersion` 0–18 px; `lead` 1–6 px; optional `glint` 0–1, `spread` 0–1 (radial wave from close origin or centre) |

```json
"effect": {"name": "burn", "parameters": {"ember": "#ffb04a", "scorch": "#2f1d0f", "edge": 0.14, "grain": 36, "spread": 0.85, "flame": 0.85, "smoke": 0.5, "shimmer": 3, "ash": 0.7, "brown": 0.7}}
```

- **Optional parameters & compatibility:** Omitted optional parameters draw nothing. For `burn`: `spread` bends the front into a ring from the close origin (close button, or near top-right if none); `brown` toasts paper ahead of the rim; `flame` lights the rim white-hot with twinkling ember specks, flickers the front, leaves ember-veined crumbling char behind, and sends flame tongues past the window top; `smoke` rises above them; `shimmer` wavers the window ahead of fire by reading beside each point; `ash` sends sparks up and ash flakes down. Flames, smoke, sparks, and ash are the overlay, drawn in front of the window and title bar over the frame widened by `Effect::margin` (≤220 logical px above, ≤20 each side). Keep new parameters optional (`0` = "as before"); published readers keep their own transition for unknown effects and draw known effects without unknown parameters.
- **Flourishes:** `crt_line` (focus color at a collapsing window's line/point); `paper_roll` (panel colors along a wipe; has its own track); `embers` (rising along a bottom-up burn as broker particles riding the burn front—see “Particles”, so Screen effects off removes them; a burn with `flame`, `smoke`, or `ash` draws its own on GPU and needs none); `brackets` (4 focus-colored corners locking onto a morph's old place and flying ahead to its new one, or closing in on an arriving/leaving window); `beam` (≤24 light points between a window and its bar button while minimising/restoring); `cushion` (spreading shadow and 6 panel-colored puffs as a window lands after opening, return, or morph). Unknown names draw nothing; changing-shape light lines redraw afresh as often as the broker can be asked.
- **Transitions & degradation:** Self-closed windows are already gone; Reduce motion disables transitions. Fade opacity too so unsupported effects (e.g., single-color surfaces) can still leave. On GPU, window surfaces and chrome redraw together through the effect. Without texture capacity for a chrome layer, title bars/rings use small CPU pieces moving only when recomposed, capping effect light to each piece's alpha (solid colour is premultiplied). If that composition exceeds its element budget, shed first the moving windows' pixel-by-pixel `elevation.shell.window` glow, then the effect on their title bars and rings (never on window contents, which the broker draws), before shedding anything else.
- **Writing a new effect:** Template defines `vec4 seeddesk_window_effect(vec2 point, vec4 colour)` and, to draw past the window, `vec4 seeddesk_window_overlay(vec2 point)` (`point` may lie outside 0–1). Broker declares `window_parameters[4]` (16 slots, divided by 1024), `window_progress`, `window_size` (frame in logical px), `window_time` (seconds, running with track and stopping at end), and defines `vec4 seeddesk_window_sample(vec2 point)` (window's premultiplied colour at another frame point, nothing beyond its surface; overlay reads nothing). Match the arithmetic in Rust (`Effect::apply_at`, `Effect::overlay`), report overlay margin in `Effect::margin`, keep flicker ≤3 changes/s, and hold the evaluator to the broker in `src/compositor/headless/window_effect_engine_tests.rs`. Overlay + sampling cover heat shimmer, refraction, glitch shifts, chromatic tearing, ripples, glows, sparks, and smoke.
- **Preparation & cost:** Desktop prepares window-effect programs across initial answers after a theme or display change; the broker compiles and keeps each program as an answer names it, and prepares its particle program per rendering device. Effects run during window transitions: fire's surface pass adds 2–5 noise lookups/window px near the front (far pixels settle on base alone), and its overlay adds 1 quad (window + ≤220 px above) with up to a dozen lookups near flames. Paper's close draws no CPU flourish. Hardware GPU cost is unmeasured; software-rendered sessions run burn at a few frames/s.

### Reactions

Original omits `reactions`; each part is optional. Themes configure acts from `appearance/skin/reaction.rs` or describe a gear train with `appearance/theme/reactions/mechanism.rs`. Unknown styles and acts draw nothing.

```json
"reactions": {
  "notification": {"style": "transmission", "duration_ms": 1200},
  "mutator": {"gate_passed": {"act": "sweep", "duration_ms": 900, "colours": ["#6fffb4"]}},
  "desktop": {"screenshot": {"act": "scan", "duration_ms": 450}}
}
```

| Part | Slots | Drawn over |
| --- | --- | --- |
| `notification` | One personality: `style`, `duration_ms`, optional `colours`, `sound` | Each arriving popup card once landed |
| `mutator` | `gate_passed`, `gate_failed`, `merged`, `question`, `flaky` | Chat's sidebar row in Mutator |
| `mechanism` | Gear train with flywheel and pawl | Unused space beside window buttons |
| `desktop` | `device_connected`, `device_removed`, `screenshot`, `volume`, `battery_low` | Status area, captured region, volume panel, or battery notice |

- **Notification personalities:** `transmission` (header bar sweeps in, words type behind a cursor; held hidden while card arrives); `sticky_note` (tape strip, slap smudge, lines; `colours`: ink, tape, smudge); `cushion` (warm glow and dust on landing; `colours`: glow, dust); `stained_glass` (embedded gilded crown diamond crest, swelling jewel halo with rising diamond motes, sweeping cathedral sunbeam across corner keystones; `colours`: primary, secondary, gold). Its `sound` replaces the `notification` sound for ordinary notifications.
- **Desktop & Mutator acts:** Fields: `act`, `duration_ms`, optional `pulses` (1–6 equal shares of duration), and ≤4 `colours` (main first; omitted uses the event's status colour). Acts are silent; desktop events use their own `sounds` slot. Acts: `sweep` (band of light and lit foot), `alert` (edge glow/pulse), `stamp` (ink stamp of event word: `APPROVED`, `REJECTED`, `LANDED`, `QUESTION`, `FLAKY`), `groove` (stacked seventies stripes sliding through), `scan` (shutter line and corner brackets), `flash` (fading flash, photo corners; `colours`: light, mounts), `ripple` (spreading rings), `prism` (sweeping faceted stained-glass jewel wave with glowing diamond crest and leaded edge flash).
- **Rules:** Durations 1–2,000 ms; >1 pulse requires ≥340 ms/pulse in every theme. Decoration only (words still say what happened); nothing plays under Reduce motion, high contrast, or Screen effects off. Redrawn afresh while playing; see APPEARANCE's “Reactions”.

#### Linked window buttons

Escapement uses `reactions.mechanism` to drive a gear train when a window button switches, minimises, or restores an ordinary window. Repository packages need `link_controls`. Requires spare bar space without a scrollbar (shrinks down to 1 logical px/tooth on shorter bars). Wheels turn briefly and silently on engage; a button press takes over at current speed; settled wheels stay visible without requesting another frame.

The first available single-window buttons each drive 1 pinion up to `teeth.len()`, plus 1 extra flywheel at the end (one individual button can drive a pinion and the flywheel). Opening/closing windows adds/removes pinions; minimising keeps the button and pinion; grouped buttons have none. Its two decorative rasters take no input, leave button bounds/names/actions unchanged, appear on screen, and stay out of shared monitor captures.

```json
{
  "mechanism": {
    "teeth": [14, 10, 16, 12, 14, 10], "flywheel_teeth": 18, "inertia": 0.84, "backlash": 0.58,
    "drag": 1.42, "drive": 26, "colours": ["#0b1a20", "#efbc6b", "#58efcb", "#fff2d0"],
    "gain": 0.155, "resonance_hz": 548
  }
}
```

All fields are required: `teeth` (2–6 pinions; every wheel including `flywheel_teeth` has an even tooth count 8–18), `inertia` (flywheel relative inertia 0.3–2), `backlash` (0.08–0.8 tooth pitches free play), `drag` (1–4/s), `drive` (12–28 pitches/s), `colours` (4 opaque colours: ground, metal, enamel, index in order), `resonance_hz` (240–1,200), `gain` (0–0.18). Tooth/pawl impulses set the short event sound's strength and overtones; `gain` 0 or disabling event sounds silences it. Motion stops within 2 s of the last push. A protected surface or withdrawal clears the train and drops pending strikes (a cue already handed to the sound host may finish playing).

### Particles

Optional `particles` maps desktop events to ≤4 emitters each. Generation converts them into broker emitters on event; the broker simulates and draws them every refresh until the last particle dies. Unknown events and sprites draw nothing; Original declares none and may not.

Events: `window_open` (window or launch frame), `window_close` (requested close), `window_minimise`, `window_unminimise`, `window_maximise`, `window_unmaximise`, `notification` (card arriving), `unlock` (desktop back after lock), `launch` (frame going up), `click` (press on this desktop's own pointer—the single press hook shared by pointer personalities).

```json
"particles": {"window_close": [{
  "sprite": "ash", "from": "front", "every_ms": 12, "for_ms": 600, "life_ms": [1000, 2000],
  "speed": [20, 80], "direction": -90, "spread": 120, "gravity": [0, 30], "drag": 1.2,
  "wander": 12, "wander_hz": 0.8, "size": [6, 3], "spin": [-180, 180], "flutter_hz": 1.2,
  "colours": ["#3a2a1fe6", "#8a7d7000"], "fade": [0.1, 0.3]
}]}
```

| Field | Meaning and bounds |
| --- | --- |
| `sprite` | `dot`, `spark` (streak), `pixel`, `scrap` (paper), `ash`, `ember`, `star`, `bubble`, `confetti`, `ring`, `prism` (leaded stained-glass diamond) |
| `layer` | `windows` (default: over windows, under shell art), `desktop` (behind windows), `front` (over shell, under pointer) |
| `from` | Birthplace on subject in shares from top-left (`−1…2`): `{"point": [x,y]}`, `{"line": [[x,y],[x,y]]}`, `{"edges": ["top",…]}`, `{"area": [[x,y],[x,y]]}`, `"whole"` (default), `"front"` (moving burn/wipe front; else bottom edge) |
| `rides` | `still` (default), `window` (born at window's presentation position), `carried` (also moves with it) |
| `delay_ms`, `burst`, `every_ms`, `for_ms` | Start ≤4,000; initial burst; steady births every `every_ms` for `for_ms` ≤8,000 |
| `life_ms` | Shortest/longest life, 1…8,000 |
| `speed`, `direction`, `spread`, `outward` | px/s ≤4,000; degrees clockwise from right; full spread ≤360; `outward` measures from direction out of birthplace |
| `gravity`, `drag`, `wander`, `wander_hz` | px/s² ≤8,000; speed share lost/s ≤20; px ≤128 at ≤4 Hz |
| `toward`, `pull` | `button` (window's bar button), `middle`, or `pointer`; share of distance drawn there by death |
| `size`, `size_spread`, `stretch_ms` | px at birth/death ≤160; random shrink share; streak length in ms of travel ≤1,000 |
| `spin`, `align`, `flutter_hz` | degrees/s ≤1,440; turn along path; tumbles/s ≤1.5 |
| `colours`, `pick`, `fade`, `glow` | 1–4 colors over life, or one picked per particle; fade-in/out shares; halo 0–1 |

Limits & rules: ≤160 live particles per emitter. Shown nowhere (and carry no meaning) under Reduce motion, high contrast, Screen effects off, the session shortcut, lock screen, credential prompts, screenshots, recordings, and shares. Settings' readability checks ignore them—keep them small, brief, and away from crossed text. Never loop from theme data (zero cost with none in flight; see GPU-cost section for burst cost). `make style-gallery THEME=<name>` keeps `shell/particles-<event>-<ms>ms-text-100.png` frames drawn by the broker's CPU reference over the shell with a stand-in for the window.
### Bending windows

Window transitions (`window_open`, `window_close`, `window_minimise`, `window_unminimise`, `window_maximise`, `window_restore`) may name a deformer from `appearance/window_deform.rs`, bending window and title bar proportionally to distance from resting state:

```json
"deform": { "name": "fold", "parameters": { "folds": 3, "toward": 0 } }
```

Parameters are optional (defaulted); out-of-bounds values are refused, unsupported parameters ignored, and unknown names bend nothing (forward-compatible with newer themes).

| Name | Bend | Parameters (default) |
| --- | --- | --- |
| `genie` | Poured into button, nearest side first | `lag` 0–2 (0.8), `pinch` 0.02–0.5 (0.08) |
| `fold` | Letter-folded onto one edge | `folds` 2–6 (3), `toward` 0 top/1 bottom, `depth` 0.8–6 (2.5), `shade` −1–1 (0.4) |
| `paper_plane` | Folded dart flying to button | `flight` 0–1 (1), `lift` 0–1 (0.35), `arrive` 0.02–1 (0.08), `shade` |
| `crumple` | Crushed into creased ball | `ball` 0.05–0.8 (0.22), `creases` 0–1 (0.6), `shade` |
| `curl` | Page-peeled from corner or edge | `from` 0–7 (0 bottom right), `radius` 0.02–0.3 (0.1), `depth`, `shade` |
| `flip` | Turned about centre in perspective | `angle` −180–180° (90), `axis` 0 upright/1 level, `depth`, `shade` |
| `swing` | Swung about one edge in perspective | `angle` −120–120° (70), `hinge` 0–3 (1 bottom), `depth`, `shade` |
| `jelly` | Squashed/stretched, springing back | `squash` 0–0.6 (0.3), `bulge` 0–0.6 (0.2), `wobbles` 0.5–6 (2.5), `anchor` 0 bottom/1 top/2 middle |
| `ripple` | Rings rippling from centre | `waves` 1–8 (3), `amplitude` 0–48 px (14), `shade` |
| `twist` | Swirled about centre | `turns` −2–2 (0.75), `shrink` 0–1 (0.6) |
| `flag` | Waving from pole edge | `waves` 0.5–4 (1.5), `amplitude` 0–64 px (24), `pole` 0–3, `shade` |
| `cathedral_arch` | Pointed Gothic lancet arch, ribbed vault perspective | `crown` 0–0.45 (0.24), `taper` 0–0.65 (0.36), `vault` 0–0.6 (0.24), `depth`, `shade` |
| `rose_vault` | Curved 3D Gothic stained-glass lantern dome, quatrefoil groin ribs | `dome` 0–0.55 (0.26), `pinch` 0–0.65 (0.34), `ribs` 0–0.4 (0.16), `depth`, `shade` |
| `lancet_funnel` | Pointed Gothic lancet spire sweeping into taskbar button | `lag` 0–2 (0.78), `pinch` 0.02–0.5 (0.08), `spire` 0–0.6 (0.28), `depth`, `shade` |

Negative `shade` lightens (hologram glow). On minimise, travelling deformers (`genie`, `paper_plane` with `flight`) carry the window to its button themselves: set minimise `toward_button` 0 and `scale` 1, or `flight` 0 when minimise carries it. Bends compose with the window effect (overlaid while bending) and reveal fade/scale/move (following it); shell flourishes draw unbent.

Choose at most one drag deformer (`window_drag`, `motion.window_fabric`, or `motion.window_concertina`—mutually exclusive):

- **`window_drag`**: jelly wobble lagging behind the pointer grip and springing back on release, e.g. `{ "stiffness": 0.4, "damping": 0.22, "reach": 44 }` (`stiffness` 0.1–1, `damping` 0.05–1, `reach` 2–96 logical px). Keeps accepting input while wobbling; needs no permission.
- **`motion.window_fabric`**: woven sheet (Sailcloth: `{ "window_fabric": { "warp": 0.86, "weft": 0.54, "shear": 0.42, "bending": 0.32, "damping": 0.29, "reach": 112, "shade": 0.2 } }`). Desktop pins the gripped cell's four corners and steps pulls through a 9×9 grid every 4 ms. Bounds: vertical `warp`, horizontal `weft`, diagonal `shear` 0.1–1; `bending` and `damping` 0–1; `reach` 2–120 logical px; `shade` 0–0.24. Fold lighting comes from local slopes, stretch, and shear; broker interpolates the mesh at display refresh; input stays at ordinary window coordinates. Repository packages need both `deform_windows` and `read_pointer` (stays flat until both are granted). Protected surfaces or withdrawal discard the sheet and predicted motion; resting sheets request no frames. When the broker cannot present title bar and focus ring separately, both stay flat so newly private frames show them at input positions.
- **`motion.window_concertina`**: contact folds when dragged sideways by title bar (flat in free space; contacting a stationary neighbour closes panel pairs sequentially between that edge and the grip; gripped section stays flat; pulling back reopens in reverse; exceeding available travel flattens again; holding still requests no frames; visual-only, restoring ordinary shape on release). All four fields required, e.g. `{ "window_concertina": { "panels": 8, "compression": 0.48, "reach": 150, "shade": 0.39 } }`: `panels` 4, 6, or 8 equal width panels; `compression` 0.2–0.75 (max shortening fraction/panel); `reach` 8–160 logical px; `shade` 0–0.45 (fold shadow depth; weaker ridge highlight). Repository packages need `read_pointer` (grip), `react_to_windows` (neighbour), and `deform_windows` (carried window). Desktop leaves the window flat during remote control, capture, or when >64 neighbours need testing.

`desktop_switch` animates virtual-desktop switches: `duration_ms` ≤600, `easing`, `style` (`slide` sideways, `cube` cube faces, `warp` stretching into distance as next desktop arrives out of it, `triptych` hinged Gothic altarpiece doors swinging open while next desktop glides forward from sanctuary nave), optional `shade` 0–1. Leaving desktop's windows stay drawn until finished; transitioning windows take no input.

The broker draws bends as small-cell meshes (API 162; cost in “The broker's GPU primitives and what they cost”). Reduce motion stops every bend; Original bends nothing; still galleries show no bend. Render shipped bends via:

```sh
make focused CMD='SEEDDESK_APP_FRAME_DIR=.artifacts/bends ./scripts/cargo.sh test -p seeddesk --all-features --lib -- --exact compositor::headless::bend_tests::every_shipped_bend_is_drawn_along_its_way'
```

Outputs `bend-<theme>-<open|close|minimise>-<step>.png` (from near far end to standing). Add new themes to the fixture's theme list.

### Skins

`skins` maps control kind to variant; Original uses `{}`. Example:

```json
"skins": { "button": "bevelled", "focus_border": "brackets", "capture_outline": "brackets", "progress": "segmented", "veil": "scanlines", "curtain": "grid" }
```

### Theme Bundles 2.0

Optional `bundle` (`ThemeBundleSpec`, `theme/bundle.rs`) declares sidecar files, WGSL materials, and ≤1 WebAssembly module. Theme JSON stays `schema: 1` (`FILE_SCHEMA`); bundle requires `bundle_schema: 2` (`BUNDLE_SCHEMA`). Bundle-less themes omit `bundle` (unchanged read/write). `Theme::validate` refuses Original with a bundle (preserving its pixels and file).

`ThemeBundleSpec::validate` validates the whole bundle before reading files and refuses unknown fields:

- **`assets`**: ≤256 (`MAX_BUNDLE_ASSETS`), each `{id, kind, path, sha256, max_bytes}`. Per-kind limits (`BundleAssetKind::max_allowed_bytes` from `AssetDecodeBudgets::DEFAULT`): `font`/`mesh3d` 8 MiB, `svg` 1 MiB, `texture`/`normal_map`/`roughness_map` 16 MiB, `audio` 4 MiB; declared `max_bytes` sum ≤128 MiB (`MAX_BUNDLE_TOTAL_BYTES`). External repos have tighter limits (**Files**).
- **`materials`**: ≤32 (`MAX_BUNDLE_MATERIALS`) WGSL files, `{id, role, wgsl_path, sha256}` + optional `ping_pong_id`, `quality_cost`, `kept_under_reduce_motion`. Roles (`BundleMaterialRole`): `screen_post`, `living_background`, `window_effect`, `surface_material`, `ping_pong_sim`. Only `ping_pong_sim` names a `ping_pong_id` (each its own). Ids cannot start with `seeddesk:` (`RESERVED_MATERIAL_PREFIX`, reserved by SeedDesk). `screen_post` requires `draw_overlay` (sufficient for tint, grain, or frame overlay); colour grading, blur, and distortion also need `read_screen` to sample original pixels; pointer input is separate (`read_pointer`).
- **`wasm`**: ≤1 optional `BundleWasmModule` `{path, sha256, max_fuel_per_frame, max_memory_bytes, origin, allowed_layers}`. Fuel: 1–2,000,000/frame (`MAX_WASM_FUEL_PER_FRAME`; use `DEFAULT_WASM_FUEL_PER_FRAME` = 500,000 without reason for more). Memory: whole 64 KiB pages ≤16 MiB (`MAX_WASM_MEMORY_BYTES`). `allowed_layers`: ≥1 distinct `WasmDecorationLayer` (`background`, `window_chrome_decoration`, `ambient_foreground`). `origin` (`WasmOriginPolicy`) records provenance and load eligibility ([ASSET_REPOSITORY_THEMES.md](ASSET_REPOSITORY_THEMES.md#theme-bundles-20)).
- **Ids, paths, hashes**: ids are 1–64 bytes of `[a-z0-9._-]`, starting with `[a-z0-9]`, unique per list. Paths pass `validate_relative_asset_path` (relative POSIX, ≤256 bytes, no leading `/`, `\`, control chars, or empty, `.`, or `..` segments). `sha256` is 64 lowercase hex digits matching the file hash.

Renderer preparation in `crates/seeddesk-render` ([RENDER_ENGINE.md](RENDER_ENGINE.md#6-safe-wgsl-materials-theme-bundles-20-and-gpu-swatch-readability)):

- **Files**: bounded reads, `sha256` checked, and header-only validated by `seeddesk-appearance`'s `theme/bundle_assets.rs` (re-exported by `vector/budgets.rs`) under `AssetDecodeBudgets` before decoding. `External` repos (`WasmTrustContext::ExternalRepository`) get `STRICT_UNTRUSTED` (half of defaults: 8 MiB texture, 1 MiB module, 128 assets, 64 MiB total, 2048 px/side), approved or not; their WASM loads only when installed and the person approved that exact module. `budgets_for_trust` in `seeddesk-appearance` is the sole budget source; install, preview, and apply share the same checks (refusing over-limit or unapproved external themes at install/preview, not only apply), removing or withdrawing any previously accepted theme/preview whose repo became external or whose approval was withdrawn or moved.
- **Materials**: parsed to `naga` IR and validated via `ShaderPolicy::theme_material()` (`wgsl/validate.rs`): no recursion; statically bounded loops (≤64 iterations, ≤3 deep); bind groups 0 and 1 only; no storage buffers/textures, atomics, or compute entry points; static cost ceiling feeding the quality ladder. `ShaderCompileWorker` (`wgsl/worker.rs`) compiles off the drawing thread to SPIR-V and GLSL ES 3.00; `DiskShaderCache` caches per driver. Because GLSL ES leaves out-of-range indexing/texel fetch undefined and `naga`'s GLSL writer checks neither, GLSL is emitted from a rewritten copy (`wgsl/restrict.rs`, `ShaderPolicy::restrict_gles_bounds`) clamping dynamic array/vector/matrix indices and restricting `textureLoad` to level 0 of plain 2D textures at clamped coords (else refused); Vulkan compiles WGSL via `wgpu`, which restricts bounds itself. Repo materials/emblems prepare in a short-lived render-daemon child capped at 512 MiB address space and 10 s CPU time; each emitted GPU shader text (normalised WGSL, each GLSL ES stage) ≤1 MiB, bundle total ≤16 MiB, else refused (RENDER_ENGINE.md, "Repository content is prepared in a child"). Written against `pass3d::shaders::MATERIAL_PASS_PRELUDE_WGSL` and registered in `CustomShaderRegistry`; `ping_pong_sim` reads prior frames from `PingPongPool` (≤16 sims, ≤4,194,304 px each).
- **Material inputs**: straight-alpha encoded sRGB on every tier and in FP16 mode (matching `fs_main` output). `input0`/`input1` provide: `Backdrop` = drawn content under the pass regardless of working-target storage (premultiplied, linear light in FP16); `Surface` = window colour divided by alpha when premultiplied (as Wayland buffers are); `Resource` = bundle texture texels as stored; `PingPong` = prior simulation output. Multiply by alpha in shaders only when compositing colours directly. Without `read_screen`, `load_input0`/`load_input1` read transparent in `screen_post`; without `read_pointer`, `mp.pointer` reads 0 in every material even with screen access.
- **WebAssembly module**: runs in `ThemeSandbox` (`sandbox/`, `wasmi 1.1.0` interpreter). Fuel refills before each `tick`/`on_event`, clamped to 1–2,000,000 (`MAX_FRAME_FUEL`; default `DEFAULT_FRAME_FUEL` = 500,000). Linear memory clamped to 64 KiB–16 MiB (`MEMORY_LIMIT_BYTES`); 1 instance, 1 memory, ≤4 tables of 4,096 elements. Sole import module: `seeddesk_theme_v1` (`HOST_MODULE_NAME`: read-only time, pointer, viewport, scale, accessibility + visual emitters; no file, network, clock, or system access); other imports are refused at instantiation. Traps or fuel exhaustion discard frame output and permanently quarantine the sandbox (`SandboxStatus::Quarantined`). Frame limits: ≤1,024 nodes (`MAX_SANDBOX_NODES`), ids ≥`SANDBOX_NODE_ID_BASE`; `emit_image_asset` names only bundle assets and `emit_material_pass` only bundle materials (stepping only its `ping_pong_id`; bundles declaring none may name none); ≤8 material passes/frame (`MAX_SANDBOX_MATERIAL_PASSES`); all drawn items across all layers must lie on the output and cover ≤6 output areas (`SANDBOX_FRAME_FILL_OUTPUTS`), dropping off-output or over-budget items. Each material pass counts `SandboxMaterial::fill_weight` = `max(declared quality_cost, ceil(validator static cost / 128))` (`COST_SCORE_PER_FILL` = 128, max `Low` quality-class score); under-declaring/omitting does not lower weight, over-declaring raises it. Strict policy's costliest shader (2,864 pts) counts 23×. Shipped materials measure: Paper 145 (2 fills, decl 2), Sci-Fi 196 & 96 (2 & 1, decl 3 & 4), Conversation Pit 131 (2, decl 2), Kintsugi 185 & 106 (2 & 1, decl 3 & 4), Vitrail 200 & 106 (2 & 1, decl 3 & 4).
- **Off-thread execution**: `ThemeModuleRunner` (`sandbox/runner.rs`, thread `seeddesk-theme-module`) runs 1 instance/output with independent memory and clock (`host_dt_ms` = that output's refresh interval). Frames draw newest finished decorations without waiting and request the next. Any instance trap quarantines the module across every display driven by that render daemon (1/GPU), dropping all instances and finished decorations so subsequent frames draw none of them, and waking every display (idle or not) via the renderer's frame wake. Without a broker frame wake, displays retain the stopped module's last decorations until damaged (RENDER_ENGINE.md §6).

**Structural separation from host UI and input:** the host interface emits only `Group`, `SdfBox`, `Image`, `MaterialPass`, and `Mesh3D`, delivers no input to the module, and runs `sanitize_decorations` (`sandbox/anti_spoof.rs`) every frame. It strips nodes below the sandbox id range, `GlyphRun`, `ControlAnchorNode`, `ExternalSurface`, `BackdropBlur`, nodes carrying `shown_text` or a control anchor, and nodes on undeclared layers, plus any `window_chrome_decoration`/`ambient_foreground` node whose world bounds touch a `HostProtectedZones` rect (and resulting empty groups). `HostProtectedZones::from_scene_tree` registers host `GlyphRun`s (with `ShownLine`) as host text, control anchors as control hit areas, and `ExternalSurface`s as client windows; the renderer (`frame_protected_zones` in `server.rs`) adds live surfaces—app windows and popups (including Mutator approval cards/dialogs) as client windows, panels and overlays as system overlays (`ProtectedZoneKind`); only wallpaper inlays below windows remain open. Zones re-check every frame so moved windows stay uncovered; `background` nodes stay behind host surfaces. For external Asset Repository themes, the render daemon pauses the module, suppresses all its decorations, custom materials, and library screen effects on any output showing a marked dialog, card, private field, or On-screen Keyboard, and withholds pointer input on every display while any is present; built-in themes keep running and reading the pointer on those non-exclusive surfaces ([RENDER_ENGINE.md](RENDER_ENGINE.md#8-what-the-render-engine-does-today)). Under `SandboxPlanePolicy::ExclusiveLock` (broker `ScenePlane::Exclusive`: lock screen, consent questions, portal picker), no module code runs and nothing draws. The administrator prompt stays on the modal plane so recordings continue: the desktop marks every display's curtain with `seeddesk_scene::AUTHENTICATION_CONTROL_ROLE`, so every theme (built-in and external alike) pauses its module, drops its decorations, bundle passes, screen effect, and particles, and loses pointer input. These checks enforce structural/geometric separation, not visual inspection; pixel-level imitation via `Image`, `SdfBox`, `Mesh3D`, or `MaterialPass` in unoccupied space or `background` cannot be prevented by geometry checks alone and relies on repository trust and review.

**Settings overrides on bundle materials:** High contrast and the render daemon's `screen_effects_off` strip all custom `MaterialPass` nodes and stop ping-pong simulations (`AccessibilityOverrides::strips_node`, `QualityBudget::apply_accessibility`). Reduce motion freezes material clocks at 0 and holds each simulation's current frame. With the Settings switch Screen effects off, the desktop omits bundle scene nodes. Modules follow separate rules: [What stops a theme's own program](#what-stops-a-themes-own-program).

**Atomic per-output staging in `RendererServer`:** `theme_bundle` prepares off-frame: `ThemeBundleLoader` validates the theme, reads/checks files, batch-compiles materials, verifies module origin against `WasmTrustContext`, instantiates the sandbox, and runs `evaluate_theme_readability` over declared palette pairs and legacy built-in effects with High contrast off and on (custom WGSL materials and WASM background layers are not rendered by that check in ordinary mode, and High contrast strips them; CRT resampling, living-background specks, arbitrary wallpapers, blurred windows, and third-party toolkits are also unmeasured), refusing per “Readability”. Any failure leaves the running desktop untouched. `AtomicThemeSwitcher` stages the bundle; `RendererServer` commits materials and textures atomically on each output's next presented frame (installs new and removes old, or rolls back leaving the previous bundle intact). Single-vblank atomicity applies only to `RendererServer`'s bundle materials and textures per output; displays with independent refresh phases, client windows, GTK CSS, cursors, and fonts update asynchronously.

See “What a theme cannot reach yet” for remaining bundle gaps.

### What stops a theme's own program

A theme's own program is its bundle's WebAssembly module. While its theme is active, the following controls apply:

- **Repository permissions:** installed and previewed packages start without access. Without `run_module` or ≥1 permitted layer, the render daemon drops the module before any code runs (`restrict_bundle` in `server.rs`). Revoking in Settings → Asset Repositories removes a running module on the next normal frame. External-repo modules also require the person's approval of their exact bytes ([the permissions](ASSET_REPOSITORY_THEMES.md#requesting-theme-permissions), [built-in effects](#built-in-effects)).
- **High contrast:** the sandbox skips `tick` and `on_event` (`preflight_guard` in `sandbox/mod.rs`), drawing nothing. Only its start function runs once per new instance, with emitted output discarded.

Other settings do **not** stop it:

- **Reduce motion and Ctrl+Alt+Shift+E** strip `MaterialPass` and `ambient_foreground` nodes (`sanitize_decorations`) and stop self-triggered redraws (`theme_module_draws`), but the module still runs on frames triggered elsewhere, draws its other nodes, and advances `host_time_ms`. `host_reduce_motion` and `host_screen_effects_off` notify it; `host_dt_ms` reads 0 under Reduce motion.
- **Settings switch Screen effects** never reaches it: the desktop omits its own effects and bundle scene nodes and Mutator plays no chat reactions, but `ActiveThemeHint` does not carry the switch, so neither render daemon nor module learns of it.

Thus the daemon flag `screen_effects_off` is **not** that Settings switch: it comes from broker `effects_disabled` (enabled only by Ctrl+Alt+Shift+E), and the daemon also sets it automatically for captures and outputs showing private input, where the module does not run ([RENDER_ENGINE.md](RENDER_ENGINE.md#8-what-the-render-engine-does-today)). While a dialog tip is visible, the renderer may keep the built-in wallpaper behind it, requiring a dedicated bottom layer with no inputs, no shared drawing nodes, and no custom passes; locks, host cards, high contrast, or the broker's effects cutoff prevent this. Always name `screen_effects_off` explicitly when referring to the flag.

**Maintainer policy:** SeedDesk's maintainer decided neither Reduce motion nor Screen effects stops a theme's program—its response is the theme's own choice, reacting only to Reduce motion and `screen_effects_off` (not the Settings switch). Never state that either stops or stills a theme's program; link here instead of repeating.

### What a theme cannot reach yet

- `make focused CMD='make style-gallery THEME=probe'` lists likely Original colour literals in `original-colours.txt` (moving them to family roles is code work). `scripts/theme_ratchet.py` checks remaining literal colours/radii against `config/theme-ratchet.json` (baselines only decrease), enforced by `make tree-check` before any gate job runs. Canvas boxes drawn directly with `fill_rounded` stay round under cut themes until moved to a skin.
- Verified Theme Bundle 2.0 files materialize beside the theme catalogue from the approved commit and are staged to `RendererServer` by the compositor when active. The render daemon checks [individual permissions](ASSET_REPOSITORY_THEMES.md#requesting-theme-permissions) before preparing the bundle: every program needs `run_module` and ≥1 permitted layer (without `draw_overlay`, only `background` is permitted); for `External` repos, the module must also match the SHA-256 recorded during review of its exact commit (`WasmTrustContext::ExternalRepository`); approving that commit grants no theme permissions.
- Mutator, applications, and the broker's fallback path draw through JSON themes with their own renderers; theme faces and sounds still resolve by name from SeedDesk's own registries (“Fonts”, “Sounds”) rather than bundle files.

## Built-in effects

Selecting a shipped theme activates its effects directly (no permission manifest, Settings prompt, repository watch, or saved decision). Set the display to the built-in background for reactive wallpapers; Reduced motion, high contrast, and disabling screen effects suppress desktop simulations, and protected surfaces always take precedence.

When adding a built-in effect using desktop geometry, pointer, or a program, wire just those inputs in `built_in_effects` in `src/compositor/applications/repository_listing.rs`. The broker takes identity from `SHIPPED`; desktop and renderer verify their embedded bytes before using those inputs (e.g., Vitrail uses its own sandboxed program, overlay, and pointer input without reading screen pixels). A gallery draft with different bytes cannot inherit those inputs.

For [repository packages](ASSET_REPOSITORY_THEMES.md#requesting-theme-permissions) only, the review button in Appearance opens the protected Asset Repositories page at the package's requests, where each permission can be granted and withdrawn separately; leave the protected page to see the effect.
## Skins

A skin draws one control kind from geometry, `State`, family-role `Look`, and theme through `Painter` (implemented by shell, app canvas, and Mutator; one variant serves all). Adapter paths and lowering: [APPEARANCE.md](APPEARANCE.md#skins).

### The catalogue

`Kind::ALL`/`Kind::variants` in `skin.rs` define the supported catalogue. Every kind has `standard`; additional variants:

| Kind | Surface | Other variants | Consumers |
| --- | --- | --- | --- |
| `button` | Push button | `bevelled`, `lotus`, `vitrail`, `woven` | shell/apps/Mutator |
| `field` | Text field | `bevelled`, `vitrail`, `woven` | shell/apps/Mutator |
| `check_box` | Selection box/tick | `vitrail` | shell/apps/Mutator |
| `switch` | On/off | `vitrail` | apps/Mutator |
| `slider` | Track/handle | `vitrail` | apps |
| `tab` | Tab | `bevelled`, `vitrail`, `woven` | shell/apps/Mutator |
| `scrollbar` | Track/thumb | `bevelled`, `vitrail` | shell/apps/Mutator |
| `progress` | Reading/held Enter | `segmented`, `vitrail` | shell/apps/Mutator |
| `menu_panel` | Menu plate | `bevelled`, `vitrail`, `woven` | shell/apps/Mutator |
| `menu_item` | Row/marker/separator | `vitrail` | shell/apps/Mutator |
| `dialog` | Dialog slab | `bevelled`, `vitrail` | shell/apps/Mutator |
| `tooltip` | Tooltip | `bevelled`, `vitrail` | shell/apps/Mutator |
| `card` | List/panel item | `bevelled`, `vitrail`, `woven` | shell/apps/Mutator |
| `title_bar` | Window chrome | `readout`, `tape`, `walnut`, `kintsugi`, `seigaiha`, `vitrail`, `woven` | shell/Mutator |
| `title_button` | Title-bar controls | `readout`, `kintsugi`, `vitrail` | shell/Mutator |
| `focus_border` | Window/keyboard ring | `brackets`, `vitrail` | shell |
| `bar`, `bar_button` | Desktop bar/its buttons | `vitrail`, `woven` | shell |
| `notification` | Notification card | `vitrail`, `woven` | shell |
| `popup` | Transient panel/notice | `vitrail`, `woven` | shell/apps/Mutator |
| `lock_field` | Passphrase field | `vitrail` | shell |
| `chat_bubble` | Conversation | `lotus`, `vitrail` | Mutator |
| `veil` | Dim past the active tool | `scanlines`, `frosted` | shell |
| `curtain` | Opaque lock/shutdown/authentication sheet | `grid`, `seigaiha`, `vitrail` | shell |
| `capture_outline` | Outline skin (live selections and recordings use Original) | `brackets`, `vitrail` | shell |

- **`woven`**: Stitched binding on title bars and short hems on ordinary controls/panels; stitches omitted in high contrast. Independent of the fabric simulation and its permissions.
- **`bevelled` & keyboard outlines**: Raised/sunken square faces using look bevel tones or `shared_bevel_light`/`shadow`/`depth`. Bevelled buttons inset the outline inside the bevel with a gap so keyboard focus stays visible. Non-Original themes widen a 1 px keyboard outline inwards to 2 px in high contrast or when focus/resting inks differ by <3:1 (shared app buttons, segmented rows, outlined fields, check boxes, switches). Standard radio rings gain 1 px, starting thinner at small sizes to keep the dot separate. Dividers stop short of outlines (including bevelled buttons' inset outline) for distinct joins. Bevelled fields keep the extra keyboard line while hover alone draws a fine rule; labels and hit bounds stay in place. For cut and mixed corners, the app canvas applies high contrast to outline and face separately before smoothing their shared edge.
- **`brackets` / `segmented` / `scanlines` / `grid` / `frosted`**: `brackets` draws four corners; `segmented` splits progress into blocks; `scanlines` dims every fourth row; `grid` rules curtains every 40 logical px in `curtain_rule` (lock text checked against rules and ground); `frosted` blurs behind shell veils via `elevation.shell.veil_blur`, keeping selected openings clear. High contrast uses plain veils/curtains (reads stripes/rules as edges). Curtain variants stay available to skin painters; protected surfaces always use built-in curtain and field skins.
- **Title-bar variants** (draw over standard plate, buttons, and line and under marks, on desktop window chrome only—Mutator strips stay standard—and render standard under high contrast):
  - `readout`: Lamp, window code, and 12-sample trace of the window's screen frame rate (tallest bar = that screen's refresh rate) beside buttons, reserving title width via `title_readout_width`. Uses the broker's 1/s `Frames` report with no wake-up of its own (desktop knows no per-window frame rate or processor time). A plain-strip line of light crosses once for 0.9 s when the window takes keyboard focus (requests frames only while crossing; omitted under Reduce motion). `readout` title button marks the hovered button with corner brackets.
  - `tape`: Masking tape strip with torn ends and fibres under the title.
  - `walnut`: Wood grain on walnut trim + focused warm glow in its outline colour.
  - `kintsugi`: Dark Urushi lacquer sheen, hammered gold-leaf foot seam with branching kintsugi ticks, focused warm golden glow, and crisp top/bottom gold hairlines on hovered `kintsugi` title buttons.
  - `seigaiha`: Concentric waves and a focus-colour sun receding to muted ink on inactive windows; use `title_art_width` for title/badge layout (bars <300 logical px return all space to the title). `seigaiha` curtain repeats waves in two opposite corners using only curtain and rule colours. Standard shapes under high contrast.
- **`vitrail`**: Spans 24 chrome/control/surface kinds—stained-glass jewel bands (sapphire, amethyst, emerald, ruby, amber from theme roles), warm gilded filigree hairlines, concave scooped title-button frames, faceted diamond switch knobs and slider thumbs, illuminated Mutator chat cartouches, leaded came dividers, and a continuous stained-glass perimeter frame crowned with circular Gothic corner rosette medallions and trefoil pearl finials; standard under high contrast.
- **`lotus`**: Curved top-left/bottom-right corners and pointed opposite corners on buttons and chat bubbles; standard shapes under high contrast.

### How a variant is chosen

`Kind::variant_for` chooses a supported theme variant, else `Look::house`, else `standard` (explicit `standard` overrides house). Unsupported or misspelled names fall through without error—check `Kind::variants`. Windows requesting bevelled house looks still follow a theme's explicit skin.

### When a skin variant is the right tool

Use data first (colors, corners, edges, shadows/glows, faces, icons, motion). Use variants for structure/silhouette data cannot express (e.g., brackets, segmented meters); share one variant name across kinds using the same idea.

### Writing a new variant

Survey `crates/seeddesk-appearance/src/appearance/skin` with `sibling_changes.py` before changing the shared module, then:

1. Add a documented `pub const` beside existing variant names in `skin.rs`.
2. Offer it after `standard` in each applicable `Kind::variants` list.
3. Add arms in `controls.rs`, `surfaces.rs`, `windows.rs`, or `covers.rs` (`bevelled.rs` models cross-kind variants). Draw only via `Painter` fill/shaped/stroke/text/image/icon/gradient/glow/backdrop/outline; call `part` for ground/state/edge/mark/label so high contrast works; multiply authored lengths by `painter.unit()`; use `Look`/theme colors, never literals; decorative variants draw standard under `high_contrast()`.
4. In `skin/tests.rs`, test distinct art and inspect ops through `Recording` (flagged deterministic tests—require Flake Gate before acceptance).
5. Name it in `skins` and inspect all consumers in the gallery.

Prefer cheap square fills. Non-plain boxes use broker GPU boxes when possible, else cached CPU art (app canvases measure pixelwise; Mutator has a shape pipeline). Backdrop is real blur only where the shell sees behind it; other painters tint. Every curtain must first draw a complete opaque sheet.

## Readability

`theme/readability.rs`/`readability_tests.rs` check families' `PAIRS`, `STATUS`, and `DISTINCT`. Runtime presentation and reference rules: [APPEARANCE.md](APPEARANCE.md#readability-over-every-theme).

| Need | Floor | Scope |
| --- | --- | --- |
| text | 4.5:1 | Every ground carrying body text |
| display | 3:1 | Large readings |
| mark | 3:1 | Focus/necessary marks; field/check-box resting edges locate controls, decorative panel/menu/card/dialog/button outlines do not |
| selection | 1.5:1 | Fill against ground, or a declared second cue at 3:1; text retains its own floor |
| inactive | Exempt | Disabled controls only; hints/readings/anything readable or choosable remain quiet text at 4.5:1 |

- **Separation & grounds**: Status colors stay ≥20 CIELAB apart from each other and family accent; same for each declared color-only distinguishing set. Every text-named role must appear on a ground; translucent grounds include their backing. An RGB sample grid checks chosen accents for themes following them; themes keeping their own accent must stay unchanged by personal colors.
- **Cued selections**: `Pair::cued` may meet its floor via a second cue ≥3:1 from ground when fill contrast would defeat readable muted text (e.g., selected-text/search underlines, chosen-tab accents). The cue on the fill is its own mark pair; uncued fills must reach 1.5:1.
- **High contrast & effects**: High-contrast measurements match scheme polarity and presentation—glyphs as text (`Shown::Glyph`), cuts in signs as area vs edge (`Shown::Cut`), pointer unchanged (`Shown::Kept`). Effects measure every pair/cue at its worst moving/still point (lower ratio counts); high contrast removes effects.
- **Rendered pixel check**: While the appearance checker calculates drawn colors, `seeddesk_render::evaluate_theme_readability` (`crates/seeddesk-render/src/theme_readability.rs`) enforces the same pairs, needs, presentations, probe points, and moments by rendering swatches via `SceneRenderer` and measuring pixel WCAG 2.1 contrast—each ground over what lies under it, through the theme's own screen-effect passes, and on the darkest/lightest grounds its living background renders—setting High contrast as asked and restoring renderer overrides afterwards (`evaluate_theme_with_effects` checks through another effect/background). `every_shipped_theme_renders_every_pair_readable_with_high_contrast_off_and_on` measures every shipped theme on CPU tier (no GPU needed). Preparing a bundled theme renders both high-contrast off and on reports before staging: a high-contrast shortfall refuses any theme; an ordinary shortfall refuses only SeedDesk's own themes (`ThemeReadabilityReport::reads`).
- **Chains & zero-excuse policy**: Chained pairs multiply needs when the middle role's luminance lies between ground and ink; the checker reports ends/ratios/solvability beside a shortfall—split an impossible role or reverse polarity, never restore an unsolvable chain. Every theme must have zero high-contrast shortfalls; every shipped theme must also have zero ordinary shortfalls and keep status/declared color sets apart. No excused pairs: fix colors, never narrow declarations, lower needs, or omit roles. Failure names theme, role paths, actual/required ratio, and high contrast when applicable. New roles get values in every shipped theme in the same change; text/mark/selection roles declare every ground they use.

## What every theme is held to

Themes declare no skipped accessibility rules; SeedDesk promises nothing about another theme's ordinary contrast, color separation, or flashing (unverifiable across all animations; no operating system guarantees them for third-party themes). What holds for every theme (shipped or asset repository):

- `repository::validate_theme` (installation, `seeddesk-theme-check`, gate theme checks) refuses unmeasurable pairs and every high-contrast shortfall at every daylight step (`readability::high_contrast_problems`), not ordinary contrast or close status/set colors.
- Fixed, silent library bounds: flash halves ≥170 ms, multi-pulse reaction pulses ≥340 ms, particle tumbling ≤1.5/s, screen-effect layers ≤3 changes/s (limits flashing without claiming a complete WCAG 2.3.1 guarantee).
- High contrast, Reduce motion, Screen effects off, and Ctrl+Alt+Shift+E override every theme; of these settings, only High contrast stops a theme's own program ([What stops it](#what-stops-a-themes-own-program)). Settings applies a theme without asking first.
- Bundles stay within validated limits (“Theme Bundles 2.0”); materials pass `ShaderPolicy::theme_material()`; WebAssembly modules load only under their origin rules. Structural checks keep the module off `ScenePlane::Exclusive` (lock screen or another exclusive surface), never show its drawing over a credential prompt, deliver no input to it, disallow `GlyphRun`, `ControlAnchorNode`, `ExternalSurface`, `BackdropBlur`, `shown_text`, and control anchors, and strip `window_chrome_decoration`/`ambient_foreground` nodes intersecting `HostProtectedZones` (host text, controls, client windows/Mutator cards/dialogs, system overlays). Geometry checks alone do not prevent pixel-level visual imitation via `Image`, `SdfBox`, `Mesh3D`, or `MaterialPass` in unoccupied space or on the `background` layer; that boundary relies on repository trust and review.

The ordinary-contrast and distinct-color floor tests SeedDesk's own shipped themes only. App own-color tests measure shipped themes with high contrast off and on, and asset-repository candidate themes only with it on.

## Fonts

`Face` in `theme/typography.rs` is a closed registry (`crates/seeddesk-text/fonts/`):

| Name | Kind/character |
| --- | --- |
| `original` | Surface's own face, either kind |
| `dejavu-sans`, `dejavu-serif` | Proportional neutral sans/book serif |
| `dejavu-sans-mono`, `dejavu-sans-mono-bold` | Monospace code |
| `orbitron` | Proportional wide square display, Latin only |
| `space-grotesk` | Proportional technical grotesque |
| `cabin` | Proportional humanist sans |
| `jetbrains-mono` | Monospace code |

- **Fallback & emoji**: Missing graphemes fall through the surface face and shared international catalogue (`seeddesk-ui::text_layout::fonts`: Noto Sans CJK SC, Devanagari, Math, Noto Color Emoji; exact files/licenses/hashes in the font README; coverage stops there). Unicode emoji presentation (`text_layout::presented_as_emoji`) picks the colour face ahead of a text face's plain outline; `text_layout::color` paints COLR layers into premultiplied RGBA (`GlyphMask::color`, alpha in `mask`), drawn untinted by every shared painter so text colour and high contrast never recolour emoji. SeedTerm's grid keeps its own Unifont symbols.
- **CJK & usage**: CJK defaults to Simplified Chinese forms; a text's declared language, kana/Hangul in it, or the person's **Chinese characters** choice selects another region ([TIME_REGION.md](TIME_REGION.md)). Interface language chooses neither paragraph direction nor CJK forms. Reserve display faces (e.g., Orbitron) for headings/numerals rather than small body text.
- **Testing & detail ladder**: Every bundled proportional face is tested in heavy shell scenes under every shipped theme. The scene-detail ladder drops moving windows' glow/chrome effect, then moving surfaces' detail, before standing text (see APPEARANCE's theme section).
- **Adding a face** (only if no bundled face fits—every program setting that kind of text embeds its bytes):
  1. Add the unmodified upstream file and `LICENSE-<Face>.txt`; record source, commit/version, and SHA-256 in the font README. Adapters use variable default instances without exposed axes; choose static Regular if the variable default is another weight.
  2. Declare exact file/license in root `third-party-licenses.json`. SIL OFL 1.1 under `fonts` is permitted by `allowed_font_licenses` (approved by SeedDesk's maintainer); other font licenses require explicit approval—prefer an allowed face. Read the dependency guide before licensing work.
  3. Map each new file in `fonts/tjm.json` (`Cabin.ttf` as model), including `py-apps-catalog` notice/license checks. Notices are read on demand; generated inventories are not committed.
  4. Add the `Face` variant/name, `BUNDLED`, `DRAWN`, appropriate bytes, `is_monospace`, fontconfig `font_name`, and licensed `installed_files` in `crates/seeddesk-appearance/src/appearance/theme/typography.rs`, plus bytes and license beside `Cabin` in `crates/seeddesk-text/src/text_layout/fonts.rs` (`Cabin` models every entry). Caches size from `DRAWN`.
- **Host installation**: Desktop installs theme fonts for other programs under `~/.local/share/fonts/SeedDesk-<digest>/` (publication/cleanup: [APPEARANCE.md](APPEARANCE.md#the-themes-faces-for-other-programs)).

## The broker's GPU primitives and what they cost

`DesktopAppearance.gpu_scene` supports per-corner shaped boxes, gradients, inside borders, shadows/glows, blur/tint, window opacity/scale/translation, and full-screen effects ([HOT_RELOAD.md](HOT_RELOAD.md#gpu-scene-primitives-desktop-api-81), [APPEARANCE.md](APPEARANCE.md#generic-gpu-drawing)). Builders/references live in `crates/seeddesk-core/src/scene_primitives/`; skin painters lower operations. Plain boxes retain the solid path (Original gains no GPU boxes).

- **Limits**: ≤1,024 boxes, 32 backdrop regions, 1,024 transforms; boxes ≤16,384 logical px/side; corners/borders ≤half shortest side; blur/offset ≤128 logical px; 32,768 scene elements/display. Invalid declarations preserve the standing one.
- **Clipping**: Interleaved boxes clip to ≤16 disjoint pieces/display. Excessive/overlapping clips, `ClippedSkinScope`, and compositions lacking lower art use cached CPU art (glows/shadows there can consume many scene elements).
- **Window effects (API 157)**: ≤4 programs redraw whole windows during transitions (art is nonopaque meanwhile).
- **Particles (API 161)**: ≤32 emitters, ≤1,024 live particles/scene, ≤256/emitter. Each live particle draws one small quad every refresh while any lives, damaging only previous/current rects; nothing is drawn or owed once the last dies. `shell.themed-scenes` draws each theme's `particles-every-event` (all events sustained) beside `desk-still`; individual events start finite emitters damaging only their rects. Hardware cost is unmeasured.
- **Backdrop blur**: One placed frosted backdrop per display/composition (adjacent alike pieces join); additional/over-budget blur becomes tint, high contrast plain dim. Outside compositions, blur requires no lower shell-art overlap. Changed background behind blur requires composition + two blur passes; otherwise broker caches finished blur (reused on foreground hover/pointer/clip changes), counted by `backdrop_blurs`/`backdrop_blurs_kept`. Hardware cost is unmeasured; changing programs behind a frosted veil can leave software-rendered sessions at a few frames/s—explain this when showing the person (still galleries cannot show it).
- **Bent windows/runs**: Mesh targeting 12-physical-px cells, capped at 64 cells/side (~8,000 triangles/surface full-screen), redrawn whole each frame its bend moves, lattice interpolated on CPU. Settled wobbles/switches need no animation wakeups. Opt-in workload `compositor::headless::bend_tests::render_bent_windows` prints `BEND_RENDER` frame timings for a large window standing, moved, and bent.
- **Heavy-theme measurement**:
  ```sh
  make focused CMD='SEEDDESK_SHELL_THEMES=original,<name> python3 scripts/performance.py run --select shell.themed-scenes --scales 1 2 --samples 3 --timeout 600 --build-timeout 1800 --exploratory --output .artifacts/themed-shell/report.json'
  python3 performance/themed_shell.py summarize .artifacts/themed-shell/report.json
  ```
  Selectors: shipped themes, diagnostic `heavy`, gallery `effect-*`. Compare requested/emitted art and fallbacks; lost detail requires softening the theme rather than accepting downgrade. Pool job sandboxes do not mount the broker's host contention record, so `--exploratory` keeps exit 0 for detail/budget checks and chained commands with `comparable: false`. Timings from busy software rendering are exploratory, not hardware latency.
- **Full-screen effect**: Library generates GLSL ES 1.00 `seeddesk_effect(vec2 uv, vec4 composed)` (≤64 KiB, time/output/pointer uniforms, 16 parameters); themes never write source. Broker applies it only to ordinary display output, drops it after 3 consecutive overruns, and supports the session shortcut. Only time/pointer-dependent source redraws every idle refresh; library effects never read pointer. “Effect” describes consent/privacy/reduced-motion behavior.

## Third-party programs

State toolkit limits plainly; details and upstream references: [APPEARANCE.md](APPEARANCE.md#third-party-applications).

- Private portals publish live scheme/accent and Reduce motion.
- Non-Original themes give plain GTK 3/4 generated Adwaita-based colors, shape/focus roles, and fonts (cut corners become square; skins cannot be CSS).
- Theme fonts install for fontconfig; generated Xcursor follows the pointer.
- Other toolkits choose which published settings to consume; never assume the full palette, shapes, or skins.

## Apps in asset repositories

Shared app controls already consume widgets roles/skins. Preserve app-local Original literals and map non-Original looks to meaningful shared roles:

- Use `seeddesk_app_commons::theme::own_role(original, |theme| …)` for colors and `own` for other values (Original must draw the literal exactly).
- App tests call actual `role_` functions inside `own_colours::assert_readable`, declaring every own color on every ground (including shared rest/hover/held/chosen states) across every shipped theme, effects at worst, and `original-mapped`. New themes join automatically; asset-repository candidate themes are measured with high contrast on only.
- Theme mappings name `@app-tests-of-seeddesk-app-commons`. Find own-color tests via `rg own_colours` in configured read-only clones; diagnose via `make focused CMD='make job ID=tests-app-<id> ONLY=<full-test-path>'` (`make gate-info` names pending jobs). Failure only under the new theme is a palette defect; `original-mapped` failure is an app mapping defect.
- Hints use readable muted text, never disabled. Text on a face uses declared text for that face, never edge/status-mark color. Warning words use `shared_locked`, declared on lists/panels. Content keeps its colors; adjust only for theme grounds/effects via `own`/scheme while preserving Original literals.
- `check-app-<id>` checks own literal colors/radii against recorded `theme-ratchet.json` (baselines only decrease).
- Before app edits, read [ASSET_REPOSITORIES.md](ASSET_REPOSITORIES.md), open its worktree, and read its `AGENTS.md` completely. Gate with SeedDesk work; SeedDesk files never name configured repositories.
- Gallery fixtures open fixed-data main windows in `style_gallery::profiles` and `keep` as `main-<profile>` (`TestWindow`: keep `repaint()`). Host-named repos appear in the `repositories` area, two apps in review pictures; `repositories/notes.txt` lists omissions. For missing pictures, inspect own-role mappings and disclose the rendering gap.

## Seeing the result

Full gallery writes `.artifacts/style-gallery/<name>/`:

| Area | Pictures |
| --- | --- |
| `shell` | Desktop chrome, menus, notifications, lock, prompts/capture, interaction states |
| `widgets` | Shared controls in each state, printing, forms |
| `apps` | Built-in main windows |
| `mutator` | Conversation, lists, cards/dialogs, other UI |
| `repositories` | Opted-in repository apps |

Profiles: 75%, 100%, 130% text and 100% high contrast. Use area contact sheets/text indexes to scan states, but judge readable detail on `review-desktop.png`/`review-apps.png` and individual frames, not thumbnails (`review.txt` names crop sources). Full galleries include contact sheets; review-only does not. Draft/area/app options and capture retention are in the recipe. Failed SeedDesk fixtures leave partial pictures, still render other areas, write `failed.txt`, and exit nonzero; repository omissions and fixture failures have separate notes. `AGAINST` writes comparisons/differences and side-by-side review pictures for Original only. Fixture details: [TESTING.md](TESTING.md), “Style gallery without a display”.

Inspect: fit at 130%, visible marks/focus, distinguishable selection, probe leftovers, clipped glows, readable high contrast.

## Showing the person

Read the Mutator guide's picture section, then send full-size review pictures (one call each):

```sh
$SEEDDESK_MUTATOR_SEND_PICTURE_CLIENT --seeddesk-mutator-send-picture .artifacts/style-gallery/<name>/review-desktop.png
$SEEDDESK_MUTATOR_SEND_PICTURE_CLIENT --seeddesk-mutator-send-picture .artifacts/style-gallery/<name>/review-apps.png
```

Add full-size detail shots changed beyond those tiles and high-contrast pictures for light themes; explain any missing tiles. State references/design choices, blur/moving-effect costs, and meaningful choices with your recommendation. Explain that only shell review pictures include the screen effect (Accessibility can remove it); other pictures show programs before broker composition.

## Handing it over

Run `make fmt`, commit, required Flake Gate for flagged tests, then final clean-commit `make check`. Theme mappings select shared tests, surface builds, and gallery checks. Read the actual offer—never infer it from file paths.

- Theme changes outside the stable closure can offer **Build preview**, then **Try this version**.
- Broker/protocol changes offer **Merge untested** and need **Restart SeedDesk** after landing.
- A desktop handshake mismatch disables Try with its reason: restart to preview, or hold **Shift** for **Merge untested**.
- Coordinator children follow their assigned gate mode and return work with `report_to_coordinator`; the coordinator earns the offer.

A Settings window opened after Try lists the new theme; the person selects and Applies it, pushing published roles to running programs including Mutator. New skins require builds carrying them (older running programs fall back to supported/house/standard). App previews affect future launches, not running instances. After landing, it remains a normal theme choice and Original remains available.

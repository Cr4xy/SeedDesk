# Theming SeedDesk: the redesign guide

Follow this guide for a requested new look (brief, theme data, optional code, review, handover). [APPEARANCE.md](APPEARANCE.md) is the runtime reference; read its linked section when a step names it.

Checkout-relative paths: theme module `crates/seeddesk-appearance/src/appearance/theme.rs` and `theme/`; skins `appearance/skin.rs` and `skin/`.

## What SeedDesk's maintainer decided

Standing decisions in [DESIGN_PHILOSOPHY.md](DESIGN_PHILOSOPHY.md), “Appearance and themes” — do not reopen in a redesign:

- **Theme is data, skin is code.** Add a built-in or Asset Repository theme; a silhouette its tokens cannot express is one of its own `skin_recipes`, and the standard skin every theme shares changes only in code. Settings chooses themes without a gate; the previous look stays available.
- **Original stays default and unchanged.** Do not edit Original or another shipped theme unless the person requested that change.
- **Light or dark, readable either way.** Shipped themes are checked against WCAG 2.1 contrast floors (`4.5:1` body text, `3:1` display text and required marks, `1.5:1` or cued selection) over declared palette pairs on SeedDesk-drawn surfaces, through the bundle's `screen_post` materials and on its `living_background` grounds, with high contrast off and on. Every theme (shipped or asset repository) must pass those declared floors with high contrast on. Scope: declared contrast only, not full WCAG 2 AA conformance (non-contrast criteria like 200% text resize are outside theme checking). Unmeasured: the bundle's other WGSL materials and its WASM module's drawing in ordinary mode (High contrast strips them), living-background specks, arbitrary wallpapers, blurred windows, and third-party toolkits.
- **The person's settings win.** Themes declare no skipped accessibility rules; Apply asks nothing first. High contrast, Reduce motion, Screen effects off, and `Ctrl+Alt+Shift+E` override every theme. Of these, only High contrast stops a theme's own program ([What stops it](#what-stops-a-themes-own-program)).
- **Broker supplies drawing mechanisms** (shaped boxes, gradients, borders, shadows/glows, blur, window presentation). Policy remains in the replaceable generation.
- **Asset repositories included.** Every app retains compiled-in Original.
- **SIL OFL 1.1 fonts** in a `fonts` directory need no license exception; other material follows ordinary license policy.

## The recipe

**Asset Repository theme:** Open that repository's worktree first. Package the same JSON in a top-level directory with `seeddesk-asset.toml` (`schema = 1`, `kind = "theme"`, `file = "theme.json"`), validation jobs, and `tjm.json`. JSON `name` is local; installed choices are repository-qualified. No application rebuild is needed. Faces, skin recipes, sounds, window effects, and Theme Bundle 2.0 files, materials and modules work as data; new library painters remain SeedDesk work. Follow [ASSET_REPOSITORY_THEMES.md](ASSET_REPOSITORY_THEMES.md) for gating/install previews; check [individual permission requests](ASSET_REPOSITORY_THEMES.md#requesting-theme-permissions) and installation/preview limits before declaring an effect. Same brief, checks, and gallery review apply.

**Built-in theme:**

1. **Write the brief before editing:** mood (3–5 words), 2–3 recognizable references; dark/light scheme; owned or personal accent; interface, heading, display, and code faces; corner/edge language; shadows/glows/blur; motion and sounds; screen effects (bundle `screen_post` materials); silhouettes requiring skin recipes. Decide screen effects before colors: a shipped theme's declared pairs need contrast headroom to clear WCAG 2.1 contrast floors through them. Make routine choices yourself; escalate only real unresolved decisions with a recommendation. Name chosen references when showing the result.
2. **Open worktree and survey:** Open SeedDesk via `open_worktree`, read `AGENTS.md` completely, and survey `crates/seeddesk-appearance/themes` and `crates/seeddesk-appearance/src/appearance` with `python3 scripts/sibling_changes.py`. Build on existing work.
3. **Copy a same-scheme starter** in `crates/seeddesk-appearance/themes/` (`original.json` for dark, `paper/theme.json` for light) to `<name>.json` (or `<name>/theme.json` for a bundled package with `materials/` and `assets/`). Copying a packaged theme like `paper` requires copying its package directory (`themes/paper/` with `materials/` and `assets/`), or dropping `"bundle"` if authoring a flat `<name>.json`. Set name, label, scheme, and accent policy. Names: start with a letter, lowercase letters/digits/dashes, ≤64 bytes; `probe` is reserved for the style gallery. The file ships by being there: the crate's `build.rs` lists `themes/<name>.json` and packages `themes/<name>/theme.json` (not both for one name) into `SHIPPED` (Original first, others by name) and auto-discovers regular sidecar files inside packaged directories into `SHIPPED_BUNDLE_FILES` / `shipped_bundle_files`, so no Rust changes. It refuses symbolic links and invalid names and skips dot-prefixed entries and `tjm.json`.

   Add a `tjm.json` mapping in `themes/tjm.json` (or inside `themes/<name>/tjm.json` and any sidecar subdirectories, matching `paper/theme.json` and its sidecars).
4. **Write the palette first.** Pick grounds, raised/sunken surfaces, edges, body/muted text, accent/on-accent, and status colors. Derive roles by meaning with a small workspace script, then tune from pictures. Always use the checker's measurements, never a separate contrast/effect model:

   ```sh
   make focused CMD='SEEDDESK_APP_FRAME_DIR=.artifacts/readability ./scripts/cargo.sh test -p seeddesk-appearance --lib -- --ignored --exact appearance::theme::readability_tests::write_pairs'
   ```

   Reads JSON directly in `crates/seeddesk-appearance/themes/` (registered or not) and `.artifacts/theme-drafts/`; writes `<stem>.pairs.json` or `<stem>.draft.pairs.json` to `.artifacts/readability/` (invalid files get `error`). Reports include pair paths (`ink`, `ground`, `under`), need, required/actual ratios, high-contrast presentation, `reads`/`reads_with_high_contrast`, cues/chains, and too-close status/color sets, using resolved accents. Rerun after each palette pass.

   Preserve luminance when recoloring to retain opaque WCAG ratios (reduce saturation if the hue cannot reach it); High contrast uses its own brightness measure and still needs checking. Keep status colors distinct from accent and each other, preserving semantic hue families (go/merge green, untested amber, stop/conflict red). Follow lists identify accent-bearing roles. Readable hints use quiet text, never disabled colors.

   Plan ~7:1 body text under a shading `screen_post` material and ~1.5× floor for other pairs; visible color fringes need near-white on near-black. The report measures colours as written; what the theme's screen materials take away is measured by rendering them (“Readability”). Check chains (e.g., a 3:1 mark carrying 4.5:1 text can require 13.5:1 end-to-end); if no middle color works, reverse polarity or split the role in code—never weaken a declared pair. Full rules in “Readability” below.
5. **Set remaining tokens:** faces, necessary size changes, shape, elevation, icons, motion, sounds, bundle materials. Leave spacing unless deliberately changing density. Original's shell radii are zero; round/cut shell corners require nonzero small/medium/large radii too.
6. **Write skin recipes only where tokens fall short.** Give `skin_recipes` only to the control kinds whose silhouette the tokens cannot express (“Skins”).
7. **Run and repair readability checks.** Shipped theme tests also require every theme besides Original to give notifications a personality, react to each desktop and Mutator event, declare ≥1 particle emitter, and provide both background and typing sounds (the latter two stay off until enabled by the person).

   ```sh
   make focused CMD='./scripts/cargo.sh test -p seeddesk-appearance --lib -- appearance::theme'
   make focused CMD='SEEDDESK_APP_FRAME_DIR=.artifacts/readability ./scripts/cargo.sh test -p seeddesk-appearance --lib -- --ignored --exact appearance::theme::readability_tests::write_shortfalls'
   ```

   The first checks format, faces/sounds/icons/motion/effects, high contrast, distinct colors, and chosen accents. The second writes `.artifacts/readability/shortfalls.txt` for shipped themes (including chains and too-close sets, excluding the accent walk). Fix followed rules in colors, never with pair exceptions. Then run repository apps' own-color tests (“Apps in asset repositories”).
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
12. **Apply:** The person chooses the theme in Settings > Appearance > Themes and presses **Apply** (under Try or after landing). Choosing Original restores the old look without a gate.

## The theme file

A built-in theme is one JSON file (`themes/<name>.json`, or `themes/<name>/theme.json` for a package) and its mapping. The build discovers it, and Settings lists Original first, then the others by name. Every field below is required except `skin_recipes`, `layout`, `daylight`, `scenes`, `reactions`, `particles`, and `bundle`.

| Field | Meaning |
| --- | --- |
| `schema` | `1` (`FILE_SCHEMA`) |
| `name` | Lowercase letters/digits/dashes, starts with a letter, ≤64 bytes, matches its file's or package directory's name |
| `label` | Nonempty choice label |
| `scheme` | `dark` or `light` |
| `keeps_own_accent` | Ignore personal accent here while retaining it for other themes |
| `accent` | `accent`, `focus`, `selection`, `active_control`, `pressed_control`, `on_accent` (color or `null`) |
| `palette` | Colors by `shell`/`widgets`/`forms`/`settings`/`mutator` family |
| `typography` | Faces and family text sizes |
| `shape` | `corners`, `cut_percent`, family radii/edges |
| `spacing` | Family distances |
| `elevation` | Family shadows |
| `layout` | Optional arrangement of title bars and the bar's sections (“Layout”) |
| `skin_recipes` | Optional control kind → declarative `SkinRecipe` (omitted when empty; “Skins”) |
| `sounds` | 11 required events + optional window, ambient, typing sounds |
| `icons` | Icon-set/pointer style |
| `motion` | 12 required transition slots + optional transitions |
| `daylight` | Optional dawn/dusk/night palette variants (“Daylight”) |
| `scenes` | Optional unlock, lock, session-end, and resume scenes (“Scenes”) |
| `reactions` | Optional notification personality and event reactions (“Reactions”) |
| `particles` | Optional emitters by desktop event (“Particles”) |
| `bundle` | Optional Theme Bundle 2.0: files, WGSL materials, one WebAssembly module (“Theme Bundles 2.0”) |

**Validation & units:** `Theme::parse` refuses missing required fields (except the few roles named below), unknown fields/roles, other schemas, invalid names/labels, unbundled/wrong-kind faces, out-of-bounds sounds/icons/motion/cut depth, and invalid window effects, recipes or bundles. A file still naming a field older SeedDesk builds read (`skins`, `effect`, `living_background`, a reactive background, `kinegram`, `reactions.mechanism`, `icons.pointer.shapes`, a reaction's `act` or `style`, a scene's `name`, `motion.window_drag`/`window_fabric`/`window_concertina`, a transition's `deform` or `motion.*.effect`) is refused as unknown; `seeddesk-theme-convert` upgrades it (“Upgrading external legacy themes”). Shipped-theme tests also enforce registered names, every readability rule, and every high-contrast pair; `repository::validate_theme` refuses any theme with a high-contrast shortfall. Colors are straight `#rrggbb`/`#rrggbbaa`; lengths are logical px scaled with `appearance::metric`/`text_pixels`.

**Roles a file may leave out:** Theme files written before Task Manager's `app_task_manager_graph_fill`, `app_task_manager_graph_line`, `app_task_manager_network_receive`, and `app_task_manager_network_send` existed still load: `widgets::read_palette` fills each missing one with bright or deep colours, whichever read better on that theme's own graph and window grounds. Shipped themes write all four. A role added where existing repository themes would otherwise stop loading follows the same pattern; a fixed default suits only roles no ground depends on.

**Positive denominators:** `spacing.shell.start_row_height`, `typography.shell.detail.line_height`, and `spacing.widgets.shared_row_height` must be strictly `> 0`. Source, installed/preview catalogue, and published-theme admission report the exact field and offending value. Positive values stay unchanged; zero gaps, borders, and padding remain allowed.

**Protected controls:** SeedDesk draws these in embedded Original style using identical built-in metrics for drawing and input—no preview, personal accent, or published theme named `original` can supply them ([protected controls](APPEARANCE.md#the-theme-and-how-a-color-is-decided)):
- Lock screen, on-screen keyboard, shutdown questions and progress, administrator prompt, display confirmation, media warning.
- Portal questions (including printing, colours, wallpaper), camera and background access, launcher and shortcut decisions, sharing and keyboard capture controls, Take Over window picker.
- Warnings window, camera details, camera and microphone notices, power warnings (protected both on screen and in screenshots).
- Snipping tool and recording controls (including camera and both audio choices).
- Veil, focus ring, held-grant progress, selection cursor, and outline of a selected or recorded source; a theme cannot replace a live recording frame with corners or blur a selection while the toolbar is out of sight.

**Bar protection:** The rest of the bar can follow a theme, while SeedDesk draws its warning badge, recording readout, active or uncertain microphone indicator, their captions, and notices for the microphone key, dictation, and waiting questions. Minimums at normal text size: bar height ≥34 logical px, tray item width ≥28 logical px; side bars also keep ≥28 logical px across for the marks. A quiet microphone button keeps the theme's appearance. Passive warning badges and microphone indicators can stay visible all session: built-in backgrounds (like Tidepool) may still react to ordinary window bounds under them and their captions (opening the warnings window or showing a private field stops that; no exception for repository themes or pointer input), and a library wallpaper can remain under a protected notice without running the theme's simulation or drawing over it. Wherever a theme's bar layout puts the active or uncertain microphone indicator outside its display or under SeedDesk's camera, sharing, or power plate, SeedDesk also shows the "Microphone in use" plate.

**Curtain & size bounds:** `palette.shell.curtain` must be opaque at every step `daylight_steps()` yields (`Theme::validate` refuses otherwise with `shell.curtain must be opaque (at <step>)`; `curtain_rgba` draws it opaque regardless). Every typography size role (each `TextStyle` `size` and named family size via `Typography::sizes`) must be finite and within 8–96 logical px (`Typography::SIZES`; shipped themes use 9–72). Catalogue admission checks both per theme; themes must still choose readable sizes and contrast inside these bounds.

**Scheme, lock scrim, accents & publishing:** `scheme` drives portal 1/2, generated GTK base, high-contrast polarity, and accent derivation. Keep `palette.shell.lock_scrim` translucent dark/light matching the palette's lock text over arbitrary pictures (live lock screen always draws Original's scrim and text together). With `keeps_own_accent: false`, null accents keep per-family colors until a personal color is chosen, set accent roles apply to families' `follow` lists, and a personal color replaces them with readable derived shades; `true` keeps the theme's accents (for color-tied identity). Per-family accents may differ (Paper keeps its own colors with null top-level accents); the checker measures the resolved result ([APPEARANCE.md](APPEARANCE.md#the-theme-and-how-a-color-is-decided)). The generation publishes resolved `~/.config/seeddesk/appearance/theme.json`; readers overlay known roles on local themes/Original (so older apps draw new data), unavailable choices draw Original, and a recipe a reader cannot read leaves that control to the standard skin.

## Parts and tokens

Use `paper/theme.json` as a worked example beside each section; role definitions and exact inventories live in `theme/`.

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

`elevation.shell` has `panel`, `menu`, `popup`, `window`, and `veil_blur`. Window glow excludes its own content and higher windows. `veil_blur` is the blur a `veil` recipe's `base` takes through `look_blur` (as Vitrail's does; zero draws plain dim). `widgets` holds scrim/popover/menu-shadow values (`WidgetElevation` documents units). Forms/settings/Mutator are `{}`. See the GPU-cost section before heavy use.

### Layout

Optional `layout` (`theme/layout.rs`) rearranges the shell and removes nothing: every window button and every bar section is listed exactly once, or the theme is refused.

```json
"layout": {
  "title_bar": { "buttons_side": "left", "button_order": ["close", "minimise", "maximise"],
                 "title_align": "center", "art_side": "opposite" },
  "bar": { "section_order": ["status", "windows", "launcher"] }
}
```

| Field | Values (Original's first) |
| --- | --- |
| `title_bar.buttons_side` | `right`, `left` |
| `title_bar.button_order` | Left to right: `minimise`, `maximise`, `close` |
| `title_bar.title_align` | `left`, `center` (over the middle of the whole bar where the name fits there, else as near as it fits), `right` |
| `title_bar.art_side` | Where a title bar's art keeps its room: `buttons` (beside them) or `opposite` |
| `bar.section_order` | From the bar's left end or top: `launcher` (Menu and desktop switcher), `windows`, `status` (recording, tray, system status, frame rate, clock) |

The order holds on all four screen edges, and each section keeps its own length and inner arrangement. Drawing, hit-testing and anchored panels use the same moved rectangles. Parts left out are Original's; Original itself may not carry a `layout`, and surfaces under `TrustedSurface` keep Original's arrangement. An app reading a published theme takes a layout whole or, when any part is unreadable, uses Original's.

### Icons

`icons` sets stroke 0.25–3, corners `drawn`/`round`/`square`/`cut`, fill `solid`/`outline`, and Settings `page_pictures` (`artwork`/`marks`). `pointer` has outline 0–4, an optional `pack` (below; the standard pointer without one), and colors `palette.shell.pointer_fill`/`pointer_outline`; generated Xcursor follows it ([APPEARANCE.md](APPEARANCE.md#the-icon-set) for defaults/fallbacks).

`pointer` also accepts three optional decoration objects, written only when drawn (Original has none; decoration colors carry no meaning so have no readability pairs; unknown styles parse and draw nothing):

| Key | Fields and bounds | Styles |
| --- | --- | --- |
| `click` | `style`, `colour`, `radius` (radius × widest start/easing share ≤64 logical px), `width` 0.5–12, `start` 0.05–2 of radius (>1 closes in), `spread` transition ≤1,000 ms | `ring`, `drop` (ink pool and splashes), `bloom` (radial glow), `target` (rings and ticks), `prism` (faceted diamond starburst and shards) |
| `trail` | `style`, `colour`, `width` 0.5–16, `fade_ms` 40–800 | `ink`, `streak` (bright core), `sparkles`, `prism` (diamond crystal motes) |
| `reticle` | `style`, `colour`, `arm` 2–32, `width` 0.5–6, `gap` 0–16, `snap` transition ≤400 ms or null | `brackets` (around shell control under pointer), `prism` (bevelled Gothic clasps with diamond pips) |

```json
"pointer": { "outline": 1.25,
  "click": { "style": "target", "colour": "#00d0f1e0", "radius": 22,
             "width": 1.5, "start": 1.9,
             "spread": { "duration_ms": 380, "easing": "ease_out_cubic" } },
  "trail": { "style": "streak", "colour": "#00d0f170", "width": 3, "fade_ms": 180 } }
```

**Declarative cursors (`pointer.pack`, `theme/cursor_pack/cursor_pack.rs`):** a `CursorPack` draws the pointer from the theme's own shapes. `line_style` (`round`, `cut`, `square`) finishes every cap, join, circle and ring. `roles` maps a cursor role to `{hotspot, shapes}`.

```json
"pack": { "line_style": "cut", "roles": { "arrow": { "shapes": [
  { "kind": "path", "d": "M 0 0 L 14 14 L 6.2 12.6 L 0 20 Z" } ] } } }
```

- **Roles:** `CursorRole::ALL` lists all 24. A role left out keeps its standard drawing, except that `arrow` also carries the standard badges of `progress`, `help`, `copy`, `alias`, `context_menu` and `no_drop`, `text` is turned for `vertical_text`, and `double_arrow` is turned for the four resize roles and crossed for `move`.
- **Shapes:** `polygon`, `path` (`M`, `L`, `H`, `V`, `Z` and their relative forms; filled when closed, stroked with `stroke_width`), `stroke`, `circle`, `ring`. `cut: true` takes the shape out of the fill, so the outline colour shows there. Coordinates are nominal cursor pixels from −32 to 48 with the hotspot subtracted. A pack has no colours of its own: only `pointer_fill` and `pointer_outline`.
- **Limits:** ≤32 shapes per role and ≤256 per pack, ≤64 vertices per polygon or subpath, ≤2,048 bytes per path; after `line_style` is applied ≤64 shapes and ≤160 vertices per role, the derived `move` included.
- **Always visible:** coverage is measured on the rasterizer's own 4×4 subpixel grid, as area and as covered pixels: ≥16 for `arrow`, ≥4 for any other role. Visible fill must lie within 3 px of the hotspot for `arrow`, `pointer` and the badged roles, and within 6 px for the rest. Drawing and outline together reach and span ≤28 px, measured with at least Original's outline so that High contrast, which never draws a thinner one, cannot push a cursor past the limit.

Decorations draw on the on-screen scene only (never in captures) and are disabled under High contrast, Screen effects off, or over lock and credential prompts. Reduce motion removes bursts and trails, and the reticle stands without travelling. The reticle frames shell controls only.
### Motion

Required fields (12): `hover`, `press`, `menu_open`, `menu_close`, `notification`, `window_open`, `window_close`, `window_minimise`, `menu_button`, `launch_outline`, `attention`, `pointer_growth` (`null` disables). Optional: `window_unminimise` (minimise run backwards from bar button), `window_maximise` (maximised or fullscreen), and `window_restore` (leaving either) are written only by themes that move them (absent runs none); `desktop_switch` is optional. Window bends come only from the theme's own module (“Bending windows”).

Transitions use `duration_ms`/`easing` (named or CSS-style Béziers). Reveals add far-end `opacity`/`scale`/`offset` (from far end opening, toward it closing) and optional fields:
- Axis `scale: [across,down]`, each 0.01–1.5.
- `anchor: [x,y]` from `[0,0]` (top-left) to `[1,1]` (bottom-right); default center.
- Up to 3 ordered `steps` (`at`, `opacity`, `scale`, `offset`), `at` strictly between 0 (far end) and 1 (drawn state).
- Window-only `effect_material` (“Window effects”).

`window_minimise`/`window_unminimise` take `duration_ms`, `easing`, far-end `opacity`, single `scale`, `toward_button` (0–1), plus optional `steps` (offsets add to travel share toward the button) and `effect_material`. Effect progress = shown fraction (`1→0` leaving, `0→1` returning); restoring mid-minimise turns back from current position.

`window_maximise`/`window_restore` are morphs. Optional `hold_ms` holds at the old rect easing drawn→far-end pose (`opacity`, `scale`, `offset`, optional `anchor`/`steps` relative to the current rect); `duration_ms` along `easing` then travels old→new rect easing back to drawn. Optional `stagger: [across, down]` (0–0.8 of travel each) delays an axis (e.g., `[0, 0.35]` unfolds across then down). Hold + travel ≤600 ms. A morph may also name an `effect_material`: its decoded shown progress runs `1→0` in hold and `0→1` in travel alongside the native morph crop, and its `hold_uniform` carries how long it actually holds.

Morphs wait for a reported redraw at a changed size, extending configured hold by ≤300 ms. The shell handles either drawn size: a growing axis stays at its own size behind a native geometric crop (`WindowMorphCrop`) widening from the old place; a shrinking axis stretches from the old size. The render daemon clips the window surface and its carried title bar (`SurfaceWindowChrome::{clip, opacity}` at protocol minor 22) directly with zero shader cost, and broker GLES fallbacks apply the same physical-pixel geometric crop; the old title bar stays at the old place on its own track while holding. Only SeedDesk maximised/fullscreen state changes morph (never drags, program resizes, or display changes).

`notification` reveals card arrival; a personality (“Reactions”) plays once landed. Bézier overshoot can grow then settle; opacity stays clamped. Authored window transitions ≤600 ms, except `window_close` ≤1,600 ms (`MAX_WINDOW_CLOSE_DURATION_MS`): a closing window gives the keyboard to the next window and lets presses through at once, so nobody works in it meanwhile. Its program is asked to close only once it has gone, so a question about unsaved work waits that long, and a window its program keeps stands again with the keyboard; flash halves ≥170 ms (`MIN_FLASH_HALF_MS`) in every theme. **Reduce motion** disables every transition regardless of theme. See [APPEARANCE.md](APPEARANCE.md#motion) for remaining types/bounds.

Moving shell surfaces draw at rest and present as broker layers (including shaped boxes; alike-moving cards can share a layer); if textures cannot fit, moving solids use CPU boxes/detail fallback. Presentation tracks sampled ≤8 ms let the broker follow motion every display refresh independently of generation round trips. Opt-in `desktop.menu-transition`/`desktop.window-transition` report composition counts and lost detail under chosen theme/scale/largest text; `shell.themed-scenes` measures notifications once standing.

Author only window motion (no separate frame motion). The launch frame starts `window_open` with the same effect and sound; the replacement window continues it while the frame fades into it on `launch_outline`. A frame ending without a window leaves on `window_close`. With `null` `window_open`, replacement is immediate and `launch_outline` moves only an outline when placement differs.

### Sounds

Required slots (11): `notification`, `warning`, `unlock`, `logout`, `device_connected`, `device_removed`, `screenshot`, `volume_step`, `resumed`, `paused`, `countdown`. Optional: `window_open` (sounds when opening begins at window or launch frame, no replay on replacement), `window_close` (SeedDesk-requested close only, never session end), and `window_maximise`/`window_restore`/`window_minimise`/`window_unminimise` (accompany filling screen, going back, putting away, and bringing back, independently of whether the theme moves the window). Each is silent, synthesized, bundled by name, or sample-backed (`{"kind":"sample","asset":"<audio-asset-id>","gain":0.3}` referencing a `BundleAssetKind::Audio` WAV in `bundle.assets`); Original sounds only media-key acknowledgement and countdown. Keep events short/quiet; Settings > Sound > Event sounds disables all future requests. Unknown newer waveform/envelope/voice/sound kinds retain an older reader's own event sound. Add optional fields only; never change an existing field's type.

Up to 16 overlapping notes may each add an optional `voice` (waveform/envelope, swept resonant low/high/band-pass filter, `glide_hertz`, vibrato, FM/ring modulation, pan) to layer distinct timbres (e.g., low body, noisy attack, bell) in one event. `synthesis` optionally supplies stereo, a default filter, small seeded pitch/timing/gain variation, and Poisson-timed `crackle` (random pitch/decay). Absent extensions keep the old renderer and exact mono samples. Stereo is opt-in, letting the caller position window events within their screen. A supplied seed reproduces a play including crackles.

Optional `ambient` (endless background bed of drifting noise, tones, crackle, and scheduled event sounds) and `typing` (per-keystroke sound: ordinary, Enter, Backspace, Space) are toggled in Settings > Sound, default off, follow Event sounds, and are absent in Original. See [APPEARANCE.md](APPEARANCE.md#background-sounds-and-typing-sounds) for formats, bounds, and playback rules.

Built-in theme sound palettes (events | opt-in ambient bed | typing):
- **Kōhaku**: short pitch glides + slightly detuned second harmonic (water drops) | intermittent drops moving over two filtered noise layers | Space gets a lower note.
- **Paper**: close-up foley (pencil taps, layered page rustles, window fire: a CC0 recording of burning paper, warm roar with sparse crackle, a little different each time) | flickering crackling fireplace, intermittent distant window rain, occasional ticking clock, odd log settling | typewriter clacks, margin bell, carriage return on Enter.
- **Sci-Fi**: warm console blips, sweeping FM window chirps, rising unlock hum, descending logout oscillator, glassy FM countdown bells | beating engine hum, air handling, electrical shimmer, console chatter bursts, rare acknowledgements, echoing sonar pings | soft console blips, descending Backspace, two-tone Enter.
- **Conversation Pit**: electric-piano bells, softly gliding cushion plops, brief low-level vinyl crackle (ends with each event; only opt-in ambient is continuous) | vinyl hiss, surface crackle, fat pops, warm room tone, groove scratch once per revolution at 33⅓, ice settling in glass | chunky thocks, rattling space bar, Rhodes third under Enter.
- **Afterglow**: short bell chords (unlock/notifications), paired rising/falling intervals (devices), quiet shutter chime; window transitions silent | low wash + softly breaking surf | pitched taps, rising fifth on Enter.
- **Vitrail**: C-Lydian glass-harmonica and celesta FM chimes across all shell/window events, pitched crystal clicks, bell arpeggios | quiet cathedral rain on leaded glass, warm nave drone, distant crystal resonance chimes | delicate glass-tap keystrokes, descending crystal Backspace, fifth celesta chord on Enter.

Use ADSR for held hums, decaying FM for struck bells, and coloured noise with cutoff sweeps for material; keep strong modulation below high pitches (oscillators are not oversampled); avoid sharp amplitude cuts; leave headroom between layers (final normalization caps event peak at its gain). The engine bounds notes, pops, and sample duration before PCM allocation, runs on ≤2 workers, triggers no drawing wakeups, and costs nothing idle.

See [APPEARANCE.md](APPEARANCE.md#event-sounds) for format examples, exact limits, routing, licensing, deterministic WAV export, and opt-in `desktop.theme-sounds` performance workload. OFL permission is fonts-only. Retain WAVs under `.artifacts/theme-sounds/<theme>/` and run `python3 scripts/theme_sound_audit.py .artifacts/theme-sounds/<theme>/` (with `--spectrogram .artifacts/theme-sounds/<theme>/spectrogram.png` for a compact contact sheet to inspect or share via the picture portal) to check duplicate seeds, levels, clipping, DC offset, boundary steps, and spectral balance before shipping a palette. Listen to all unique seeds when the chat can hear audio; otherwise report audit findings and ask the person to listen under Try rather than claiming to have listened. Audio tests record requests/samples and never use host audio. Sound-only changes need no visual gallery; Original's legacy PCM tests are the compatibility check.

### Screen effects

A theme lays something over the whole composed screen only through Theme Bundle 2.0 `screen_post` WGSL materials (`bundle.materials` with `role: "screen_post"`, e.g. `scifi-scanlines`, `kintsugi-vignette`, `vitrail-cathedral`), rendered on the render daemon (remaining broker-only cases such as magnified or color-managed broker frames are tracked for Phase 4). A pure overlay needs `draw_overlay`; one reading the composed picture sets `reads_screen: true` and needs `read_screen` too (“Theme Bundles 2.0”). Themes never carry GLSL.

The rendered readability check measures every pair and cue through each `screen_post` material (“Readability”); keep palette headroom.

Disable effects in Accessibility or for the session with **Ctrl+Alt+Shift+E**. High contrast draws none; Reduce motion and running on battery hold material clocks at time zero. Lock, credentials, captures, recordings, and shares never show them. Never give an effect sole meaning; judge the theme without it.

A still material (`uses_clock: false`) redraws only on underlying changes; a moving one redraws every refresh even idle, adding a full-screen pass — prefer still unless movement is the point. Style galleries draw no screen materials; judge them under Try.

### Bundle background image

A packaged theme can declare a still background image via `bundle.background_image` (`{ "asset": "<texture-asset-id>", "rotate_portrait": true|false }`), referencing a `BundleAssetKind::Texture` asset declared in `bundle.assets` (for example, Kōhaku packages `assets/koi.png` with `"rotate_portrait": true`). The referenced file must be a decodable non-interlaced PNG (full decode validated at bundle install and preview; non-interlaced PNG header validated at preparation and load time; JPEG/WebP/QOI/BMP and interlaced PNGs are refused). Choose either `bundle.background_image` or a `living_background` material.

Both visible desktop and capture reserve up to 512 background image placements across all displays (each placement counts, even reusing an image); exceeding this causes SeedDesk to omit the whole reactive drawing and keep desktop controls.

Both built-in packaged themes (via `shipped_bundle_file`) and Asset Repository themes (via their materialized bundle directory) load through `theme::ThemeBackgroundImage`. Desktop and Settings decode the same PNG bytes on their respective picture workers and use `ThemeBackgroundImage::sample` for the same centre-fill crop.

The desktop's background worker decodes the image once per preparation, filling each display from centre and rotating 90° clockwise on portrait displays when `rotate_portrait` is true. It shares the personal picture cache and raster budget (4 bytes/device pixel) with no frame clock. Lock screen, high contrast, Screen effects off, and over-budget displays keep the theme's desktop colour; a display's personal picture or solid colour takes precedence. With a theme background image enabled, desktop tiles carry their own solid ground for icon and label, including on displays with a personal background.

### Flow print

Letterpress flows a SeedDesk-written short story around windows, reflowing line breaks as windows move. Its own world module (`themes/letterpress/wasm-src/`) draws it on the background layer from the bundle's text asset; as a repository package it would need `run_module`. The page keeps clear of the first column of desktop icons and sleeps while no window moves.

### Braid

Bobbin weaves ribbons between windows: dragging a window above its neighbour crosses their ribbons, retracing undoes the crossing, and returning below puts both back at their start with a full twist. Its own world module (`themes/bobbin/wasm-src/`) draws the looms on the background layer; as a repository package it would need `run_module`.

Up to 4 displays of at least 640 × 360 logical pixels each carry a loom for up to 4 windows and keep its last 8 crossings. The cloth eases to a new braid, then the module sleeps. It draws nothing under Reduce motion, High contrast or with screen effects off.

### Contours

Archipelago draws a nautical chart where each ordinary window raises surrounding ground and overlapping slopes add heights (moving windows closer joins seabed contours then raises land above sea level; moving apart reopens the strait). Its own world module (`themes/archipelago/wasm-src/`) hands up to 16 windows per display to the bundle's `living_background` material, which shades the seabed, altitude bands and contour lines per display pixel, and draws the compass rose, graticule and scale bar over it on the background layer; as a repository package it would need `run_module`. Up to 8 displays each hold a chart. The module never asks for a frame while windows stand still, keeps its still chart under Reduce motion and draws nothing under High contrast or with screen effects off.

### Dimensions

Drafting Room measures gaps between facing window edges in device pixels on each output, and uses lines left over for the margins between the outermost windows and the sheet's border. When two consecutive gaps have the same device-pixel length (e.g., centering the middle of three windows), it highlights both with paired marks. Its own world module (`themes/drafting-room/wasm-src/`) draws the blueprint sheet and up to 5 dimensions per output on the background layer; as a repository package it would need `run_module`. It sleeps between one window change and the next.

### Growth

Orangery grows an orange tree in a glasshouse beneath windows: leaving a gap lets shoots reach the light, and moving the gap leaves old branches where they grew while a shadowed bud can become a new leader. Its own world module (`themes/orangery/wasm-src/`) draws the glasshouse and tree on the background layer; as a repository package it would need `run_module`. Up to 8 displays each hold a tree of their own. The module sleeps once the tree has grown into all open light and draws nothing under Reduce motion, High contrast or with screen effects off.

### Flock

In Murmuration, a flock of starlings wheels over an estuary at dusk: moving windows splits the formation into open pockets of sky, redirects birds mid-flight, and the contrasting traveller shows where an original member goes. Its own world module (`themes/murmuration/wasm-src/`) draws the estuary and flock on the background layer; as a repository package it would need `run_module`. Up to 8 displays each host a flock. The module sleeps once every flock rests and draws nothing under Reduce motion, High contrast or with screen effects off.

### Inlay

In Marquetry, moving a window opens passages between wood fields so boards turn end by end, replacing two individual pearl studs with one more pair of joined cells. Its own world module (`themes/marquetry/wasm-src/`) fits the board and hands it, one data texture row per display, to the theme's `marquetry-cabinet` `living_background` material, which it draws once over the display on the background layer; as a repository package it would need `run_module`. The material shades every device pixel: the recess and brass-strung apron, each veneer's growth rings, fibres, mitre, bevelled brass edge, compass and three rivets, each stud's bezel and nacre, the veneer in flight turned about its pin, and the threads of the rest of the repair. Reduce motion keeps the board as it stands; the desktop's own pass of the material, without a board, draws the bare recess.

Each display has its own grid of ≤ 32 cells/axis and ≤ 192 total, and any cell a window touches is unavailable. Pairs that still fit stay seated; the module finds an alternating chain between two unmatched cells and exchanges its edges one after another, a whole repair taking ≤ 4.8 s. It sleeps once the boards rest.

### Granular

In Hourglass, sand pours from a glass hopper at the top of the desktop, side-by-side windows beneath the stream catch layers, and lower layers spill through the gap when they are pulled apart. Its own world module (`themes/hourglass/wasm-src/`) draws it on the background layer; as a repository package it would need `run_module` and `read_pointer`.

Up to 8 displays each hold a cabinet and a charge of their own. A moving window pushes grains along its edge or into open space and never tunnels through them; grains with nowhere to go stay beneath it. Primary-clicking the hopper on the bare desktop pours a burst, or refills an emptied glass. The module sleeps once every grain rests and draws nothing under Reduce motion, High contrast or with screen effects off.

### Contact prints

In Cyanotype, a cyanotype sheet lies right of the icons on up to two displays. While a window is carried, an amber dragonfly stencil hangs beside it: light gathers on the sheet wherever the stencil and the window leave it open, so a longer rest prints stronger, moving smears the print, overlapping rests add up and other windows shade it. On release a wash runs down the sheet and leaves the dragonfly pale on blue until the next carry starts a fresh sheet. Its own world module (`themes/cyanotype/wasm-src/`) tells a carry from the pointer, gathers the light, draws the stencil on the background layer and hands the print to its `living_background` material `cyanotype-print` as a data texture; as a repository package it would need `run_module` and `read_pointer`. A carry under Reduce motion, High contrast or with screen effects off is dropped, while a finished print stays. The bundle also holds the window effect `cyanotype-develop`.

### Magnetic fields

In Lodestone, each ordinary window acts as a magnet: facing poles of side-by-side windows at the same height link, resizing taller than wide swaps poles, and the needles of seven brass compasses turn along the field where they stand. Its own world module (`themes/lodestone/wasm-src/`) hands the poles to the bundle's `living_background` material, which shades smoky glass and iron filings turning along the field per display pixel, and draws the flux ribbons, pole caps and compasses over it on the background layer; as a repository package it would need `run_module`. Up to 8 displays each hold an instrument. The module moves only when windows do and never asks for a frame, keeps its still picture under Reduce motion and draws nothing under High contrast or with screen effects off.

### Kinegram

In Zoetrope, dragging a wide window sideways runs the fox 1 stride per 96 logical px, dragging back reverses poses, and vertical motion leaves the pose unchanged. Its own world module (`themes/zoetrope/wasm-src/`) draws the print in a `window_title_spare` chrome slot (“Theme Bundle 2.0”, `wasm`), the room the desktop measures beside a standard title bar's name; as a repository package it would need `run_module` and `react_to_windows`. The title-bar room a `window_title_spare` slot receives is a 4:1 rectangle 20–36 logical px high beside the name, skipped on titles without room.

### Optics

In Spectrum, a white beam hits the midpoint of a glass prism's left face on a dark optical bench; ordinary window edges in the fan reflect only the colours reaching them, and a second window can reflect the returning band. Its own world module (`themes/spectrum/wasm-src/`) traces the light, draws the bench and prism on the background layer, and hands the traced fans to the bundle's `living_background` material, which shades the beam and spectral fans per display pixel; as a repository package it would need `run_module`. Up to 8 displays each hold a bench (mirrored displays share one). The module traces nothing while windows stand still, keeps its still picture under Reduce motion and draws nothing under High contrast or with screen effects off.

### Puppet

In Lantern Theatre, a jointed paper heron walks and reaches toward the pointer before a sunset lake. Its own world module (`themes/lantern-theatre/wasm-src/`) draws the stage on the background layer; as a repository package it would need `run_module` and `read_pointer`. Up to 8 displays each have a stage. While the pointer is withheld, the heron glides back to its resting pose. The module sleeps once the figure rests and draws nothing under Reduce motion, High contrast or with screen effects off.

### Route

In Night Freight, a locomotive and its illuminated cars travel across a dusk valley to a station, braking when a window crosses the track, replanning a forward detour around still windows, and stopping if covered. Its own world module (`themes/night-freight/wasm-src/`) draws the valley, track and train on the background layer; as a repository package it would need `run_module`. Up to 8 displays each run a journey. The module sleeps once the train arrives and draws nothing under Reduce motion, High contrast or with screen effects off.

### Strings

In Soundboard, dragging a window so its lower-right corner crosses the strings plucks them, and so does the pointer pressed down on the bare desktop and drawn across them; only the middle 80% responds, and plucking near the bridge vs. the middle changes the sound. Its own world module (`themes/soundboard/wasm-src/`) draws the instrument on the background layer and sounds it with `play_synth`; as a repository package it would need `run_module` and `read_pointer`. Turning off Event sounds silences the strings without stopping them.

Up to 4 displays of at least 640 × 360 logical pixels each carry a bank. A string under a window cannot be played; ≤8 sounds/step and ≤16/s. The module sleeps once no string swings, and draws and plays nothing under Reduce motion, High contrast or with screen effects off.

### Wave field

In Tidepool, windows stand as dry walls in a basin of dark coastal water: opening, moving or closing one pushes the water beside every edge that moved, and the ripples reflect from the other windows and the display's edges and die away within seconds. Its own world module (`themes/tidepool/wasm-src/`) hands the windows to the bundle's two materials and tells each display's frame which steps to take: `tidepool-step` steps a float `ping_pong_sim` per display and the `living_background` `tidepool-display` shows it with surface normals, wavelets and a glint of sky, on the background layer; as a repository package it would need `run_module`. Up to 8 displays each hold water. Once the waves die away nothing runs until a window moves again; Reduce motion holds the water still as drawn, and High contrast or screen effects off draw nothing.

### Living background

A theme draws a procedural desktop background as a Theme Bundle 2.0 `living_background` WGSL material (`bundle.materials` with `role: "living_background"`, e.g. `afterglow-lagoon`, `concertina-lagoon`, `pit-lava`, `kintsugi-veins`, `paper-desk-light`, `scifi-starfield`, `vitrail-stained-glass`) drawn per non-mirrored output beneath desktop icons and every window while a display shows the theme's own background (a person-chosen picture or color wins). The render daemon draws it across Tier 0 CPU (Naga CPU evaluator), Tier 1 GLES3, and Tier 2 Vulkan (`SubmitFrame::background_only` supplies the daemon's background behind `stands_behind` broker frames, including rotated, mirrored, color-managed, software-cursor, and unfenced displays; only `FlipBusy` and unavailable/suppressed frames still omit it). `LivingBackground` passes are exempt from quality-ladder `allow_material_passes` / `ShaderQualityClass` drops so wallpapers stay rendered under load (accessibility overrides still strip them unconditionally).

- **Environment & uniform convention (`mp.base_color`, `mp.env`, `mp.pointer`):** All 16 author `uniforms[0..16]` (`mp.params[0..4]`) stay 100% untouched by the engine (clock and pointer liveness bindings hold their slot at its authored value with `scale: 0.0`). The renderer feeds live `palette.shell.desktop_background` RGBA directly into `mp.base_color`, live pointer coordinates into `mp.pointer`, and `(day, rain, ground_only, 0.0)` into `mp.env` via a hidden `GROUP_MATERIAL_ENV` (`NodeId(18)`) node carrying 5-minute local time of day (`0..1`), forecast rain (`0.0`/`1.0` when `uses_rain: true`), and battery stillness for `ScreenPost`. `mp.env.z >= 0.5` omits high-frequency specks/stars/grain/grid lines during readability probing.
- **Motion, rain & accessibility:** A `living_background` with `uses_clock: false, uses_rain: false` (e.g. `concertina-lagoon`) freezes `mp.time.x = 0.0` and never wakes the frame clock; one with `uses_clock: false, uses_rain: true` (e.g. `paper-desk-light`) stays idle when dry and animates only while raining. Screen effects off, high contrast, the lock screen, credential prompts, and **Ctrl+Alt+Shift+E** draw the plain desktop color; Reduce motion keeps passes with `kept_under_reduce_motion: true` held still at time 0 with zero idle cost.
- **Validation:** `seeddesk_render::evaluate_theme_readability_with_materials` compiles and runs each bundle `living_background` shader with `ground_only` (`mp.env.z = 1.0`) across every `daylight_steps()` phase (dawn, day, dusk, night) and every third hour, wet and dry, measuring desktop labels against the darkest/lightest grounds rendered. `ScreenPost` shaders declaring `reads_screen: false` are rejected at prepare time if entry-point-reachable WGSL statically references `input0`.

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

Optional `scenes` gives a session moment a short scene of the theme's own (omit any moment or the whole field for none; Original writes none). Each is `duration_ms` (120–1,000) and a required `timeline` (`theme/scenes/timeline.rs`): data that runs no program, with optional `reversed`, `values` worked out in order (each may use the earlier ones), and `steps` drawn in order.

```json
"unlock": { "duration_ms": 600, "timeline": {
  "values": [{ "name": "open", "is": { "phase": { "to": 0.8, "ease": "smooth" } } }],
  "steps": [{ "draw": [{ "fill": {
    "area": { "bottom": { "sub": ["bottom", { "mul": ["height", { "value": "open" }] }] } },
    "color": "curtain" } }] }]
} }
```

- **Steps:** up to 4 `when` conditions (`less`, `at_most`), a `repeat` (`count`, optionally `around` a circle), and up to 8 draws: `fill`, `halo`, `curtain` (the theme's own, marks included) and `readout`. An edge of an `area` left out is the screen's.
- **Numbers and colours:** arithmetic over `progress`, the screen's edges and size, `index`/`count`, `phase` and `pick`. Colours are the theme's roles only (`curtain`, `curtain_rule`, `panel`, `panel_edge`, `text`, `focus`, `warm`, `remote_control`, `active`, `error`, `warning`, `dark`), combined with `mix`, `fade` and `pick`; there is no literal colour.
- **No words of its own:** a `readout` line is made of `ReadoutToken`s (`prompt`, `leader`, `cursor`, `product`, `identity`, `screens`, `windows`, `systems_online`, `ok`, `screen_count`, `window_count`), so no timeline can pass for a message on the lock screen.
- **Limits:** ≤32 values, ≤48 steps, ≤1,024 repeats, ≤2,048 numbers, operations and colours together at a depth of ≤16, ≤2 readouts of ≤8 lines and ≤8 tokens, one curtain.

`Theme::parse` refuses a file whose timeline cannot be read or breaks a limit; a reader of a published theme drops that moment alone.

Moments:
- `lock`: plays over the opaque curtain raised by the locking answer; curtain, exclusive plane, and keyboard leave nothing to the scene. Broker-demanded locks, or locks raised for sleep or dark screens, play none.
- `unlock`: starts only after the broker accepts the passphrase and the lock lifts; keyboard is back at once and the scene claims no press.
- `session_end`: holds the end-of-session directive only once every window has closed and every program agreed; **End anyway** skips it.
- `resume`: plays when the broker's resume count changes once screens light, or not at all if they stay dark for 2 s.

Reduce motion and high contrast play none. Lock and session-end scenes use the embedded Original palette and play behind password and shutdown controls. Scenes are screen-only (never in captures, recordings, or shares), drawn as plain translucent rectangles redrawn every refresh for their duration. Runtime: [APPEARANCE.md](APPEARANCE.md#scenes).

### Window effects

Window transitions alone may draw through an effect (menus/notifications may not), at transition progress `0` = far end, `1` = window as drawn. Effects exist only as Theme Bundle 2.0 `window_effect` WGSL materials declared by **`effect_material`**; legacy library `motion.*.effect` blocks and broker GLSL window-effect programs are removed.

```json
"window_close": { "duration_ms": 1100, "easing": "linear", "opacity": 0, "scale": 1, "offset": [0, 0],
  "effect_material": { "id": "paper-burn", "margin": [20, 191, 20, 0], "origin_uniform": 14,
                       "front": { "shape": "ring", "at": [1.07, -0.075] } } }
```

| Field | Meaning and bounds |
| --- | --- |
| `id` | A material listed in `bundle.materials` with role `window_effect`; anything else refuses the theme |
| `uniforms` | Optional 16 numbers (magnitude ≤1,000,000, carried in 1/1024) used instead of the material's own, so transitions can share one shader |
| `margin` | Optional logical px left, top, right, bottom the shader may draw past the window, each 0–256 |
| `origin_uniform` | Optional 0–14: the first of two uniforms the shell fills with the point the transition starts from (close button, or near top-right if none), as shares of the window. Without it every uniform stays as written |
| `hold_uniform` | Optional 0–15, apart from the two `origin_uniform` fills: the uniform the shell fills with how long, in seconds, a morph holds before it travels — its `hold_ms` plus the redraw wait (up to 300 ms) while its program has not drawn the new size, then the wait it actually had once it has — and with 0 on every other transition. A shader timing its travel on `mp.time.x` subtracts it, so a slow program never makes it land early (Conversation Pit's cushion) |
| `front` | Optional place of the visible front for particles (`"from": "front"`) to ride: `{"shape": "line", "axis": "down"\|"across", "at": [a, b]}` or `{"shape": "ring", "at": [a, b]}`, its share of the window at progress 0 and 1 (−4–4, held to 0–1). A ring opens round the origin and reaches the farthest corner at 1 |

- **What the shader reads:** `load_input0` is the window, read in its own pixels (`mp.input0_size.xy`): the whole window as the person sees it, its SeedDesk title bar included, which burns, shatters or unrolls with it (on older render daemons and while a window morphs, the program's surface alone); `mp.window_rect` its frame inside the pass in `uv` (`[left, top, right, bottom]`, inset by the margin); `mp.window_size.xy` that frame in logical px; `mp.window_size.zw` the live visible morph reach `[rx, ry]` in `0..=1` relative to the **surface's own `window_point` frame `[0..1]`** (projected from the morph clip onto the client surface's bounds — not the outer chrome or pre-redraw target frame — and `(1, 1)` outside morphs or when the morph clip already covers the full surface; a margined morph's clip extends `margin` px past the morph front, so window content there shows unless the shader masks outside `mp.window_size.zw`); `mp.time.x` the effect's clock in seconds (only with `uses_clock`); `mp.time.y` the progress (decoded `shown` fraction on morphs); `mp.params[0..4]` all 16 author uniforms, which the engine never overwrites. Return straight-alpha colour, and the window exactly as `input0` at progress 1.
- **Reading behind the window:** `load_input1` is what stands behind the window, only with `reads_screen: true` on the material, which asks for the `read_screen` permission. A `window_effect` shader sampling `input1` without declaring it is refused when the bundle is prepared. Reading the window itself needs no permission.
- **Work limit:** a `window_effect` may do 8,192 arithmetic operations and hold 1,024 statements per pixel, against 2,048 and 512 for every other role (`ShaderPolicy::window_effect_material()`), because it covers one window for at most 1.6 s. SeedDesk's own themes and repository themes get the same limits. Shipped scores are locked in `theme_bundle/headroom_tests.rs`; only Paper's fire needs more than the ordinary limit. Aim below 2,048.
- **The plain window stands in** whenever the effect cannot be drawn: the shader is not ready or failed, Tier 0 runs out of work for the frame, the quality ladder drops material passes, High contrast or Screen effects off strips them, or the surface is protected. Never let an effect carry meaning, and fade `opacity` too so that the window still leaves. Reduce motion runs no transition.
- **Checking one:** `seeddesk-render`'s `effects/tests.rs` holds every shipped `WindowEffect` WGSL material (and the converter's `glitch.wgsl`) alike across CPU, GLES 3, and Vulkan; `theme/architecture_tests.rs` and `scripts/theme_ratchet.py` assert zero legacy `motion.*.effect` blocks across shipped themes.
- **Routing & fallback:** Single-root-surface windows (including server-decorated windows and morphs) run their `effect_material` and native morph-crop directly on the render daemon across all three tiers (composing with `deform` from renderer protocol minor 18, clipping carried chrome from minor 22, and drawing a server-decorated window's title bar inside its effect from minor 23). Windows with visible subsurfaces or open popups, cropped or rotated buffers, and rotated/mirrored/magnified displays fall back to the broker, which applies geometric morph-cropping and fades/moves the window without running bundle WGSL.
- **No shell overlays:** whatever a theme draws with a moving window — a rolled sheet, a line of light, corner brackets, a cushion, jewelled clasps — is drawn by its `effect_material` shader inside the effect's margin or as particles (a beam between a window and its button is a `"from": "button"` or `"toward": "button"` emitter). The shell draws nothing afresh while a window moves, so every window transition costs one starting composition and one ending wake. The retired `flourish` field is refused in a theme file, stripped from older published themes and removed by the converter with a warning; `make tree-check` (`scripts/theme_ratchet.py`) refuses it in shipped themes.
- **Transitions & degradation:** Self-closed windows are already gone; Reduce motion disables transitions. Fade opacity too so unsupported effects (e.g., single-color surfaces) can still leave. If a composition exceeds its element budget, shed first the moving windows' pixel-by-pixel `elevation.shell.window` glow before shedding moving surfaces' detail or standing detail.
- **Cost:** On daemon frames Paper's fire scores 8,068 against its role's limit; morph-only crops add zero shader cost. The other shipped window effects score: Paper's unroll 382 and creases 345; Sci-Fi's hologram 457, CRT close 347, slices 402 and materialise 491; Kintsugi's gold dust 647 and brackets 372; Conversation Pit's cushion 765; Vitrail's shatter 2,443 and cathedral clasps 607; Afterglow's horizon 285 and blinds 402; Cyanotype's develop 285. Hardware GPU cost is unmeasured; software-rendered sessions run heavy fire shaders at a few frames/s.

### Reactions

Original omits `reactions`; each part is optional, and every reaction and personality is drawn by its own required `recipe`.

| Part | Slots | Drawn over |
| --- | --- | --- |
| `notification` | One personality: `duration_ms`, `recipe`, optional `colours`, `sound` | Each arriving popup card once landed |
| `mutator` | `gate_passed`, `gate_failed`, `merged`, `question`, `flaky` | Chat's sidebar row in Mutator |
| `desktop` | `device_connected`, `device_removed`, `screenshot`, `volume`, `battery_low` | Status area, captured region, volume panel, or battery notice |

- **Notification personalities:** a personality's `sound` replaces the `notification` sound for ordinary notifications; a critical one still sounds `warning`.
- **Desktop & Mutator reactions:** Fields: `duration_ms`, `recipe`, optional `pulses` (1–6 equal shares of duration), and ≤4 `colours` (main first; omitted uses the event's status colour). Reactions are silent; desktop events use their own `sounds` slot.
- **Recipes (`theme/reactions/recipe.rs`):**
  - A `ReactionRecipe` has `values` and `steps`; a `PersonalityRecipe` has `values`, `inside` (part of the card while it stands, never on its words), `under` and `over` (played once the card has landed) and `reveal`.
  - Draws are `fill`, `box`, `glow`, `line`, `polygon` and `word`. `word` sets only the word SeedDesk hands it (for Mutator events `APPROVED`, `REJECTED`, `LANDED`, `QUESTION`, `FLAKY`), and there is no way to write another.
  - Places are plain arithmetic over `width`, `height`, `unit`, `index`, `scatter` and the like, measured from the box's top left corner; there are no words for positions. Colours are `main`, `colour` (the reaction's own list), `event`, `accent`, `ink`, `ground` or a literal, with `fade`, `mix`, `shade` and `pick`.
  - `reveal` is `{from, to, ease}`: words are uncovered in reading order between two shares of the duration. The form cannot take a word away again. Screen readers have all words from the start.
  - Limits: ≤32 values, ≤32 steps of ≤8 draws, ≤64 repeats, ≤1,024 numbers, operations and colours together at a depth of ≤16.
  - No recipe may flash: see [the check](APPEARANCE.md#reactions). A theme file with one that does is refused, and a published theme loses that reaction alone.
- **Rules:** Durations 1–2,000 ms; >1 pulse requires ≥340 ms/pulse in every theme. Decoration only (words still say what happened); nothing plays under Reduce motion, high contrast, or Screen effects off. Redrawn afresh while playing; see APPEARANCE's “Reactions”.

#### Linked window buttons

Escapement drives a gear train when a window button switches, minimises, or restores an ordinary window. Its own world module (`themes/escapement/wasm-src/`) draws the train in a `panel_bar_spare` chrome slot, the bar's spare room past the window buttons, and is told each button's completed action as a control impulse (“Theme Bundle 2.0”, `wasm`); as a repository package it would need `run_module` and `link_controls`. The slot takes no input and leaves button bounds, names and actions unchanged; it is handed on only for the visible desktop, never for shared monitor captures or while something private shows.

### Particles

Optional `particles` maps desktop events to ≤4 emitters each, plus an optional `sprites` map declaring theme-blind vector/SVG custom particle sprites. Generation converts them into broker emitters on event; the broker simulates and draws them every refresh until the last particle dies. Unknown events and sprites draw nothing; Original declares none (neither events nor custom sprites) and may not.

Events: `window_open` (window or launch frame), `window_close` (requested close), `window_minimise`, `window_unminimise`, `window_maximise`, `window_unmaximise`, `notification` (card arriving), `unlock` (desktop back after lock), `launch` (frame going up), `click` (press on this desktop's own pointer—the single press hook shared by pointer personalities).

```json
"particles": {
  "sprites": {
    "faceted-shard": {
      "tumble_shade": true,
      "shapes": [
        { "kind": "polygon", "points": [[0.0, -0.96], [0.76, 0.0], [0.0, 0.96], [-0.76, 0.0]], "tone": "own" },
        { "kind": "path", "d": "M 0 -0.92 L 0 0 L -0.72 0 Z", "tone": "highlight", "opacity": 0.45 },
        { "kind": "stroke", "points": [[0.0, -0.92], [0.72, 0.0], [0.0, 0.92], [-0.72, 0.0]], "width": 0.1, "closed": true, "tone": "rim", "opacity": 0.85 }
      ]
    }
  },
  "window_close": [{
    "sprite": "ash", "custom_sprite": "faceted-shard", "from": "front", "every_ms": 12, "for_ms": 600,
    "life_ms": [1000, 2000], "speed": [20, 80], "direction": -90, "spread": 120, "gravity": [0, 30],
    "drag": 1.2, "wander": 12, "wander_hz": 0.8, "size": [6, 3], "spin": [-180, 180], "flutter_hz": 1.2,
    "colours": ["#3a2a1fe6", "#8a7d7000"], "fade": [0.1, 0.3]
  }]
}
```

**Declarative custom sprites (`particles.sprites`):** Each key is an ASCII slug (`1..=48` chars, `[a-z0-9][a-z0-9_-]*`, ≤16 sprites/theme; `"sprites"` is reserved and cannot be used as an event key). Each `CustomSprite` holds ordered `shapes` painted in painter's order in normalized `[-1.0, 1.0]` sprite space and optional `tumble_shade: bool` (darkens edge-on and back-face `flip < 0` orientations):
- **Primitives (`kind`):** `polygon` (`points`: 3–64 finite coords in `[-1.0, 1.0]`, area ≥ `1e-4`), `path` (`d` ≤ 2,048 bytes, safe SVG subset `M`/`m`, `L`/`l`, `H`/`h`, `V`/`v`, `Z`/`z` only; closed subpaths fill as polygons unless `stroke_width` is set), `circle` (`center`, `radius` `0.01..=1.0`), `ring` (`center`, `radius` `0.01..=1.0`, `width` `0.01..=1.0`), `stroke` (`points`: 1–64 coords, `width` `0.01..=1.0`, `closed: bool`).
- **Shading fields (on every shape):** `tone` (`own` tinted by particle colour, `highlight` blended toward warm white, `shade` darkened tint, `rim` / alias `outline` darkened edge), `opacity` (`0.0..=1.0`, default `1.0`), and `cut: bool` (punches out prior paint).
- **Complexity & DoS bounds:** ≤16 sprites/theme, ≤16 expanded shapes/sprite, ≤64 vertices/subpath, ≤192 expanded vertices/sprite (circles/rings count as 1), ≤1,024 expanded vertices/theme, and positive visible raster coverage (≥4.0 equivalent alpha texels on the `64×64` premultiplied template grid after cutouts).

| Field | Meaning and bounds |
| --- | --- |
| `sprite` | Built-in sprite: `dot`, `spark` (streak), `pixel`, `scrap` (paper), `ash`, `ember`, `star`, `bubble`, `confetti`, `ring`. Required unless `custom_sprite` is set |
| `custom_sprite` | Optional key defined in `particles.sprites`; takes precedence over `sprite` when present. In published themes, an unreadable/missing `custom_sprite` falls back to an explicit valid built-in `sprite` (or drops the emitter when omitted) |
| `layer` | `windows` (default: over windows, under shell art), `desktop` (behind windows), `front` (over shell, under pointer) |
| `from` | Birthplace on subject in shares from top-left (`−1…2`): `{"point": [x,y]}`, `{"line": [[x,y],[x,y]]}`, `{"edges": ["top",…]}`, `{"area": [[x,y],[x,y]]}`, `"whole"` (default), `"front"` (the `front` its `effect_material` declares; a ring is a chord opening from the origin; else bottom edge), `"button"` (the centre of the window's bar button, the partner of `"toward": "button"`: with `"toward": "middle"` particles fly from the bar into a window coming back; it stands where the button stands and never rides; an event without a button sends that emitter nothing) |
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

A theme bends windows only in a world module of its own (`shipped_themes_bend_windows_only_in_a_module_of_their_own`); the desktop bends nothing itself but desktop switches. A world module that exports `eval_window_lattice` bends windows, title bar included: the six transitions, drags and resizes ([RENDER_ENGINE.md](RENDER_ENGINE.md), “Bending a window”). Its `bundle.wasm` says so with `"deforms_windows": true`, which is what asks for `deform_windows` (a built-in theme is granted it from that declaration alone, whatever its name; a repository package needs the person's grant), and `"uses_pointer": true` where it follows the hand that drags. A module that draws nothing names no layer (`"allowed_layers": []`), so the desktop lays no ground of its own under the icons for it. A window effect composes with the module's bend. A transition is still the theme file's: give it a duration and easing, and the module bends the window by its progress. `seeddesk-theme-sdk` and `seeddesk-theme-kit` hold what is needed:

- **Names:** `WindowLatticeRequest::window_id()`, `AnonymizedWindowRect::id` and the `window_id` of window events are one number for one window. Keep state per window under it.
- **Transitions (`deform_curves`):** `funnel`, `tapered_funnel`, `panel_fold`, `folded_plane`, `crease_crumple`, `peel`, `flip`, `edge_swing`, `squash_jelly`, `radial_ripple`, `swirl_twist`, `pole_flag`, `pointed_arch`, `ribbed_dome`. Each takes `away`, 0 for the window as it is and 1 for gone; `progress` runs evenly from 0 to 1 over the transition's time in every mode, so ease it (`motion`) and pass what is left, `1 - eased`, for `Open` and `Unminimise`. For `Maximise` and `Unmaximise` it runs evenly over the morph's `hold_ms` and `duration_ms` together, standing at the hold's share while the window waits for its program to draw it at the new size, and goes on smoothly when it has. Their parameters are in `deform_curves.rs`. `lattice_target()` answers where a window is minimised to.
- **Drags (`hand`, `wobble`, `cloth`, `accordion`):** `hand::Hand::follow`, called once in every `world_step`, answers the window the person carries with the pointer's button, held where, and how far it moved since the step before; only the topmost window under the press can be taken up, and a window moved from the keyboard or by the desktop is carried by no hand, so it never swings. Pull and step the springs or the cloth by what it answers, ask to be woken until `settle` answers `true`, and only read them in `eval_window_lattice`; `hand::Swings` does all of that for a `Wobble` per dragged window. The window is asked about after its release until the world goes idle, for at most 2.5 s. An accordion needs no state: press it by how far the window reaches into its neighbour. A module that follows the hand declares `uses_pointer`, without which it hears no button.
- **Creases:** the host asks for 9 by 9 points. A fold is sharp only on a line of that grid, so take 2, 4 or 8 panels (`panels_on`) and draw it with `set_smooth(false)`.
- **Shade:** 1 is black and −1 white; negative shade lightens (hologram glow).
- **Cost:** every warp takes less than a quarter of a call's 200,000 fuel, the first call as any other: a module is translated when its theme is prepared. Stepping a `Cloth` takes some 120,000 of `world_step`'s fuel at 60 Hz and 210,000 after a stall, a `Wobble` some 30,000: under the default frame budget step one cloth, not one for every window.

`desktop_switch` animates virtual-desktop switches: `duration_ms` ≤600, `easing`, `style` (`slide` sideways, `cube` cube faces, `warp` stretching into distance as next desktop arrives out of it, `triptych` hinged Gothic altarpiece doors swinging open while next desktop glides forward from sanctuary nave), optional `shade` 0–1. Leaving desktop's windows stay drawn until finished; transitioning windows take no input.

The broker draws bends as small-cell meshes (API 162; cost in “The broker's GPU primitives and what they cost”). Reduce motion stops every bend; Original bends nothing; still galleries show no bend. `seeddesk-render`'s `deform_transitions_world_tests` and `deform_physics_world_tests` run the shipped modules' bends; render the broker's drawing of bends via:

```sh
make focused CMD='SEEDDESK_APP_FRAME_DIR=.artifacts/bends ./scripts/cargo.sh test -p seeddesk --all-features --lib -- --exact compositor::headless::bend_tests::a_bend_is_drawn_along_its_way_and_stands_flat_at_its_end'
```

Outputs `bend-<shape>-<step>.png` (from near far end to standing).

### Skins

Every control is drawn by the standard skin unless the theme gives its kind a recipe; no theme chooses among built-in variants.

#### Declarative `skin_recipes`

Optional top-level `skin_recipes` (`skin/recipe.rs`) maps any control `Kind` (except `lock_field`) to a declarative `SkinRecipe` evaluated through the same `Painter` trait across the desktop shell (`ScenePainter`), native applications (`Canvas`), and Mutator (`SkinPainter`), including anti-aliased polygons. Readers of a published theme drop only an unrecognized or invalid recipe per control, which then draws standard, rather than failing the theme.

- **Invariants & protection:** Original may not carry recipes. Protected surfaces (`TrustedSurface`), `lock_field`, and High Contrast mode never evaluate recipes (always keeping standard High Contrast skins). Keyboard focus outlines (for controls other than active `title_bar`s) and pointer press grounds (`Part::Ground`) are preserved regardless of what a recipe leaves out or covers; title-bar recipes stop before the window buttons.
- **Operations (`draw`):** `standard` (the standard skin), `box` (fill, edge, glow; solid, linear or radial fills; `square`, `look`, `themed`, `round`, `cut` or `scoop` corners), `edge_band`, `line`, `polygon`, `backdrop`, `icon`, `repeat` (cells along an axis), `group` (a box of its own for nested operations), `tiles` (a pattern that carries on across neighbouring controls), and a title bar's live `code`, `trace` and `sweep`.
- **Where and when:** `within` names the part the geometry is measured in: `whole`, `filled`, `thumb`, the sides and corners of a ring or frame (`top_left` … `left`), or a title bar's `head`, `foot` and `reserved`. `when` lists alternatives, each a set of states and sizes that must all hold. A `Length` sums shares of the place, logical pixels and multiples of the look's corner, edge, outline and bevel, bounded by `least`, `most`, `cap` and `floor`; colours are the control's and theme's roles or literals.
- **Parts beside `ops`:** `base` (a veil's blurred ground), `content` (how far a held button's label moves), `focus` (where the keyboard outline runs), `reserve` (the room a title bar keeps for its art) and `drop_shadow`, which a `menu_panel` alone may set to cast `elevation.widgets.menu_shadow_layers`.
- **A title bar's words come first:** `reserve` holds back ≤160 logical px, and nothing at all on a bar where the window's name would no longer fit beside the badge saying that a chat controls the window (`recipe::reserved_width`).
- **Light stays outside a ring:** a `focus_border` glow is kept off the window it surrounds, and a `capture_outline` casts none, so nothing falls on what is captured ([APPEARANCE.md](APPEARANCE.md#skins)).
- **Validation & runtime budgets:** Load-time validation bounds recipe count (≤ 64), ops (≤ 64), repeats (≤ 64), polygon vertices (≤ 64), stops, and total serialized bytes; evaluation bounds painter calls (≤ 256 per control), pattern marks (`MAX_TILED`, ≤ 4,096 per control, counted apart from those calls), evaluation steps, display-scaled slope/polygon edge tests (`Painter::density`), runs, and shaded pixels while rejecting non-finite coordinates and clamping extreme geometry.

### Theme Bundles 2.0

Optional `bundle` (`ThemeBundleSpec`, `theme/bundle.rs`) declares sidecar files, WGSL materials, and ≤1 WebAssembly module. Theme JSON stays `schema: 1` (`FILE_SCHEMA`); bundle requires `bundle_schema: 2` (`BUNDLE_SCHEMA`). Bundle-less themes omit `bundle` (unchanged read/write). `Theme::validate` refuses Original with a bundle (preserving its pixels and file).

`ThemeBundleSpec::validate` validates the whole bundle before reading files and refuses unknown fields:

- **`assets`**: ≤256 (`MAX_BUNDLE_ASSETS`), each `{id, kind, path, sha256, max_bytes}`. Per-kind limits (`BundleAssetKind::max_allowed_bytes` from `AssetDecodeBudgets::DEFAULT`): `font`/`mesh3d` 8 MiB, `svg`/`text` 1 MiB, `texture`/`normal_map`/`roughness_map` 16 MiB, `audio` 4 MiB; declared `max_bytes` sum ≤128 MiB (`MAX_BUNDLE_TOTAL_BYTES`), and `text` documents together hold ≤4 MiB (`MAX_BUNDLE_TEXT_BYTES`, 2 MiB under `STRICT_UNTRUSTED`). `text` assets must be valid UTF-8 with no NUL bytes (`validate_text_asset`) and upload no GPU texture. External repos have tighter limits (**Files**).
- **`background_image`**: optional `BundleBackgroundImage` `{asset, rotate_portrait}` referencing a `texture` asset ID in `assets` to draw as a still desktop background image (`rotate_portrait` defaults to `false`; see “Bundle background image”). Must be a decodable non-interlaced PNG. Mutually exclusive with a `living_background` material.
- **`fonts`**: optional `BundleFonts` `{interface, heading, display, monospace}` mapping typography roles to `font` asset IDs declared in `assets` (omitted when all fields are `null`). Heading and display fall back to `bundle.fonts.interface` when `typography.faces` leaves that role `original`. Each referenced file must be a parseable TrueType/OpenType font (`.ttf`, `.otf`, `.ttc`; WOFF/WOFF2 are refused) within trust budgets (`8 MiB` default, `4 MiB` `STRICT_UNTRUSTED`). Loaded via `theme::ThemeBundleFont` into a bounded process-wide LRU face cache across desktop shell, native apps (including Notepad and SeedTerm for `monospace`), Mutator, and portal fontconfig staging. Protected surfaces (`TrustedSurface`, lock screen, auth prompts, Mutator decision cards) and explicit personal font choices always ignore bundled fonts.
- **Audio samples (`BundleAssetKind::Audio`)**: `sounds` slots, `typing` keys, and `ambient.layers` may use `{"kind":"sample","asset":"<audio-asset-id>","gain":0.0..=0.5}` (plus optional `variation` and `stereo`, max gain `0.35` in stereo), validated by `Theme::validate` against `bundle.assets` (`kind == "audio"`). Install, preview, renderer prepare, and runtime verify SHA-256, trust budgets (`4 MiB` default, `2 MiB` `STRICT_UNTRUSTED`), 16-bit PCM or 32-bit IEEE float WAV framing (mono or stereo, finite samples), and `<= 3,000 ms` duration, linearly resampling to 48 kHz off the main and audio render threads (`ThemeBundleAudio` / `SampleBank`) and falling back cleanly to silence if damaged at runtime.
- **`materials`**: ≤32 (`MAX_BUNDLE_MATERIALS`) WGSL files, `{id, role, wgsl_path, sha256}` + optional `ping_pong_id`, `quality_cost`, `kept_under_reduce_motion`, `uniforms` (`[f32; 16]`, default all zeros, every float finite), `uses_clock` (default `false`; animates with shader clock when motion is allowed), `uses_pointer` (default `false`; reacts to pointer motion when motion is allowed: shaders read `mp.pointer` through the render daemon's permission gate, while built-in themes attach non-clobbering `scale: 0.0` pointer liveness bindings so all 16 author `uniforms[0..16]` stay untouched), `uses_rain` (default `false`; feeds live forecast rain `0.0`/`1.0` into `mp.env.y` via the hidden `GROUP_MATERIAL_ENV` node and wakes `living_background` clocks while raining), and `reads_screen` (default `false`; permitted only on `screen_post` and `window_effect` materials and requests `read_screen` permission; binds `MaterialInput::Backdrop` into `input0` of a `screen_post`, or what stands behind the window into `input1` of a `window_effect` — pure overlay `screen_post` shaders leave `reads_screen: false`, read no backdrop, and need only `draw_overlay`). Roles (`BundleMaterialRole`): `screen_post`, `living_background`, `window_effect`, `surface_material`, `ping_pong_sim`. Only `ping_pong_sim` names a `ping_pong_id` (each its own, from 1), and only it may add `ping_pong_format` (`rgba8` default, `rgba16f`, `rgba32f`: how its state is held; `rgba8` state is also shown as a picture, float state never is and only the passes reading it show it) and `ping_pong_scale` (finite `0.05..=1.0`, default `1.0`: its targets' share of the display each way, under the quality budget's own scale). Any other role but `window_effect` may name `read_ping_pong_id`, the `ping_pong_id` of a `ping_pong_sim` of the same bundle, which it then reads as `input0` without stepping it (the desktop's own passes and a module's alike; the role's own input, such as a `surface_material`'s backdrop, moves to `input1`); a `screen_post` reading one needs no `reads_screen` to sample `input0`, and a material denied the screen keeps every input before its first screen-reading one. Ids cannot start with `seeddesk:` (`RESERVED_MATERIAL_PREFIX`, reserved by SeedDesk). `screen_post` requires `draw_overlay` (sufficient for tint, grain, scanlines, vignette, or frame overlay); colour grading, blur, and distortion set `reads_screen: true` and require `read_screen` to sample original pixels; pointer input is separate (`read_pointer`).
- **`accent`**: optional declarative `BundleAccentSpec` for the lower-right desktop corner accent (omitted when none; bundles—including Asset Repository bundles—that omit `accent` emit no default corner emblem, frame, or plinth):
  - `emblem_asset`: optional bundle SVG asset ID (validated against `assets` as an SVG; when omitted, uses the bundle's first SVG asset if any) + `emblem_opacity` (`0.0..=1.0`, default `0.14`).
  - `frame`: optional `BundleAccentFrame` `{path, color, width}` where `path` is a standard SVG path `d` string (`M`, `L`, `H`, `V`, `Q`, `C`, `Z` and relative lowercase forms) in normalized `0..=100` unit coordinates (≤2,048 bytes, ≤128 commands), scaled to the emblem frame rect, and `width` is `0.25..=8.0` logical px (default `1.5`).
  - `plinth`: optional `BundleAccentPlinth` `{color, roughness, pointer_light}` rendering a flat-shaded 2.5D bevelled `Mesh3D` behind the emblem (`roughness` `0.0..=1.0`, default `0.7`; optional `pointer_light` colour adds a `LightSource::PointerBound` when motion is allowed, gated by the render daemon's pointer privacy rules).
- **`wasm`**: ≤1 optional `BundleWasmModule` `{path, sha256, max_fuel_per_frame, max_memory_bytes, origin, uses_pointer, deforms_windows, chrome_slots, links_controls, allowed_layers}`. Fuel: 1–2,000,000/frame (`MAX_WASM_FUEL_PER_FRAME`; use `DEFAULT_WASM_FUEL_PER_FRAME` = 500,000 without reason for more). Memory: whole 64 KiB pages ≤16 MiB (`MAX_WASM_MEMORY_BYTES`). `allowed_layers`: distinct `WasmDecorationLayer`s (`background`, `window_chrome_decoration`, `ambient_foreground`), at least one unless `deforms_windows` (default `false`) says the module bends windows (“Bending windows”) or `chrome_slots` names chrome it decorates. `chrome_slots` (default empty; distinct `panel_bar_spare`, `window_title_spare`): unused panel-bar room past the window buttons, which asks for `link_controls`, and ordinary windows' title-bar room beside their names, which asks for `react_to_windows`; neither asks for `draw_overlay` or `read_pointer`, whatever the theme is called. The module draws there with `chrome_slots()` and `ChromeSlot::emit_group` in `seeddesk-theme-sdk`, on the chrome's own depth and clipped to where the slot shows, with boxes, pictures, vector paths and meshes but no material pass ([RENDER_ENGINE.md](RENDER_ENGINE.md), “Chrome slots”). A slot's places are in its output's own logical pixels; a title-bar slot's `anchor` is its window's top left corner there, so a print meant to keep one phase across displays adds `viewport_origin()`. `links_controls` (default `false`): the module is told the bar's window buttons switching, minimising and restoring their windows (`ControlStateChanged`, the control named as the window is) without decorating the bar; a `panel_bar_spare` slot implies it. `uses_pointer` (default `false`): the module follows the pointer. A built-in theme gets `read_pointer` only through a declaration like this one, and a repository package still needs the person to grant it; without `read_pointer`, a module reads zero position and velocity and a world module receives no `PointerMoved` or `PointerButton`. `origin` (`WasmOriginPolicy`) records provenance and load eligibility ([ASSET_REPOSITORY_THEMES.md](ASSET_REPOSITORY_THEMES.md#theme-bundles-20)).
- **Ids, paths, hashes**: ids are 1–64 bytes of `[a-z0-9._-]`, starting with `[a-z0-9]`, unique per list. Paths pass `validate_relative_asset_path` (relative POSIX, ≤256 bytes, no leading `/`, `\`, control chars, or empty, `.`, or `..` segments). `sha256` is 64 lowercase hex digits matching the file hash. Only a `built_in` module may leave it out, as one compiled from the theme's own `wasm-src/lib.rs` (such as Vitrail's `themes/vitrail/wasm-src/lib.rs`) does ([RENDER_ENGINE.md](RENDER_ENGINE.md#2-crate-topology-and-verified-dependencies)).

Renderer preparation in `crates/seeddesk-render` ([RENDER_ENGINE.md](RENDER_ENGINE.md#6-safe-wgsl-materials-theme-bundles-20-and-gpu-swatch-readability)):

- **Files**: bounded reads, `sha256` checked, and header-only validated by `seeddesk-appearance`'s `theme/bundle_assets.rs` (re-exported by `vector/budgets.rs`) under `AssetDecodeBudgets` before decoding. `External` repos (`WasmTrustContext::ExternalRepository`) get `STRICT_UNTRUSTED` (half of defaults: 8 MiB texture, 1 MiB module, 128 assets, 64 MiB total, 2048 px/side), approved or not; their WASM loads only when installed and the person approved that exact module. `budgets_for_trust` in `seeddesk-appearance` is the sole budget source; install, preview, and apply share the same checks (refusing over-limit or unapproved external themes at install/preview, not only apply), removing or withdrawing any previously accepted theme/preview whose repo became external or whose approval was withdrawn or moved.
- **Materials**: parsed to `naga` IR and validated via `ShaderPolicy::theme_material()`, or `ShaderPolicy::window_effect_material()` with its larger work limit for `window_effect` (`wgsl/validate.rs`): no recursion; statically bounded loops (≤64 iterations, ≤3 deep); bind groups 0 and 1 only; no storage buffers/textures, atomics, or compute entry points; static cost ceiling feeding the quality ladder. `ShaderCompileWorker` (`wgsl/worker.rs`) compiles off the drawing thread to SPIR-V and GLSL ES 3.00; `DiskShaderCache` caches per driver. Because GLSL ES leaves out-of-range indexing/texel fetch undefined and `naga`'s GLSL writer checks neither, GLSL is emitted from a rewritten copy (`wgsl/restrict.rs`, `ShaderPolicy::restrict_gles_bounds`) clamping dynamic array/vector/matrix indices and restricting `textureLoad` to level 0 of plain 2D textures at clamped coords (else refused); Vulkan compiles WGSL via `wgpu`, which restricts bounds itself. Repo materials/emblems prepare in a short-lived render-daemon child capped at 512 MiB address space and 10 s CPU time; each emitted GPU shader text (normalised WGSL, each GLSL ES stage) ≤1 MiB, bundle total ≤16 MiB, else refused (RENDER_ENGINE.md, "Repository content is prepared in a child"). Written against `pass3d::shaders::MATERIAL_PASS_PRELUDE_WGSL` and registered in `CustomShaderRegistry`; `ping_pong_sim` reads prior frames from `PingPongPool` (≤16 sims, ≤4,194,304 px each).
- **Material inputs**: straight-alpha encoded sRGB on every tier and in FP16 mode (matching `fs_main` output). `input0`/`input1` provide: `Backdrop` = drawn content under the pass regardless of working-target storage (premultiplied, linear light in FP16); `Surface` = window colour divided by alpha when premultiplied (as Wayland buffers are); `Resource` = bundle texture texels as stored; `PingPong` = prior simulation output. Multiply by alpha in shaders only when compositing colours directly. Without `read_screen`, `load_input0`/`load_input1` read transparent in `screen_post`; without `read_pointer`, `mp.pointer` reads 0 in every material even with screen access.
- **WebAssembly module**: runs in `ThemeSandbox` (`sandbox/`, `wasmi 1.1.0` interpreter). Fuel refills before each `tick`/`on_event`, clamped to 1–2,000,000 (`MAX_FRAME_FUEL`; default `DEFAULT_FRAME_FUEL` = 500,000). Linear memory clamped to 64 KiB–16 MiB (`MEMORY_LIMIT_BYTES`); 1 instance, 1 memory, ≤4 tables of 4,096 elements. Sole import module: `seeddesk_theme_v1` (`HOST_MODULE_NAME`, frozen ABI: [RENDER_ENGINE.md §6.1](RENDER_ENGINE.md#61-frozen-seeddesk_theme_v1-webassembly-abi) — 21 base + 23 World-VM imports, 5 guest exports + `memory`, wire/error constants, and `"seeddesk_theme_v2"` evolution policy; read-only time, pointer, viewport, scale, accessibility + visual emitters; no file, network, clock, or system access); other imports are refused at instantiation. Traps or fuel exhaustion discard frame output and permanently quarantine the sandbox (`SandboxStatus::Quarantined`). Frame limits: ≤1,024 nodes (`MAX_SANDBOX_NODES`), ids ≥`SANDBOX_NODE_ID_BASE`; `emit_image_asset` names only bundle assets (found by `host_asset_id(index) -> i64`, SDK `asset_id`: the resource id of the asset the manifest declares at `index`, 0 past the end) and `emit_material_pass` only bundle materials (stepping only its `ping_pong_id`; bundles declaring none may name none), found by `host_material_id(index) -> i64` (SDK `material_id`): the shader id of the material the manifest declares at `index`, 0 past the end or where it was withheld (a `screen_post` without `draw_overlay` leaves its place empty and every later material where it was), so a module never derives ids from its theme's name. A pass starts from the material's 16 bundle `uniforms` and the module overwrites only `mp.params[0]`; a pass stepping nothing of a material with `read_ping_pong_id` reads that simulation as `input0` (world data textures follow as `input1`). Under Reduce motion module passes are dropped unless their material is `kept_under_reduce_motion` (drawn still: the renderer holds simulations and the clock reads 0); high contrast, screen effects off and exclusive planes drop them all. When a module draws a bundle material in a frame, the renderer drops the desktop's own static passes of that material for that frame, so a module-driven background is not covered and a simulation is stepped only by the module; ≤8 material passes/frame (`MAX_SANDBOX_MATERIAL_PASSES`); all drawn items across all layers must lie on the output and cover ≤6 output areas (`SANDBOX_FRAME_FILL_OUTPUTS`), dropping off-output or over-budget items. Each material pass counts `SandboxMaterial::fill_weight` = `max(declared quality_cost, ceil(validator static cost / 128))` times its pixel share (`ping_pong_scale²` for a pass stepping a simulation, else 1), at least one plain fill for a pass shown over its bounds (all but steps of float simulations), except the frame's first `background`-layer pass of a `living_background` material stepping nothing, which counts as one plain fill whatever its cost, as the desktop draws backgrounds at any cost (`COST_SCORE_PER_FILL` = 128, max `Low` quality-class score); under-declaring/omitting does not lower weight, over-declaring raises it. Strict policy's costliest shader (2,864 pts) counts 23×. Shipped materials measure: Afterglow 622 (5 fills, decl 5), Cyanotype's print 778 (7, decl 7), Marquetry 853 (7, decl 7), Concertina 622 (5, decl 5), Paper 333 & 145 (3 & 2, decl 3 & 2), Sci-Fi 907, 196, 96 & 47 (8, 2, 1 & 1, decl 8, 3, 4 & 1), Conversation Pit 454 & 131 (4 & 2, decl 4 & 2), Kintsugi 1,456, 185, 106 & 55 (12, 2, 1 & 1, decl 12, 3, 4 & 1), Vitrail 831, 200, 106 & 194 (7, 2, 1 & 2, decl 7, 3, 4 & 2), Archipelago 1,884 (15, decl 15), Lodestone 1,716 (14, decl 14), Spectrum 2,759 (22, decl 22; `Excessive` class, drawn only as a background), Tidepool 1,645 & 1,548 (13 & 13, decl 13 & 13).
- **Off-thread execution**: `ThemeModuleRunner` (`sandbox/runner.rs`, thread `seeddesk-theme-module`) runs 1 instance/output with independent memory and clock (`host_dt_ms` = that output's refresh interval). Frames draw newest finished decorations without waiting and request the next. Any instance trap quarantines the module across every display driven by that render daemon (1/GPU), dropping all instances and finished decorations so subsequent frames draw none of them, and waking every display (idle or not) via the renderer's frame wake. Without a broker frame wake, displays retain the stopped module's last decorations until damaged (RENDER_ENGINE.md §6).

**Structural separation from host UI and input:** the host interface emits only `Group`, `SdfBox`, `Image`, `MaterialPass`, `Mesh3D`, and—for world modules during `world_render_output`—strictly `background`-only decorative `GlyphRun` lines (no `ShownLine`, `ShownTextMeta`, or `ControlAnchorNode`; capped at 256 nodes, 4,096 chars, 512 B/line, and 6–144 px), delivers no input to per-output modules, and runs `sanitize_decorations` (`sandbox/anti_spoof.rs`) every frame. It strips nodes below the sandbox id range, `GlyphRun` outside `background` (or carrying `shown_line`, empty glyphs, out-of-range font sizes, or exceeding the per-frame background text node/char caps), `ControlAnchorNode`, `ExternalSurface`, `BackdropBlur`, nodes carrying `shown_text` or a control anchor, and nodes on undeclared layers, plus any `window_chrome_decoration`/`ambient_foreground` node whose world bounds touch a `HostProtectedZones` rect (and resulting empty groups). `HostProtectedZones::from_scene_tree` registers host `GlyphRun`s (with `ShownLine`) as host text, control anchors as control hit areas, and `ExternalSurface`s as client windows; the renderer (`frame_protected_zones` in `server.rs`) adds live surfaces—app windows and popups (including Mutator approval cards/dialogs) as client windows, panels and overlays as system overlays (`ProtectedZoneKind`); only wallpaper inlays below windows remain open. Zones re-check every frame so moved windows stay uncovered; `background` nodes stay behind host surfaces. For external Asset Repository themes, the render daemon pauses the module, suppresses all its decorations and custom materials on any output showing a marked dialog, card, private field, or On-screen Keyboard, and withholds pointer input on every display while any is present; built-in themes keep running and reading the pointer on those non-exclusive surfaces ([RENDER_ENGINE.md](RENDER_ENGINE.md#8-what-the-render-engine-does-today)). Under `SandboxPlanePolicy::ExclusiveLock` (broker `ScenePlane::Exclusive`: lock screen, consent questions, portal picker), no module code runs and nothing draws. The administrator prompt stays on the modal plane so recordings continue: the desktop marks every display's curtain with `seeddesk_scene::AUTHENTICATION_CONTROL_ROLE`, so every theme (built-in and external alike) pauses its module, drops its decorations, bundle passes, screen effect, and particles, and loses pointer input. These checks enforce structural/geometric separation, not visual inspection; pixel-level imitation via `Image`, `SdfBox`, `Mesh3D`, or `MaterialPass` in unoccupied space or `background` cannot be prevented by geometry checks alone and relies on repository trust and review.

**Settings overrides on bundle materials:** High contrast and the render daemon's `screen_effects_off` strip all custom `MaterialPass` nodes and stop ping-pong simulations (`AccessibilityOverrides::strips_node`, `QualityBudget::apply_accessibility`). Reduce motion freezes material clocks at 0 and holds each simulation's current frame. With the Settings switch Screen effects off, the desktop omits bundle scene nodes. Modules follow separate rules: [What stops a theme's own program](#what-stops-a-themes-own-program).

**Atomic per-output staging in `RendererServer`:** `theme_bundle` prepares off-frame: `ThemeBundleLoader` validates the theme, reads/checks files, batch-compiles materials, verifies module origin against `WasmTrustContext`, instantiates the sandbox, and runs `evaluate_theme_readability_with_materials` over declared palette pairs, through its `screen_post` materials and on its `living_background` grounds, with High contrast off and on (its other WGSL materials and WASM drawing are not rendered by that check in ordinary mode, and High contrast strips them; living-background specks, arbitrary wallpapers, blurred windows, and third-party toolkits are also unmeasured), refusing per “Readability”. Any failure leaves the running desktop untouched. `AtomicThemeSwitcher` stages the bundle; `RendererServer` commits materials and textures atomically on each output's next presented frame (installs new and removes old, or rolls back leaving the previous bundle intact). Single-vblank atomicity applies only to `RendererServer`'s bundle materials and textures per output; displays with independent refresh phases, client windows, GTK CSS, cursors, and fonts update asynchronously.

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
- Mutator, applications, and the broker's fallback path draw through JSON themes with their own renderers; themes can package custom fonts (`bundle.fonts`, `BundleAssetKind::Font`) and WAV sound clips (`Sound::Sample`, `BundleAssetKind::Audio`) identically for built-in and Asset Repository themes, while custom shader/WASM rendering remains on `RendererServer`.

## Built-in effects

Selecting a shipped theme activates its effects directly (no permission manifest, Settings prompt, repository watch, or saved decision). Set the display to the built-in background to see a background world; protected surfaces always take precedence, and how a theme's own program answers Reduce motion and screen effects is its own choice ([What stops it](#what-stops-a-themes-own-program)).

`built_in_effects` in `src/compositor/applications/repository_listing.rs` derives required desktop operations and bundle permissions automatically from each compiled `SHIPPED` manifest via `Theme::required_built_in_permissions()`—no theme names are listed in Rust. The broker takes identity from `SHIPPED`; desktop and renderer verify their embedded bytes before using those inputs (e.g., Vitrail uses its own sandboxed program, overlay, and pointer input without reading screen pixels). A gallery draft with different bytes cannot inherit those inputs.

For [repository packages](ASSET_REPOSITORY_THEMES.md#requesting-theme-permissions) only, the review button in Appearance opens the protected Asset Repositories page at the package's requests, where each permission can be granted and withdrawn separately; leave the protected page to see the effect.
## Skins

A skin draws one control kind from geometry, `State`, family-role `Look`, and theme through `Painter` (implemented by shell, app canvas, and Mutator; one painter serves all). Adapter paths and lowering: [APPEARANCE.md](APPEARANCE.md#skins).

### The catalogue

`Kind::ALL` in `skin.rs` lists the kinds. A theme draws any of them but `lock_field` by its own recipe (“Declarative `skin_recipes`”); everything else is drawn by `standard`, or by an application surface's house variant (below):

| Kind | Surface | Consumers |
| --- | --- | --- |
| `button` | Push button | shell/apps/Mutator |
| `field` | Text field | shell/apps/Mutator |
| `check_box` | Selection box/tick | shell/apps/Mutator |
| `switch` | On/off | apps/Mutator |
| `slider` | Track/handle | apps |
| `tab` | Tab | shell/apps/Mutator |
| `scrollbar` | Track/thumb | shell/apps/Mutator |
| `progress` | Reading/held Enter | shell/apps/Mutator |
| `menu_panel` | Menu plate | shell/apps/Mutator |
| `menu_item` | Row/marker/separator | shell/apps/Mutator |
| `dialog` | Dialog slab | shell/apps/Mutator |
| `tooltip` | Tooltip | shell/apps/Mutator |
| `card` | List/panel item | shell/apps/Mutator |
| `title_bar` | Window chrome | shell/Mutator |
| `title_button` | Title-bar controls | shell/Mutator |
| `focus_border` | Window/keyboard ring | shell |
| `bar`, `bar_button` | Desktop bar/its buttons | shell |
| `notification` | Notification card | shell |
| `popup` | Transient panel/notice | shell/apps/Mutator |
| `lock_field` | Passphrase field (always standard) | shell |
| `chat_bubble` | Conversation | Mutator |
| `veil` | Dim past the active tool | shell |
| `curtain` | Opaque lock/shutdown/authentication sheet | shell |
| `capture_outline` | Outline skin (live selections and recordings use Original) | shell |

- **`bevelled` house variant:** Raised/sunken square faces using look bevel tones or `shared_bevel_light`/`shadow`/`depth`, offered for `button`, `field`, `tab`, `menu_panel`, `card`, `scrollbar`, `dialog` and `tooltip` (`Kind::variants`). No theme chooses it: an application's surface asks for it as its house variant (`Look::house(BEVELLED)`, as Task Manager and Hardware Inspector do). Bevelled buttons inset the outline inside the bevel with a gap so keyboard focus stays visible, and bevelled fields keep the extra keyboard line while hover alone draws a fine rule; labels and hit bounds stay in place.
- **Keyboard outlines:** Non-Original themes widen a 1 px keyboard outline inwards to 2 px in high contrast or when focus/resting inks differ by <3:1 (shared app buttons, segmented rows, outlined fields, check boxes, switches). Standard radio rings gain 1 px, starting thinner at small sizes to keep the dot separate. Dividers stop short of outlines (including bevelled buttons' inset outline) for distinct joins. For cut and mixed corners, the app canvas applies high contrast to outline and face separately before smoothing their shared edge.
- **Veils & curtains:** High contrast uses plain veils/curtains. Protected surfaces always use built-in curtain and field skins.
- **Live title bars:** a `title_bar` recipe's `code`, `trace` and `sweep` read `skin::TitleLive`, fed by `desktop/title_bar_live.rs`: the window code, a 12-sample trace of the window's screen frame rate (tallest bar = that screen's refresh rate) from the broker's 1/s `Frames` report with no wake-up of its own (the desktop knows no per-window frame rate or processor time), and a line of light crossing once for 0.9 s when the window takes keyboard focus (frames requested only while crossing; omitted under Reduce motion and high contrast). Title-bar art draws on desktop window chrome only; Mutator strips stay standard.

### How a variant is chosen

`Kind::variant_for` answers `standard` for a kind the theme draws by a recipe (also where the recipe is not evaluated), else the surface's `Look::house` variant when the kind offers it, else `standard`. `Kind::draws_standard` asks whether a control is drawn plainly, with no recipe of the theme drawing it.

### When a skin recipe is the right tool

Use data first (colors, corners, edges, shadows/glows, faces, icons, motion), then a [recipe](#declarative-skin_recipes), which needs no code and works in repository themes too. Standard skin code changes reach every theme including Original, which must stay unchanged.

### Writing a new house variant

Only an application surface's own look needs one. Survey `crates/seeddesk-appearance/src/appearance/skin` with `sibling_changes.py` before changing the shared module, then:

1. Add a documented `pub const` beside `BEVELLED` in `skin.rs`.
2. Offer it after `standard` in each applicable `Kind::variants` list.
3. Add arms in `controls.rs`, `surfaces.rs`, `windows.rs`, or `covers.rs` (`bevelled.rs` models cross-kind variants). Draw only via `Painter` fill/shaped/stroke/text/image/icon/gradient/glow/backdrop/outline; call `part` for ground/state/edge/mark/label so high contrast works; multiply authored lengths by `painter.unit()`; use `Look`/theme colors, never literals; decorative variants draw standard under `high_contrast()`.
4. In `skin/tests.rs`, test distinct art and inspect ops through `Recording` (flagged deterministic tests—require Flake Gate before acceptance).
5. Ask for it from the surface's `Look::house` and inspect it in the gallery.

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
- **High contrast & effects**: High-contrast measurements match scheme polarity and presentation—glyphs as text (`Shown::Glyph`), cuts in signs as area vs edge (`Shown::Cut`), pointer unchanged (`Shown::Kept`). The rendered check measures every pair/cue through the theme's `screen_post` materials at their worst moving/still point (lower ratio counts); high contrast removes them.
- **Rendered pixel check**: While the appearance checker calculates drawn colors, `seeddesk_render::evaluate_theme_readability` and `evaluate_theme_readability_with_materials` (`crates/seeddesk-render/src/theme_readability.rs`) enforce the same pairs, needs, presentations, probe points, and moments by rendering swatches via `SceneRenderer` and measuring pixel WCAG 2.1 contrast—each ground over what lies under it, through the theme's `ScreenPost` WGSL materials, and on the darkest/lightest grounds its `LivingBackground` WGSL material renders with `ground_only` (`mp.env.z = 1.0`)—setting High contrast as asked and restoring renderer overrides and custom shaders afterwards. `every_shipped_theme_renders_every_pair_readable_with_high_contrast_off_and_on` measures every shipped theme on CPU tier (no GPU needed). Preparing a bundled theme renders both high-contrast off and on reports (including its compiled bundle `ScreenPost` and `LivingBackground` materials) before staging: a high-contrast shortfall refuses any theme; an ordinary shortfall refuses only SeedDesk's own themes (`ThemeReadabilityReport::reads`).
- **Chains & zero-excuse policy**: Chained pairs multiply needs when the middle role's luminance lies between ground and ink; the checker reports ends/ratios/solvability beside a shortfall—split an impossible role or reverse polarity, never restore an unsolvable chain. Every theme must have zero high-contrast shortfalls; every shipped theme must also have zero ordinary shortfalls and keep status/declared color sets apart. No excused pairs: fix colors, never narrow declarations, lower needs, or omit roles. Failure names theme, role paths, actual/required ratio, and high contrast when applicable. New roles get values in every shipped theme in the same change; text/mark/selection roles declare every ground they use.

## Shipped themes write their own look down

Original alone is drawn by what the engine knows. Every other shipped theme writes in its own file what it looks like and does, through the fields any repository theme may use: `skin_recipes`, scene `timeline`s, `icons.pointer.pack`, reaction and personality `recipe`s, `particles.sprites` with `custom_sprite`, and its bundle's materials and module. `theme/architecture_tests.rs` refuses a shipped theme whose published form loses any of it (`a_published_shipped_theme_keeps_every_layer_it_writes_down`) and engine source naming a shipped theme (`no_engine_source_names_a_shipped_theme`). Every shipped theme file stays within the 512 KiB a repository theme may have (`repository::MAX_THEME_BYTES`).

### Upgrading external legacy themes (`seeddesk-theme-convert`)

`seeddesk-theme-convert` (`crates/seeddesk-ui/src/bin/seeddesk-theme-convert.rs`, library `seeddesk_appearance::theme_convert`) upgrades an external or Asset Repository `theme.json` written for an older SeedDesk, whose retired fields this one refuses, into a self-contained Theme Bundle 2.0 + declarative JSON manifest. Conversion is driven strictly by legacy field values (never by `theme.name`), refuses `original`, preserves any pre-existing custom declarative layers and `bundle` fields (`assets`, `materials`, `wasm`, `accent`, `background_image`, `fonts`), is idempotent on repeat runs, and validates every emitted manifest with `Theme::parse`, `Theme::validate`, `MAX_THEME_BYTES` (falling back to compact JSON when pretty-printed output exceeds 512 KiB), and high-contrast readability checks before writing.

```sh
./scripts/cargo.sh build -p seeddesk-ui --bin seeddesk-theme-convert --locked
./target/debug/seeddesk-theme-convert \
  --input path/to/theme.json --output-dir path/to/upgraded-theme \
  [--dry-run] [--force]
```

- **First, what has no declarative form:** it warns about and removes the 15 host reactive backgrounds (`wave_field`, `flow_print`, `dimensions`, `route`, `puppet`, `optics`, `contours`, `braid`, `strings`, `granular`, `growth`, `flock`, `inlay`, `magnetism`, `photogram`), `kinegram`, `reactions.mechanism`, `motion.window_drag`, `motion.window_fabric`, `motion.window_concertina`, and every `motion.*.deform`. Each needs a WebAssembly module of the theme's own (“Bending windows”, “Theme Bundles 2.0”).
- **Then it converts:**
  - `skins.<kind>` (all 14 old variants / 57 `(kind, variant)` pairs, skipping protected `lock_field` and pairs the kind never offered) → `skin_recipes.<kind>`
  - `icons.pointer.shapes` (`angular`, `cathedral`) → `icons.pointer.pack`
  - `reactions.notification.style` (all 4 styles) and `reactions.{mutator,desktop}.*.act` (all 8 acts) → declarative `recipe`
  - `scenes.*.name` (all 10 old scenes) → `scenes.*.timeline`
  - `particles` emitters with `sprite: "prism"` → `particles.sprites` + `custom_sprite`
  - `living_background` (`starfield`, `desk_light`, `lava`, `lagoon`, `kintsugi`, `vitrail`), `effect` (static `scanlines`, `vignette`, `cathedral`), and `motion.*.effect` (lit `burn`, `wipe`, `hologram`, `slices`, `glitch`, `materialise`, `fold`, `prism`) → `bundle.materials` entries with exact SHA-256 digests and `materials/<id>.wgsl` sidecar files.
- **Then it always removes the retired fields:** `skins`, `icons.pointer.shapes`, reaction `style`/`act`, and scene `name`; a converted `prism` emitter's `sprite` becomes `dot` beside its `custom_sprite`. A personality or reaction left without a `recipe`, or a scene without a `timeline`, is dropped with a warning. What remains of `effect` or `living_background` (screen layers without a WGSL counterpart — `grain`, `aberration`, `crt`, `sweep`, rolling `scanlines` with `speed > 0` — or an unknown background) is removed with a warning to author a bundle material instead.
- **`ScreenPost` permission:** Converted `ScreenPost` materials of an Asset Repository theme need `permissions = ["draw_overlay"]` in `seeddesk-asset.toml` (otherwise the daemon drops `ScreenPost` passes); the converter warns whenever it converts one.
- **`motion.*.effect`:** `seeddesk-theme-convert` always converts supported `motion.*.effect` entries into bundle `window_effect` WGSL materials (`effect_material`) and removes every `motion.*.effect` key from the output manifest (the `--strip-legacy` flag is retired). A plain unlit `burn` (`spread`/`flame`/`smoke`/`shimmer`/`ash`/`brown` all `0` or omitted), which the shipped fire shader does not draw, is also removed with a warning to author a custom `window_effect` WGSL material so the upgraded manifest parses cleanly under `Theme::parse`.
- **Bundle sidecars & safety flags:** When upgrading an already-bundled theme, the CLI verifies (no symlinks, bounded size, exact SHA-256) and copies pre-existing declared `bundle` sidecar files (`assets`, `materials`, `wasm`) found beside `--input` into `--output-dir`, failing cleanly if a declared sidecar is missing or mismatched. Rejects symbolic links (including trailing-slash paths and symlinked ancestor components in `--output-dir`), non-regular inputs (including FIFOs via `O_NOFOLLOW | O_NONBLOCK`), inputs over 512 KiB, path traversal or symlink components in sidecar paths, and non-empty `--output-dir` unless `--force` is passed. `--help` prints usage and exits `0`; `--dry-run` validates and prints the conversion report without creating or modifying files. Writes `theme.json` and sidecars atomically.

## What every theme is held to

Themes declare no skipped accessibility rules; SeedDesk promises nothing about another theme's ordinary contrast, color separation, or flashing (unverifiable across all animations; no operating system guarantees them for third-party themes). What holds for every theme (shipped or asset repository):

- `repository::validate_theme` (installation, `seeddesk-theme-check`, gate theme checks) refuses unmeasurable pairs and every high-contrast shortfall at every daylight step (`readability::high_contrast_problems`), not ordinary contrast or close status/set colors.
- Fixed, silent library bounds: flash halves ≥170 ms, multi-pulse reaction pulses ≥340 ms, reaction and personality recipes played through beforehand and refused if they flash, particle tumbling ≤1.5/s (limits flashing without claiming a complete WCAG 2.3.1 guarantee).
- High contrast, Reduce motion, Screen effects off, and Ctrl+Alt+Shift+E override every theme; of these settings, only High contrast stops a theme's own program ([What stops it](#what-stops-a-themes-own-program)). Settings applies a theme without asking first.
- Bundles stay within validated limits (“Theme Bundles 2.0”); materials pass `ShaderPolicy::theme_material()` (`window_effect_material()` for window effects); WebAssembly modules load only under their origin rules. Structural checks keep the module off `ScenePlane::Exclusive` (lock screen or another exclusive surface), never show its drawing over a credential prompt, deliver no input to per-output modules, restrict `GlyphRun` strictly to decorative `background` lines (no `ShownLine`, `ShownTextMeta`, or `ControlAnchorNode`, with hard node/char/size caps) while forbidding `GlyphRun` on foreground and chrome layers, disallow `ControlAnchorNode`, `ExternalSurface`, `BackdropBlur`, `shown_text`, and control anchors everywhere, and strip `window_chrome_decoration`/`ambient_foreground` nodes intersecting `HostProtectedZones` (host text, controls, client windows/Mutator cards/dialogs, system overlays). Geometry checks alone do not prevent pixel-level visual imitation via `Image`, `SdfBox`, `Mesh3D`, or `MaterialPass` in unoccupied space or on the `background` layer; that boundary relies on repository trust and review.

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
- **Bundled theme fonts (`bundle.fonts`)**: Any shipped or Asset Repository theme may ship its own TrueType/OpenType font files as `BundleAssetKind::Font` bundle assets and map `interface`, `heading`, `display`, and `monospace` in `bundle.fonts` without modifying Rust engine code or adding faces to `Face`. Verified files load through `theme::ThemeBundleFont` (checking relative path, `budgets_for_trust`, SHA-256, and SFNT parsing) into a bounded LRU cache (`MAX_CACHED_BUNDLE_FONTS = 16`, `32 MiB`) shared by desktop shell, `seeddesk-app-drawing`, Mutator, Notepad, and SeedTerm, and stage atomically to `~/.local/share/fonts/SeedDesk-<digest>/` under sanitized filenames with sanitized OpenType family names for GTK/foreign apps. Protected surfaces (`TrustedSurface`) and explicit personal font overrides always ignore bundled fonts; damaged/missing files fall back cleanly to `typography.faces` / `Original`.
- **Host installation**: Desktop installs both built-in theme fonts and verified `bundle.fonts` for other programs under `~/.local/share/fonts/SeedDesk-<digest>/` (publication/cleanup: [APPEARANCE.md](APPEARANCE.md#the-themes-faces-for-other-programs)).

## The broker's GPU primitives and what they cost

`DesktopAppearance.gpu_scene` supports per-corner shaped boxes, gradients, inside borders, shadows/glows, blur/tint, window opacity/scale/translation, and full-screen effects ([HOT_RELOAD.md](HOT_RELOAD.md#gpu-scene-primitives-desktop-api-81), [APPEARANCE.md](APPEARANCE.md#generic-gpu-drawing)). Builders/references live in `crates/seeddesk-core/src/scene_primitives/`; skin painters lower operations. Plain boxes retain the solid path (Original gains no GPU boxes).

- **Limits**: ≤1,024 boxes, 32 backdrop regions, 1,024 transforms; boxes ≤16,384 logical px/side; corners/borders ≤half shortest side; blur/offset ≤128 logical px; 32,768 scene elements/display. Invalid declarations preserve the standing one.
- **Clipping**: Interleaved boxes clip to ≤16 disjoint pieces/display. Excessive/overlapping clips, `ClippedSkinScope`, and compositions lacking lower art use cached CPU art (glows/shadows there can consume many scene elements).
- **Window effects & morph crops (API 195)**: bundle `window_effect` WGSL materials run on the render daemon; morphs carry native `WindowMorphCrop` applied as desktop-space clip rectangles on the daemon (plus `SurfaceWindowChrome::{clip, opacity}` at renderer minor 22) and physical-pixel geometric cropping on broker GLES fallbacks (no broker GLSL window-effect programs).
- **Particles (API 161; custom sprites API 192)**: ≤32 emitters, ≤1,024 live particles/scene, ≤256/emitter, ≤16 custom sprite `64×64` RGBA8 bitmaps (warmed on theme adoption and deduplicated per daemon session via `SDP2` minor 16). Each live particle draws one small quad every refresh while any lives, damaging only previous/current rects; nothing is drawn or owed once the last dies. `shell.themed-scenes` draws each theme's `particles-every-event` (all events sustained) beside `desk-still`; individual events start finite emitters damaging only their rects. Hardware cost is unmeasured.
- **Backdrop blur**: One placed frosted backdrop per display/composition (adjacent alike pieces join); additional/over-budget blur becomes tint, high contrast plain dim. Outside compositions, blur requires no lower shell-art overlap. Changed background behind blur requires composition + two blur passes; otherwise broker caches finished blur (reused on foreground hover/pointer/clip changes), counted by `backdrop_blurs`/`backdrop_blurs_kept`. Hardware cost is unmeasured; changing programs behind a frosted veil can leave software-rendered sessions at a few frames/s—explain this when showing the person (still galleries cannot show it).
- **Bent windows/runs**: Mesh targeting 12-physical-px cells, capped at 64 cells/side (~8,000 triangles/surface full-screen), redrawn whole each frame its bend moves, lattice interpolated on CPU. Settled wobbles/switches need no animation wakeups. Opt-in workload `compositor::headless::bend_tests::render_bent_windows` prints `BEND_RENDER` frame timings for a large window standing, moved, and bent.
- **Heavy-theme measurement**:
  ```sh
  make focused CMD='SEEDDESK_SHELL_THEMES=original,<name> python3 scripts/performance.py run --select shell.themed-scenes --scales 1 2 --samples 3 --timeout 600 --build-timeout 1800 --exploratory --output .artifacts/themed-shell/report.json'
  python3 performance/themed_shell.py summarize .artifacts/themed-shell/report.json
  ```
  Selectors: shipped themes and diagnostic `heavy`. Compare requested/emitted art and fallbacks; lost detail requires softening the theme rather than accepting downgrade. Pool job sandboxes do not mount the broker's host contention record, so `--exploratory` keeps exit 0 for detail/budget checks and chained commands with `comparable: false`. Timings from busy software rendering are exploratory, not hardware latency.

## Third-party programs

State toolkit limits plainly; details and upstream references: [APPEARANCE.md](APPEARANCE.md#third-party-applications).

- Private portals publish live scheme/accent and Reduce motion.
- Non-Original themes give plain GTK 3/4 generated Adwaita-based colors, shape/focus roles, and fonts (cut corners become square; skins cannot be CSS).
- Theme fonts install for fontconfig; generated Xcursor follows the pointer.
- Other toolkits choose which published settings to consume; never assume the full palette, shapes, or skins.

## Apps in asset repositories

Shared app controls already consume widgets roles/skins. Preserve app-local Original literals and map non-Original looks to meaningful shared roles:

- Use `seeddesk_app_commons::theme::own_role(original, |theme| …)` for colors and `own` for other values (Original must draw the literal exactly).
- App tests call actual `role_` functions inside `own_colours::assert_readable`, declaring every own color on every ground (including shared rest/hover/held/chosen states) across every shipped theme and `original-mapped`. New themes join automatically; asset-repository candidate themes are measured with high contrast on only.
- Theme mappings name `@app-tests-of-seeddesk-app-commons`. Find own-color tests via `rg own_colours` in configured read-only clones; diagnose via `make focused CMD='make job ID=tests-app-<id> ONLY=<full-test-path>'` (`make gate-info` names pending jobs). Failure only under the new theme is a palette defect; `original-mapped` failure is an app mapping defect.
- Hints use readable muted text, never disabled. Text on a face uses declared text for that face, never edge/status-mark color. Warning words use `shared_locked`, declared on lists/panels. Content keeps its colors; adjust only for theme grounds via `own`/scheme while preserving Original literals.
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

Add full-size detail shots changed beyond those tiles and high-contrast pictures for light themes; explain any missing tiles. State references/design choices, blur/moving-effect costs, and meaningful choices with your recommendation. Explain that gallery pictures show nothing of the theme's bundle materials or module (screen effects, living background, background world); judge those under Try.

## Handing it over

Run `make fmt`, commit, required Flake Gate for flagged tests, then final clean-commit `make check`. Theme mappings select shared tests, surface builds, and gallery checks. Read the actual offer—never infer it from file paths.

- Theme changes outside the stable closure can offer **Build preview**, then **Try this version**.
- Broker/protocol changes offer **Merge untested** and need **Restart SeedDesk** after landing.
- A desktop handshake mismatch disables Try with its reason: restart to preview, or hold **Shift** for **Merge untested**.
- Coordinator children follow their assigned gate mode and return work with `report_to_coordinator`; the coordinator earns the offer.

A Settings window opened after Try lists the new theme; the person selects and Applies it, pushing published roles to running programs including Mutator. New recipe operations require builds that can read them (older running programs draw a control whose recipe they cannot read standard). App previews affect future launches, not running instances. After landing, it remains a normal theme choice and Original remains available.

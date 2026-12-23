# Themes in Asset Repositories

Asset Repositories hold apps, data themes, or both (added on Settings' **Asset Repositories** page). Repository identities, storage paths, holds, worktrees, and landing follow [ASSET_REPOSITORIES.md](ASSET_REPOSITORIES.md).

## Packages

A non-hidden top-level directory declares an app (`seeddesk-app.toml`) or an asset (`seeddesk-asset.toml`); declaring both is refused. Required layout and manifest:

```text
<theme-id>/
    seeddesk-asset.toml
    theme.json
    TestJobDefinitions.json
    tjm.json
```

```toml
schema = 1
kind = "theme"
file = "theme.json"
```

- Local `<theme-id>`: starts with a lowercase letter; contains only lowercase letters, digits, and dashes; at most 64 bytes; must match `theme.json`'s `name`.
- Declared `file` must be a regular file inside the package at a normalized relative path.
- Refused: absolute paths, traversal, symlink escapes, unknown fields, and unsupported schemas or kinds.
- Discovery retains per-package errors without hiding valid packages.

### Requesting theme permissions

Only Asset Repository packages request permissions (including co-developed packages and previews). A package named after a [built-in theme](THEMING.md#built-in-effects) uses its own repository-qualified reference and cannot inherit built-in effects.

The optional `permissions` array in `seeddesk-asset.toml` declares individual package requests (e.g., `permissions = ["run_module", "read_pointer"]`):

| Name | Requested operation |
| --- | --- |
| `run_module` | Run the theme's WebAssembly program in the sandbox |
| `draw_overlay` | Draw theme decorations above windows |
| `read_screen` | Sample permitted screen pixels |
| `read_pointer` | Use pointer position and velocity |
| `react_to_windows` | Let the theme's module decorate ordinary windows' title-bar room (`window_title_spare`) |
| `deform_windows` | Let the theme's world module bend windows (`bundle.wasm.deforms_windows`) |
| `link_controls` | Let the theme's module decorate the panel bar's spare room and hear its window buttons (`panel_bar_spare`, `links_controls`) |

- `deform_windows` lets the theme's world module bend windows, which the module declares with `deforms_windows`. Without the grant the broker asks it to bend nothing and the render daemon never asks its `eval_window_lattice`, whatever the manifest declares. A module that bends windows as they are dragged also declares `uses_pointer` and asks for `read_pointer`, without which it hears no button.
- The other two desktop permissions (`react_to_windows`, `link_controls`) serve only a theme program's chrome slots; neither gives a program the pointer, the screen or a layer above windows. A module's `bundle.wasm.chrome_slots` asks for them: `window_title_spare` (title-bar room beside ordinary windows' names) needs `react_to_windows`, and `panel_bar_spare` (the panel bar's spare room) or `links_controls` (being told the bar's buttons switching their windows) needs `link_controls`. Without the grant the module is handed no such slot and told no control, whatever its manifest declares.
- Outside the bundle, nothing else in `theme.json` needs a request: transitions, desktop switches, particles, and pointer decorations come from SeedDesk's library and stay within its limits even when bending a window, drawing above windows, or following the pointer.
- Each name may occur once; unknown names and non-string entries invalidate the package. Omitting `permissions` and writing `permissions = []` both request nothing.
- Inspection, installation, and preview share one manifest reader. Inspection records requests separately from module digest and material inventory even when no module is read. Installed catalogue and retained preview carry requests alongside the exact theme file digest; neither installation nor preview writes a permission decision.

### Recording a decision

- Settings offers only repository requests; selecting a built-in theme never needs a decision. On reading a schema-1 file, SeedDesk validates the entire record, discards obsolete built-in decisions, and retains the revision and repository choices; the next save writes only repository choices.
- Decisions live in `~/.config/seeddesk/theme-permissions.json`, read via `seeddesk_asset_approvals::theme_permissions`.
- Consumers must reconstruct the request from the verified theme and current source info; the copy in a saved decision only identifies what the person reviewed.
- Absent decisions and explicit refusals both allow nothing; only an absent decision needs a new question.
- Must match the entire request: local theme ID, requested permission set, and source:
  - Every source includes the SHA-256 of the exact theme file.
  - Installations also bind repository, its trust, and exact commit; external installations also bind approval time.
  - Previews have a separate decision bound to owner, repository, and commit.
- Replacing a decision supersedes the prior version in that slot; a new request never inherits a subset of an earlier answer. Repository approval, the legacy sight file, and automatic merges create no individual grants.
- Write via `seeddesk_asset_repositories::approvals::set_theme_permissions` with the displayed snapshot: it verifies snapshot and revision under the configuration lock, rejects stale changes, and replaces the private file atomically. Damaged or unsupported records remain untouched and grant nothing. Withdrawal can still be recorded when the theme source is unavailable.
- Settings' protected Asset Repositories page identifies each package by checked repository and theme IDs, version, and (for a preview) owning chat:
  - For a new grant, Settings asks the desktop to confirm the person made the key or pointer press (pointer press also needs release on the same choice); a different request or focus loss cancels the choice. Unconfirmed presses grant nothing, and app calls cannot grant permissions. Withdrawal needs no check.
  - Before adding a permission, Settings takes the installation lock without waiting and re-checks catalogue and approvals; a busy installation or changed request requires a fresh choice.
  - Saved decisions outside the current catalogue (including an installation hidden by a preview) offer withdrawal only.

## Theme references

- Built-ins keep names like `original` and `paper`. Repository selections use `repository:<repository-name>:<theme-id>`, at most 192 bytes.
- Use the shared appearance reference parser and constructor; never concatenate unchecked names.
- Source files keep local names; resolved and published themes use qualified references without changing the published schema.
- Original remains the immutable built-in fallback and cannot be replaced by a repository package.

## Installed catalogue and preview overlay

`appearance::theme::repository` owns catalogue types, validation, encoding, paths, cached snapshots, and reference resolution. The Mutator installer publishes under the repository installation lock; the UI crate depends on neither repository maintenance nor core.

`~/.local/share/seeddesk/asset-themes/catalog.json`:

```json
{
  "schema": 1,
  "themes": [{
    "repository": "our-assets",
    "id": "warm-paper",
    "commit": "<40 lowercase hexadecimal digits>",
    "theme": "<the complete theme JSON object, not a string>"
  }]
}
```

- Packages requesting extra permissions add a `request` object: `source_sha256` (original bytes pre-parse), four required bundle booleans (`run_module`, `draw_overlay`, `read_screen`, `read_pointer`), and three optional desktop booleans written only when requested (missing = no request, preserving existing entries). Older entries and packages without requests omit `request`.
- Previews carry their `owner` through catalogue projection, including when only `owner` changed.
- Readers drop requests while catalogue, preview, or repository list is unreadable, even when still displaying the previous theme.
- Validate source themes with the shared parser, role bounds, and high-contrast readability check: resolve their own accent and check at every daylight step (`readability::high_contrast_problems`), refusing if any declared pair falls short with high contrast on. Ordinary contrast and colour separation are the theme's own design and are not refused; `accessibility_opt_outs` is refused as an unknown field. Flash, pulse, particle, and screen-effect speeds stay within library bounds ([THEMING.md](THEMING.md)).
- Runtime reads avoid costly readability checks in drawing paths, adopt whole snapshots, and keep the last valid snapshot after malformed replacements. A missing catalogue contributes no installed themes; built-ins remain available.
- Limits checked before excessive reads or allocation:

| Input | Limit |
| --- | --- |
| Manifest | 64 KiB |
| Source theme | 512 KiB |
| Catalogue or preview | 32 MiB |
| Repository themes per catalogue | 128 |

- Verify identifiers, commits, counts, and uniqueness before publication. Poll and watch outside drawing and hit testing; do not reparse unchanged catalogues.
- Adjacent `preview.json` holds `ThemePreview` (`schema`, exact 32-character chat `owner`, replacement `themes`, qualified `removed` references): changes only those references, preserving unrelated installed themes. Teardown removes only that owner's overlay, never a newer preview; catalogue updates leave it intact.

## Installation and live appearance

- A separate theme installer processes committed snapshots, atomically publishes complete catalogues, and records each theme's last valid source commit; failed updates retain last valid data and report why.
- Removed manifests remove their themes; removing a configured repository removes its themes before retiring its clone. Theme installation holds the clone independently of app holds.
- Settings displays attribution and swatches and acts on stable references, never catalogue indexes. Applying uses the appearance service; changed selected theme data republishes even without a preference revision change, updating running apps, Mutator, GTK appearance, cursor, motion, sounds, and screen effects.
- Unavailable selections draw as Original while preserving the saved reference and showing a recovery warning; last valid data keeps bad updates usable.
- `CatalogueCache` follows the person's repository list: installed themes of unlisted repositories are not offered (selections draw as Original) before the installer removes them, while `installed()` still returns the whole catalogue. An unreadable list withholds nothing; no list lists none.

## Validation, previews and landing

`TestJobDefinitions.json` must contain only the root asset template:

```json
{"standard_jobs": {"kind": "theme"}}
```

Declaring custom `jobs` or `groups` is refused by the Python model (`expanded_asset_document`), SDScheduler's `readJobs`, and Mutator's `expanded_theme`; its only job is SeedDesk's own checker, so a theme-only repository runs no command it wrote.

Obtain the exact repository-qualified job name (`check-theme-warm-paper-<16 hexadecimal digits>`):

```sh
python3 /path/to/SeedDesk/scripts/theme_assets.py job-id our-assets warm-paper
```

Map it in `tjm.json`:

```json
{
  "seeddesk-asset.toml": {"jobs": ["<complete check-theme job name>"]},
  "theme.json": {"jobs": ["<complete check-theme job name>"]}
}
```

- Maintain `tjm.json` in the repository top and every directory with tracked files; documentation may name no jobs when no check reads it.
- Proofs cover exact theme, manifest, checker, and supported format inputs. App colour checks and gallery fixtures receive explicit bounded candidate snapshots; colour checks measure candidate themes only with high contrast on; tracked SeedDesk files never name configured repositories. Theme-only repositories need no app or Cargo manifest.
- Authoring: `open_worktree` for the repository, read its `AGENTS.md`, edit only the chat's private worktree (copy a current theme, set local `name` and readable `label`, follow [THEMING.md](THEMING.md)), commit, and run `make check` from workspace or SeedDesk worktree to validate all opened repositories against this chat's SeedDesk. Theme source edits also run relevant app colour checks (which may need checked builds); installing or previewing theme data builds no app payload.
- Focused check (after building `seeddesk-theme-check`):
  ```sh
  make focused CMD='python3 scripts/theme_assets.py check --package /path/to/private-repository/warm-paper'
  ```
- Gallery review (through `make focused`; runner retains candidate catalogues beside test output, galleries read only the supplied snapshot):
  ```sh
  python3 scripts/style_gallery.py --theme repository:our-assets:warm-paper --theme-candidates /path/to/theme-candidates.json
  ```
- Previews use accepted commits with only changed themes and explicit removals; mixed app/theme activation succeeds for both or restores both.
- Cancelling a preview removes its overlay even when the appearance service cannot answer. If the selection existed only in the preview, restore the previous available selection via the appearance service with revision comparison, preserving other preferences and newer independent edits:
  - Restored only when the service answers that it saved it; refusal or `Pending` at wait end is a failed restore unless a newer edit left an offered theme chosen.
  - Restore failures are reported: by ending Try (earlier selection could not be chosen again), in a failed activation's withdrawal error, and in Settings for an installation pass's withdrawal.
  - Try reads the selection it replaces under the installation lock (as the installation pass does) so their Queries never replace each other.
- Landing: proposals include every opened repository commit; the Merge Manager validates, lands, and pushes them, and the guardian installs landed data. Theme-only distribution rebuilds neither desktop nor apps; stable infrastructure changes retain ordinary offer and restart rules.

## Theme Bundles 2.0

A repository theme may carry a `bundle` ([THEMING.md](THEMING.md#theme-bundles-20)): files, WGSL materials, and one WebAssembly module named by normalized relative POSIX paths inside the package and SHA-256. The shared parser checks bundle format and limits in `repository::validate_theme`, `seeddesk-theme-check`, and installed catalogue load.

### Decode budgets

Each file is read bounded, hashed, and header-checked before any decoder runs or allocates proportionally to header claims. Checks live in `seeddesk-appearance` (`theme/bundle_assets.rs`), re-exported by the renderer (`crates/seeddesk-render/src/vector/budgets.rs`), and run under the same budgets during theme installation and preview (`gate/theme_preview/bundle.rs`) before publishing so accepted themes are not refused on apply:

- `validate_image_header`: PNG, JPEG, WebP, QOI, BMP dimensions.
- `validate_svg_document`: size, nesting depth, and path commands (`seeddesk-scene`'s `count_svg_path_commands` refuses any number beyond ±1,000,000,000, arc radii and rotation included, before arc-to-curve conversion); refuses entities, doctypes, scripts, `javascript:`, and `file://` references. `plan_svg_document` also plans the SVG picture's raster.
- `validate_font_header`, `validate_bundle_font`, `validate_audio_header`, and `validate_sample_audio_wav`: `validate_font_header` / `validate_audio_header` screen magic bytes, file size, and container-declared durations; install, preview, renderer prepare, and runtime additionally run `validate_bundle_font` on `BundleAssetKind::Font` (refusing WOFF/WOFF2 and requiring a parseable SFNT font face) and `validate_sample_audio_wav` on `Sound::Sample`-referenced `BundleAssetKind::Audio` assets (requiring 16-bit PCM or 32-bit float WAV, finite samples, mono or stereo, and duration ≤ 3,000 ms) under `budgets_for_trust`.
- `validate_wasm_header`: size and version 1 binary header.
- `validate_mesh_indices`: vertex and index budgets; renderer's `validate_mesh_buffers` also requires every coordinate finite.
- `BundleBudgetTracker::add_bundle_asset`: checks one file of any kind and totals file bytes, file count, and decoded texture memory across the bundle.
- Checked arithmetic prevents overflow wrapping (e.g., a 65535×65535 PNG is refused from its first bytes). Installation and preview report damaged files in plain words, disallowed content by kind (SVG scripting or reference to other content; unsupported JPEG kind; sound without recorded length), and over-budget files by that budget.

`budgets_for_trust` assigns `AssetDecodeBudgets::strict_untrusted()` to `External` repositories and `AssetDecodeBudgets::default()` to SeedDesk's own themes and `CoDev` repositories:

| Budget | `default()` | `strict_untrusted()` |
| --- | --- | --- |
| Image file / largest edge / pixels | 16 MiB / 4096 / 16,777,216 | 8 MiB / 2048 / 4,194,304 |
| Decoded texture memory per bundle | 64 MiB | 32 MiB |
| SVG bytes / depth / commands / points | 1 MiB / 32 / 16,384 / 32,768 | 512 KiB / 16 / 8,192 / 16,384 |
| SVG path numbers (coordinates, arc radii and rotation) | within ±1,000,000,000 | within ±1,000,000,000 |
| Mesh file / vertices / indices | 8 MiB / 65,536 / 196,608 | 4 MiB / 32,768 / 98,304 |
| Font | 8 MiB | 4 MiB |
| Audio / duration | 4 MiB / 15 s | 2 MiB / 10 s |
| Text document (UTF-8, no NUL) | 1 MiB | 512 KiB |
| WebAssembly module | 2 MiB | 1 MiB |
| Bundle total / files | 128 MiB / 256 | 64 MiB / 128 |

`BundleAssetKind::max_allowed_bytes` equals `default()` file sizes so validation never admits a file default budgets refuse.

### Where a `.wasm` module may come from

`origin` (`WasmOriginPolicy`) states how the module was made; `WasmOriginPolicy::check_allowed` decides load eligibility for a `WasmTrustContext`. Execution additionally requires the person's `run_module` grant on the matching request.

| `origin.kind` | Fields | Loads for |
| --- | --- | --- |
| `built_in` | none | SeedDesk's own themes only. Repository themes claiming it are refused by validation and on catalogue load (`ThemeBundleSpec::validate_for_repository`), refusing the whole catalogue entry. |
| `hermetic_source_build` | `source_manifest` (bundle-relative path), `toolchain_pin` (1–64 printable ASCII), `source_sha256` | SeedDesk's own themes, `CoDev` repos, and an `External` repo's installed theme when the person approved that exact module. Intended for offline reproducible builds from sibling source; currently schema-validated provenance declarations (validates field syntax, `WasmTrustContext`, and `.wasm` `sha256`, without yet verifying `source_manifest` against the tree or rebuilding from source). |
| `precompiled_with_approval` | `artifact_sha256` (must equal module `sha256`), `source_url` (`https://`, ≤512 bytes, no spaces) | `CoDev` repos and an `External` repo's installed theme when the person approved that exact module and it still hashes to `artifact_sha256`. Never for SeedDesk's own themes (which build from source). |

- **Trust derivation**: Broker, theme installation, and preview share `WasmTrustContext::for_asset_repository` over `AssetThemeSource` (co-developed flag, preview flag, theme commit, approved module):
  - `CoDev` -> `CoDevRepository` (trusted as approved).
  - All others -> `ExternalRepository { approved_module }`: `check_allowed` allows running only when the module hashes to `approved_module`.
  - `approved_module` is set only when the theme is installed (never a preview, whose files come from a chat worktree rather than an approved commit), its commit matches both the repository's approved commit in the person's list ([ASSET_REPOSITORIES.md](ASSET_REPOSITORIES.md#trust-external-and-co-developed-repositories)) and the approvals record commit (same full commit name), and the approved theme modules file names a module for this theme in that exact record (`seeddesk_asset_approvals::approved_theme_module`).
  - Nothing else approves: newer/older commit, unlisted repo, unreadable list/record/modules file, malformed commit, or a legacy record without the module. `installed_build_may_run` (for older app builds) plays no part.
- **Risk inspection & approval**: The modules file records what the person was shown. `inspect_repository_risk` names a theme's module only when the commit's files hold a declared regular file inside the package (≤1 MiB, WebAssembly header). A read error (distinct from refusal) fails the whole inspection so nothing is cached, offered, or recorded in a fact sheet, and inspection retries. Unprofiled modules are refused for their defect, never with advice to approve. Settings and Quarantine cards show the program before approval, and approving records its SHA-256; a press on a Settings page that did not show it approves nothing. Switching a repository to external shows nothing and records no module. New/changed modules appear in update diffs (`changed_programs`) without holding back what approval allows; a commit approved without its module is offered again in Settings.
- **Broker, daemon & protocol**: Broker reads the repo list and approvals record itself; generation names only theme, commit, and preview flag. Protocol minor 11 adds `ThemeBundleTrustMode::AssetRepoGranted` for individual permissions; only that message authorizes a repository program (older classifications convey no permissions; older daemons receive Original). The daemon verifies `theme.json` bytes against the supplied digest before preparing the bundle, and the loader checks module bytes with `check_allowed`. External programs require approved binary SHA-256 even when `run_module` is granted; the renderer keeps strict external budgets.
- **Live invalidation**: Broker tracks catalogue, preview, and repo list across atomic replacements, dropping package privileges before a background reader checks new declarations (a second change during that read invalidates its result). Broker retains only requests, identities, and module digests, matching fresh decisions on every config-folder change; failed watch or unreadable catalogue grants no extra permissions. Active grant changes request redraw on every display; the next normal frame after a new request removes the previous privileged bundle and cached results even if replacement fails (all origins and changes under the same theme name).
- **Installer pass & consistency**: The same change starts an installer pass removing installed themes and withdrawing previews whose module may no longer run (approved commit and modules are part of the validator). An unreadable list skips the pass whole (themes stay in catalogue while broker draws them unapproved). Because an update's approval is written before the clone reaches that commit, a concurrent pass may run in between: while list and record agree on a commit the clone has not reached yet, a theme blocked only by its program stays in the catalogue (`Listed::awaits_update`) with a non-failure report saying the program does not run and the theme draws without its bundle until then (broker stops the program itself since theme commit ≠ approved commit); once the clone catches up, the new version replaces the old in one published catalogue or removes it. Removed-theme reports name the missing approval part: withdrawn, unrecorded, unreadable, no record of the program, record of another, or version from the approved commit not installed. The installer reads list, record, and modules atomically via `seeddesk_asset_repositories::snapshot` (never acting on half-written approvals; an interrupted write runs no program); the broker reads lock-free, may briefly stop a module during a change, and records nothing of it.

### What a repository theme can never do

- **Sandbox & decoration limits**: Held to the same sandbox as every module — fuel and memory bounds, `seeddesk_theme_v1` interface alone, quarantine on trap or fuel exhaustion. Decoration output only: cannot emit text/glyph nodes, `shown_text`, control anchors, or client surfaces. Foreground/chrome decorations touching protected host text, controls, app windows (including Mutator, approval cards, and every dialog), panels, or overlays are stripped (`background` nodes stay behind host surfaces, though bundle images or shaders on background or unprotected areas can still depict text-like pixels). Draws only own bundle's pictures/materials within per-frame pass and pixel budgets, runs off the drawing thread, and bounds-checks WGSL on every tier.
- **Renderer permission gates**: `draw_overlay` is required for screen-post materials and module layers above background. `read_screen` and `read_pointer` are independent: denied screen inputs read transparent; denied pointer inputs supply zero position and velocity to shaders, shader-facing animated bindings, and programs (SeedDesk's own built-in pointer decorations stay live unless private-surface withholding is active). The legacy repository sight record confers neither.
- **Protected-surface suppression**: From the first frame showing a marked SeedDesk dialog, password prompt, Mutator card, [protected Settings page or confirmation](APP_SETTINGS.md), or On-screen Keyboard, the render daemon suppresses external Asset Repository theme effects and module decorations on that output regardless of grants ([RENDER_ENGINE.md](RENDER_ENGINE.md#8-what-the-render-engine-does-today)). Built-in themes, Original, and SeedDesk's user-enabled pointer effects keep running across those non-exclusive surfaces, pausing only on `ScenePlane::Exclusive` and administrator/credential prompts.
- **Mutator protection**:
  - Open decision card: Mutator measures, paints, and hit-tests the whole window in built-in Original (keyboard ring and screen reader share that layout) and commits the protection mark with its buffer (pending GPU readback cannot remove it). External repo approval binds to reviewed commits and permission boxes shown in that frame; changing selection cancels a pending press; screen reader can describe the approval button; keyboard grant requires holding Enter on it for 1 second.
  - Header controls: Candidate and VM buttons, their warnings, focus outlines, and layout also use Original while the conversation keeps its theme. Persistent header buttons do not declare `seeddesk_host_card_v1`; only an actual modal decision card or confirmation panel declares the host-card mark. The person must still see the offer before acting: changing revision, merge kind, or VM recipients cancels a pending press or Enter hold and withdraws any independent retained scene for that frame. Keyboard VM grant takes a 1-second Enter hold; taking it away requires no hold.
- **Pointer withholding & side channels**:
  - From the first frame showing the On-screen Keyboard or any marked dialog, card, protected Settings page, or sensitive field, external Asset Repository theme modules and materials read pointer position and velocity 0 on any display (and every theme loses the pointer on `ScenePlane::Exclusive` or an administrator prompt), since pointer location may reveal typed input or answers.
  - Withholding ends on the first pointer position, once none shows, other than the position on the last frame showing one (that first revealed position may be near the last answer or key; a daemon that drew no frame meanwhile or restarted has no position to withhold and reports what it receives).
  - A module may pass reported pointer to its material passes as parameters 0–3 (`sandbox/host_api.rs`). Because a module can vary draw work — which a GPU-sharing program can time — an external repository theme receives no pointer while the On-screen Keyboard or SeedDesk's dialogs, prompts, or cards show. Its frame counter counts its own ticks. It never learns touch or pen contacts as such (a pen moving the pointer is covered identically).
  - The On-screen Keyboard panel is also a protected zone where every theme module's foreground and chrome decorations are stripped, co-developed ones included.
  - No repository theme simulation receives live pointer bound into parameters 13 and 14; a co-developed one reads it as `mp.pointer`.
- **Other exclusions & readability**: Nothing runs on the broker's `ScenePlane::Exclusive` plane (lock screen, consent questions, portal picker), and nothing draws while the administrator prompt shows. [THEMING.md](THEMING.md#what-stops-a-themes-own-program) says which settings stop its module. Readability is measured on rendered swatches and refused only for a high-contrast shortfall.

## Capabilities

Repository themes support all current theme data (faces, skin recipes, shapes, elevation, icons, pointers, event sounds, motion, library window effects) and Theme Bundle 2.0 (validated with the theme), including custom fonts (`bundle.fonts`, `BundleAssetKind::Font`), still PNG background images (`bundle.background_image`), and WAV audio samples (`Sound::Sample`, `BundleAssetKind::Audio`) with identical technical capabilities to built-in themes under `budgets_for_trust`. The installer writes verified bundle files of the approved commit beside the catalogue, and the compositor stages them to the render daemon, which draws bundle materials and screen-post materials over windows. External repository `.wasm` modules run only when approved with their commit; remaining asset kinds still need their own typed decoders, handlers, and budgets.

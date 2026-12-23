//! Cached output-sized background pixels, prepared outside the generation's
//! input/render request loop. The same placement math drives the Control app.
use super::*;
use seeddesk_ui::appearance::theme::ThemeBackgroundImage;
use seeddesk_ui::appearance::{self as visual, Background, Image, Store};
use std::sync::mpsc;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    name: String,
    output: Rect,
    scale: u32,
    background: Background,
    background_image: Option<ThemeBackgroundImage>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Key {
    targets: Vec<Target>,
    locked: bool,
    /// The theme's built-in background, which is also what stands under a
    /// picture. Read where the theme is, never in the worker, and kept here
    /// so a new theme prepares the backgrounds again.
    built_in: [u8; 4],
}

/// The desktop's own background, when the person chose none, and the colour
/// under a picture that does not cover it.
pub(super) fn desktop_background_rgba() -> [u8; 4] {
    shell_rgba(|palette| palette.desktop_background)
}
#[derive(Clone)]
struct Art {
    target: Target,
    image: Option<Arc<RasterImage>>,
    rgba: [u8; 4],
}
#[derive(Default)]
struct Cache {
    requested: Option<Key>,
    receiver: Option<mpsc::Receiver<PreparedBackgrounds>>,
    held: Vec<Art>,
    error: Option<String>,
}
type PreparedBackgrounds = std::result::Result<(Key, Vec<Art>), String>;
thread_local! { static BACKGROUNDS: RefCell<[Cache; 2]> = RefCell::new([Cache::default(), Cache::default()]); }

thread_local! {
    static MODULE_GROUND: Cell<bool> = const { Cell::new(false) };
}

/// How finely the time of day reaches a background: five minutes, so a
/// background following the hour is declared anew a dozen times an hour.
const DAY_STEPS: u16 = 24 * 12;

/// The time of day `time` stands at, zero at midnight to one, to the
/// nearest five minutes before it.
pub(super) fn day_of(time: Option<WallClockTime>) -> f32 {
    let Some(time) = time else {
        return 0.5;
    };
    let minutes = u16::from(time.hour.min(23)) * 60 + u16::from(time.minute.min(59));
    f32::from(minutes / 5) / f32::from(DAY_STEPS)
}

/// True while any display shows the theme's own background; user-chosen pictures or colours draw
/// above the theme layer and hide living backgrounds, materials, and corner accents.
pub(super) fn shows_built_in(state: &DesktopState) -> bool {
    let preferences = visual::current().preferences;
    state
        .displays
        .iter()
        .filter(|display| display.mirror_of.is_none())
        .any(|display| *preferences.background_for(&display.name, false) == Background::BuiltIn)
}

/// True if `output_index` (shared by `state.outputs` and `state.displays`) shows the theme's
/// background; mirrors follow their source display and missing entries use the global choice.
pub(super) fn output_shows_built_in(state: &DesktopState, output_index: usize) -> bool {
    let preferences = visual::current().preferences;
    let background = match state.displays.get(output_index) {
        Some(display) => {
            preferences.background_for(display.mirror_of.as_deref().unwrap_or(&display.name), false)
        }
        None => &preferences.background,
    };
    *background == Background::BuiltIn
}

/// Whether the machine runs on battery, as far as the broker knows: an
/// unknown power source is not one.
pub(super) fn on_battery(state: &DesktopState) -> bool {
    state.power.on_battery == Some(true)
}

/// The cache key and the grid painter ask for the very same ground in
/// this scope. Keep that ground off personal pictures and colours.
pub(super) struct GridGround(bool);

/// Whether the theme's own module may draw behind the desktop's icons. The
/// renderer runs it and nothing measures its drawing against the labels. Only
/// High contrast stops every module: one may keep drawing with Reduce motion
/// on or screen effects off.
fn module_draws_background() -> bool {
    !visual::high_contrast()
        && visual::theme::with(|theme| {
            let module = theme.bundle.as_ref().and_then(|b| b.wasm.as_ref());
            module.is_some_and(|module| {
                module
                    .allowed_layers
                    .contains(&visual::theme::WasmDecorationLayer::Background)
            })
        })
}

impl GridGround {
    pub(super) fn enter(state: &DesktopState, index: Option<usize>) -> Self {
        // While a module draws nothing its ground is the desktop's own colour.
        let module_ground =
            index.is_some_and(|i| output_shows_built_in(state, i)) && module_draws_background();
        Self(MODULE_GROUND.replace(module_ground))
    }
}

impl Drop for GridGround {
    fn drop(&mut self) {
        MODULE_GROUND.set(self.0);
    }
}

/// The grid is composed separately from the pictures. Its labels always
/// keep the checked ground when a theme background image is enabled, even while it loads.
pub(super) fn print_ground() -> Option<[u8; 4]> {
    (ThemeBackgroundImage::current().is_some() || MODULE_GROUND.get()).then(desktop_background_rgba)
}

fn targets(state: &ProtocolDesktopState, preferences: &visual::Preferences, locked: bool) -> Key {
    let background_image = if locked {
        None
    } else {
        ThemeBackgroundImage::current()
    };
    let mut key = Key {
        locked,
        built_in: desktop_background_rgba(),
        targets: state
            .displays
            .iter()
            .enumerate()
            .filter(|(_, display)| display.mirror_of.is_none())
            .filter_map(|(index, display)| {
                let background = preferences.background_for(&display.name, locked).clone();
                Some(Target {
                    name: display.name.clone(),
                    output: *state.outputs.get(index)?,
                    scale: display.scale_percent,
                    background_image: if background == Background::BuiltIn {
                        background_image.clone()
                    } else {
                        None
                    },
                    background,
                })
            })
            .collect(),
    };
    // A theme background image is optional. On a wall of large displays
    // prioritise personal pictures, and fall back to the theme's colour for the rest.
    if background_image.is_some() && validate_budget(&key).is_err() {
        for target in &mut key.targets {
            target.background_image = None;
        }
    }
    key
}

/// Pre-validates both unlocked and locked scenes before saving prefs (so locking cannot fail
/// later), skipping pixel sampling (~30M pixels across 3 displays) which cannot fail once size,
/// decode, and memory pass.
pub(super) fn prepare_background_change(
    state: &ProtocolDesktopState,
    preferences: &visual::Preferences,
    store: &Store,
) -> std::result::Result<(), String> {
    for locked in [false, true] {
        let key = targets(state, preferences, locked);
        validate_budget(&key)?;
        let mut read = BTreeSet::new();
        for target in &key.targets {
            let Background::Image { asset, .. } = &target.background else {
                continue;
            };
            let (width, height) = device_size(target)?;
            let mut pixels: Vec<u8> = Vec::new();
            pixels
                .try_reserve_exact(width as usize * height as usize * 4)
                .map_err(|_| "There is not enough memory to prepare this background.")?;
            if read.insert(asset.clone()) {
                Image::read(&store.directory.join(format!("{asset}.rgba")))?;
            }
        }
    }
    Ok(())
}

fn validate_budget(key: &Key) -> std::result::Result<(), String> {
    let mut bytes = 0_u64;
    for target in &key.targets {
        if target.background_image.is_none()
            && !matches!(target.background, Background::Image { .. })
        {
            continue;
        }
        let (width, height) = device_size(target)?;
        let pixels = u64::from(width) * u64::from(height);
        if pixels > visual::MAX_IMAGE_PIXELS {
            return Err("This display is too large for a single background image. Use a solid background or a smaller display mode.".into());
        }
        bytes += pixels * 4;
    }
    // Locked art appears in both the visible and privacy-filtered capture
    // scene. Reserve the existing eight-megabyte shell-art allowance.
    if bytes * if key.locked { 2 } else { 1 } + 8 * 1024 * 1024 > MAX_DESKTOP_RASTER_BYTES as u64 {
        return Err("These displays need more background image memory than SeedDesk supports together. Use a solid background on one display.".into());
    }
    Ok(())
}

fn device_size(target: &Target) -> std::result::Result<(u32, u32), String> {
    let grid = OutputGrid {
        output: target.output,
        scale_percent: target.scale,
    };
    let width = u32::try_from(grid.device_offset(target.output.width))
        .map_err(|_| "The display width is invalid.")?;
    let height = u32::try_from(grid.device_offset(target.output.height))
        .map_err(|_| "The display height is invalid.")?;
    if width == 0
        || height == 0
        || width > MAX_RASTER_IMAGE_EXTENT
        || height > MAX_RASTER_IMAGE_EXTENT
    {
        return Err("The display size cannot hold this background image.".into());
    }
    Ok((width, height))
}

/// Decode a theme's bundle background image once per preparation, on the same
/// worker as personal pictures.
fn illustration(image: &ThemeBackgroundImage, home: Option<&Path>) -> Result<Image, String> {
    let bytes = image.read_bytes(home)?;
    let bitmap = seeddesk_core::icon::decode_png_with_max_pixels(&bytes, visual::MAX_IMAGE_PIXELS)
        .map_err(|error| format!("The desktop illustration could not be read: {error}"))?;
    Ok(Image {
        width: bitmap.width,
        height: bitmap.height,
        pixels: bitmap.pixels.into_flattened(),
    })
}

fn raster(target: &Target, source: &Image) -> Result<Arc<RasterImage>, String> {
    let (width, height) = device_size(target)?;
    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(width as usize * height as usize * 4)
        .map_err(|_| "There is not enough memory to prepare this background.")?;
    for y in 0..height {
        for x in 0..width {
            let pixel = match target.background_image.as_ref() {
                Some(image) => image.sample(source, [width, height], [x, y]),
                None => source.sample(&target.background, [width, height], [x, y]),
            };
            pixels.extend_from_slice(&pixel);
        }
    }
    let pixels: Arc<[u8]> = pixels.into();
    Ok(Arc::new(RasterImage {
        id: raster_image_identity(width, height, &pixels),
        width,
        height,
        pixels,
    }))
}

fn prepare(
    key: Key,
    store: Store,
    home: Option<PathBuf>,
) -> std::result::Result<(Key, Vec<Art>), String> {
    validate_budget(&key)?;
    let mut images = BTreeMap::new();
    let theme_image = match key
        .targets
        .iter()
        .find_map(|target| target.background_image.as_ref())
        .map(|image| illustration(image, home.as_deref()))
        .transpose()
    {
        Ok(image) => image,
        Err(reason) => {
            eprintln!("theme_background_image_unavailable reason={reason}");
            None
        }
    };
    let mut art = Vec::new();
    for target in &key.targets {
        let (rgba, image) = match &target.background {
            Background::BuiltIn => {
                let image = if let (Some(_), Some(source)) =
                    (target.background_image.as_ref(), theme_image.as_ref())
                {
                    match raster(target, source) {
                        Ok(image) => Some(image),
                        Err(reason) => {
                            eprintln!("theme_background_image_unavailable reason={reason}");
                            None
                        }
                    }
                } else {
                    None
                };
                (key.built_in, image)
            }
            Background::Solid { rgb } => ([rgb[0], rgb[1], rgb[2], 255], None),
            Background::Image { asset, .. } => {
                if !images.contains_key(asset) {
                    images.insert(
                        asset.clone(),
                        Image::read(&store.directory.join(format!("{asset}.rgba")))?,
                    );
                }
                let image = raster(target, &images[asset])?;
                (key.built_in, Some(image))
            }
        };
        art.push(Art {
            target: target.clone(),
            image,
            rgba,
        });
    }
    Ok((key, art))
}

/// Retire every completion, but accept only the request still wanted now.
/// Already accepted art remains available while its replacement loads.
fn adopt_completion(cache: &mut Cache, current: &Key, result: PreparedBackgrounds) {
    cache.receiver = None;
    match result {
        Ok((prepared, art)) if &prepared == current => {
            cache.held = art;
            cache.error = None;
        }
        Ok(_) => {}
        Err(reason) => {
            eprintln!("background_unavailable reason={reason}");
            if cache.requested.as_ref() == Some(current) {
                cache.error = Some(reason);
            }
        }
    }
}

fn art(state: &DesktopState, locked: bool) -> Vec<Art> {
    let key = targets(state, &visual::current().preferences, locked);
    BACKGROUNDS.with(|held| {
        let mut caches = held.borrow_mut();
        let cache = &mut caches[usize::from(locked)];
        let result = cache
            .receiver
            .as_ref()
            .and_then(|receiver| match receiver.try_recv() {
                Ok(result) => Some(result),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(Err(
                    "The background worker stopped before finishing. Apply the background again."
                        .into(),
                )),
            });
        if let Some(result) = result {
            adopt_completion(cache, &key, result);
        }
        if cache.receiver.is_none() && cache.requested.as_ref() != Some(&key) {
            if let Some(home) = session_home() {
                let store = Store::new(visual::directory_for_home(home));
                let home = home.to_owned();
                let (sender, receiver) = mpsc::sync_channel(1);
                let requested = key.clone();
                cache.requested = Some(key.clone());
                match std::thread::Builder::new()
                    .name("background-pixels".into())
                    .spawn(move || {
                        let _ = sender.send(prepare(requested, store, Some(home)));
                        // The next request takes the art in: ask for one now
                        // rather than leave it to whatever wakes the desktop.
                        crate::desktop::ring_doorbell();
                    }) {
                    Ok(_) => cache.receiver = Some(receiver),
                    Err(error) => {
                        cache.error =
                            Some(format!("The background worker could not start: {error}"))
                    }
                }
            }
        }
        // Retain working pixels while replacements load. A moved/rescaled
        // display cannot receive an old placement at invalid native geometry.
        cache
            .held
            .iter()
            .filter(|held| {
                key.targets.iter().any(|target| {
                    target.name == held.target.name
                        && target.output == held.target.output
                        && target.scale == held.target.scale
                        && target.background_image == held.target.background_image
                })
            })
            .cloned()
            .collect()
    })
}

pub(super) fn desktop_background_art(
    state: &DesktopState,
    solids: &mut Vec<SolidSceneElement>,
) -> Vec<RasterSceneElement> {
    placements(art(state, false), solids)
}

/// The gallery composes a fixture only once. Supply the same finished
/// worker result before that frame, independent of thread scheduling.
#[cfg(test)]
pub(super) fn prepare_gallery_print(state: &DesktopState, home: &Path) {
    if ThemeBackgroundImage::current().is_some() && !generation_state(state).locked() {
        let key = targets(state, &visual::current().preferences, false);
        BACKGROUNDS.with(|held| {
            let mut caches = held.borrow_mut();
            let cache = &mut caches[0];
            if cache.requested.as_ref() != Some(&key) || cache.receiver.is_some() {
                let store = Store::new(visual::directory_for_home(home));
                let (key, art) = prepare(key, store, Some(home.to_owned()))
                    .expect("the gallery's desktop print");
                *cache = Cache {
                    requested: Some(key),
                    held: art,
                    ..Cache::default()
                };
            }
        });
    }
}

fn placements(art: Vec<Art>, solids: &mut Vec<SolidSceneElement>) -> Vec<RasterSceneElement> {
    let mut rasters = Vec::new();
    for art in art {
        // The broker's background color already draws the built-in choice.
        // Preparing it must not add a redundant scene on a later input event.
        if art.target.background == Background::BuiltIn && art.image.is_none() {
            continue;
        }
        if let Some(image) = art.image {
            rasters.push(RasterSceneElement {
                solid_elements_before: solids.len() as u32,
                rectangle: SceneRect::from_logical(art.target.output),
                image,
                pointer_opaque: false,
            });
        } else {
            solids.push(SolidSceneElement {
                rectangle: SceneRect::from_logical(art.target.output),
                rgba: art.rgba,
                pointer_opaque: false,
            });
        }
    }
    rasters
}

/// Synchronously rasterizes preferences into placements without cache, worker, or session home;
/// used by opt-in `background.*` workload benchmarks.
#[cfg(test)]
pub(super) fn rasterized_background(
    state: &DesktopState,
    preferences: &visual::Preferences,
    store: &Store,
    locked: bool,
    solids: &mut Vec<SolidSceneElement>,
) -> std::result::Result<Vec<RasterSceneElement>, String> {
    let (_, art) = prepare(targets(state, preferences, locked), store.clone(), None)?;
    Ok(placements(art, solids))
}

pub(super) fn push_lock_background(
    state: &DesktopState,
    output: Rect,
    solids: &mut Vec<SolidSceneElement>,
    rasters: &mut Vec<PendingRasterSceneElement>,
) {
    for art in art(state, true)
        .into_iter()
        .filter(|art| art.target.output == output)
    {
        if matches!(art.target.background, Background::BuiltIn) {
            // The original lock curtain is already the built-in lock design.
            continue;
        }
        if let Some(image) = art.image {
            rasters.push(PendingRasterSceneElement::new(
                solids.len(),
                SceneRect::from_logical(output),
                image,
                false,
            ));
        } else {
            push_solid(solids, output, art.rgba, false);
        }
        // The original opaque exclusive curtain stays underneath; the
        // built-in scrim keeps the lock prompt readable over any photo.
        push_solid(
            solids,
            output,
            shell_rgba(|palette| palette.lock_scrim),
            false,
        );
    }
}

/// Whether the art of the desktop's background, or with `locked` the lock
/// screen's, is still being prepared off the request loop or not yet taken
/// in.
pub(super) fn backgrounds_preparing(locked: bool) -> bool {
    BACKGROUNDS.with(|held| held.borrow()[usize::from(locked)].receiver.is_some())
}

pub(super) fn background_warnings() -> Vec<String> {
    BACKGROUNDS.with(|held| {
        held.borrow()
            .iter()
            .enumerate()
            .filter_map(|(index, cache)| {
                cache.error.as_ref().map(|reason| {
                    format!(
                        "{}: {reason}",
                        if index == 0 {
                            "Desktop background"
                        } else {
                            "Lock background"
                        }
                    )
                })
            })
            .collect()
    })
}

pub(super) fn retry_background_failures() {
    BACKGROUNDS.with(|held| {
        for cache in held.borrow_mut().iter_mut() {
            if cache.error.is_some() {
                cache.requested = None;
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use visual::{LockBackground, Placement, Preferences};

    #[test]
    fn superseded_background_completions_never_replace_accepted_art_or_errors() {
        let state = crate::desktop::tests::click_focus_state();
        let key = targets(&state, &Preferences::default(), false);
        let accepted = Art {
            target: key.targets[0].clone(),
            image: None,
            rgba: [1, 2, 3, 255],
        };
        for locked in [false, true] {
            let mut requested = key.clone();
            requested.locked = locked;
            for difference in 0..5 {
                let mut current = requested.clone();
                match difference {
                    0 => current.targets[0].background = Background::Solid { rgb: [4, 5, 6] },
                    1 => current.targets[0].output.width += 1,
                    2 => current.targets[0].scale += 1,
                    3 => current.locked = !current.locked,
                    _ => current.targets[0].name.push('x'),
                }
                let (_sender, receiver) = mpsc::channel();
                let mut cache = Cache {
                    requested: Some(requested.clone()),
                    receiver: Some(receiver),
                    held: vec![accepted.clone()],
                    error: None,
                };
                adopt_completion(&mut cache, &current, Ok((requested.clone(), Vec::new())));
                assert_eq!(cache.held[0].rgba, accepted.rgba);
                assert!(cache.receiver.is_none());
                assert_ne!(
                    cache.requested.as_ref(),
                    Some(&current),
                    "the newest key must be eligible to start"
                );
                adopt_completion(&mut cache, &current, Err("stale failure".into()));
                assert!(cache.error.is_none());
                cache.requested = Some(current.clone());
                cache.error = Some("old failure".into());
                adopt_completion(&mut cache, &current, Ok((current.clone(), Vec::new())));
                assert!(cache.held.is_empty());
                assert!(cache.error.is_none());
                adopt_completion(&mut cache, &current, Err("current failure".into()));
                assert_eq!(cache.error.as_deref(), Some("current failure"));
            }
        }
    }

    #[test]
    fn completing_the_built_in_background_keeps_the_existing_desktop_composition() {
        let fixture = tempfile::tempdir().unwrap();
        let state = crate::desktop::tests::click_focus_state();
        let previous = visual::current();
        visual::adopt(visual::Snapshot::default());
        let key = targets(&state, &Preferences::default(), false);
        let (_, held) = prepare(key.clone(), Store::new(fixture.path().to_owned()), None).unwrap();
        // Model the worker's completed result, so the assertion does not
        // depend on whether a background thread ran between two key events.
        let old_cache = BACKGROUNDS.with(|caches| {
            std::mem::replace(
                &mut caches.borrow_mut()[0],
                Cache {
                    requested: Some(key),
                    held,
                    ..Cache::default()
                },
            )
        });
        let mut solids = Vec::new();
        let rasters = desktop_background_art(&state, &mut solids);
        BACKGROUNDS.with(|caches| caches.borrow_mut()[0] = old_cache);
        visual::adopt(previous);
        assert!(solids.is_empty());
        assert!(rasters.is_empty());
    }

    #[test]
    fn a_desktop_print_follows_the_display_and_yields_to_personal_and_accessibility_choices() {
        let previous = visual::current();
        let mut snapshot = visual::Snapshot::default();
        snapshot.preferences.theme = visual::theme::ThemeName::new("kohaku").unwrap();
        visual::adopt(snapshot.clone());
        let mut state = crate::desktop::tests::click_focus_state();
        state.outputs[0].width = 320;
        state.outputs[0].height = 180;
        let mut preferences = Preferences::default();
        let key = targets(&state, &preferences, false);
        let bg = key.targets[0]
            .background_image
            .as_ref()
            .expect("kohaku carries a bundle background image");
        assert_eq!(bg.theme_name, "kohaku");
        assert_eq!(bg.asset_id, "koi");
        assert!(bg.rotate_portrait);
        let fixture = tempfile::tempdir().unwrap();
        let store = Store::new(fixture.path().to_owned());
        let (_, art) = prepare(key, store.clone(), None).unwrap();
        let placed = placements(art, &mut Vec::new());
        let landscape = &placed[0].image;
        let (pixels, remainder) = landscape.pixels.as_chunks::<4>();
        assert!(remainder.is_empty());
        assert!(pixels.iter().any(|pixel| *pixel != pixels[0]));
        state.outputs[0].width = 180;
        state.outputs[0].height = 320;
        let (_, art) = prepare(targets(&state, &preferences, false), store, None).unwrap();
        let placed = placements(art, &mut Vec::new());
        let portrait = &placed[0].image;
        assert_eq!(
            (portrait.width, portrait.height),
            (landscape.height, landscape.width)
        );
        let top_right = (portrait.width as usize - 1) * 4;
        assert_eq!(
            portrait.pixels[top_right..top_right + 4],
            landscape.pixels[..4]
        );
        let plain = |locked, prefs: &Preferences| {
            targets(&state, prefs, locked).targets[0]
                .background_image
                .is_none()
        };
        assert!(plain(true, &preferences));
        preferences.background = Background::Solid { rgb: [3, 5, 7] };
        assert!(plain(false, &preferences));
        preferences.background = Background::BuiltIn;
        snapshot.preferences.high_contrast = true;
        visual::adopt(snapshot.clone());
        assert!(plain(false, &preferences));
        snapshot.preferences.high_contrast = false;
        snapshot.preferences.screen_effects = false;
        visual::adopt(snapshot);
        assert!(plain(false, &preferences));
        visual::adopt(previous);
    }

    #[test]
    fn labels_keep_their_ground_over_what_a_themes_own_module_draws() {
        use crate::desktop::tests::{click_focus_state, AppearanceGuard};
        use visual::theme::{named, WasmDecorationLayer};
        let mut state = click_focus_state();
        // Running a module is the renderer's permission, not the desktop's.
        theme_access::grant_for_test(&mut state, &[]);
        let ground = || {
            let _ground = GridGround::enter(&state, Some(0));
            print_ground()
        };
        for repository in [false, true] {
            for still in [false, true] {
                let adjust = |snapshot: &mut visual::Snapshot| {
                    snapshot.preferences.reduced_motion = still;
                    snapshot.preferences.screen_effects = !still;
                };
                let _theme = if repository {
                    AppearanceGuard::repository_theme("marquetry", adjust)
                } else {
                    AppearanceGuard::theme("marquetry", adjust)
                };
                assert_eq!(ground(), Some(desktop_background_rgba()));
            }
        }
        for personal in [false, true] {
            let _uncovered = AppearanceGuard::theme("marquetry", |snapshot| {
                if personal {
                    snapshot.preferences.background = Background::Solid { rgb: [1, 2, 3] };
                } else {
                    snapshot.preferences.high_contrast = true;
                }
            });
            assert_eq!(ground(), None, "personal background {personal}");
        }
        let mut foreground = named("marquetry").unwrap();
        let module = foreground.bundle.as_mut().unwrap().wasm.as_mut().unwrap();
        module.allowed_layers = vec![WasmDecorationLayer::AmbientForeground];
        let _foreground = AppearanceGuard::installed(foreground, |_| {});
        assert_eq!(ground(), None);
    }

    #[test]
    fn saved_backgrounds_follow_output_identity_across_scale_reorder_and_hotplug() {
        let fixture = tempfile::tempdir().unwrap();
        let store = Store::new(fixture.path().to_owned());
        let asset = "1234567890abcdef1234567890abcdef";
        let image = Image {
            width: 4,
            height: 2,
            pixels: (0..8).flat_map(|i| [i * 20, 0, 0, 255]).collect(),
        };
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt builds the fixture before anything reads it
        image
            .write(
                &mut std::fs::File::create(fixture.path().join(format!("{asset}.rgba"))).unwrap(),
            )
            .unwrap();
        let background = Background::Image {
            asset: asset.into(),
            placement: Placement::Fill,
            position: [1000, 500],
            backing: [0; 3],
        };
        let mut preferences = Preferences {
            background: Background::Solid { rgb: [5, 6, 7] },
            ..Preferences::default()
        };
        preferences
            .outputs
            .insert("card0-DP-1".into(), background.clone());
        preferences.outputs.insert(
            "card0-HDMI-A-1".into(),
            Background::Solid { rgb: [9, 10, 11] },
        );
        preferences.lock_background =
            LockBackground::Independent(Background::Solid { rgb: [12, 13, 14] });
        let mut state = crate::desktop::tests::click_focus_state();
        state.outputs = vec![
            Rect {
                x: 0,
                y: 0,
                width: 2,
                height: 2,
            },
            Rect {
                x: 2,
                y: 0,
                width: 3,
                height: 5,
            },
        ];
        let mut second = state.displays[0].clone();
        second.name = "card0-HDMI-A-1".into();
        second.scale_percent = 200;
        state.displays.push(second);
        prepare_background_change(&state, &preferences, &store).unwrap();
        let saved = store.commit(0, preferences).unwrap();
        // A new store object models a newly started generation reading only
        // the committed authority, not the app or a retained source path.
        let loaded = Store::new(store.directory.clone()).load().unwrap();
        assert_eq!(loaded, saved);
        let (_, art) = prepare(
            targets(&state, &loaded.preferences, false),
            store.clone(),
            None,
        )
        .unwrap();
        assert_eq!(art[0].image.as_ref().unwrap().pixels[0], 40);
        assert_eq!(art[1].rgba, [9, 10, 11, 255]);
        let (_, locked) = prepare(
            targets(&state, &loaded.preferences, true),
            store.clone(),
            None,
        )
        .unwrap();
        assert!(locked
            .iter()
            .all(|art| art.rgba == [12, 13, 14, 255] && art.image.is_none()));
        state.outputs.swap(0, 1);
        state.displays.swap(0, 1);
        state.displays[1].scale_percent = 200;
        let (_, reordered) = prepare(
            targets(&state, &loaded.preferences, false),
            store.clone(),
            None,
        )
        .unwrap();
        assert_eq!(reordered[0].rgba, [9, 10, 11, 255]);
        let pixels = reordered[1].image.as_ref().unwrap();
        assert_eq!((pixels.width, pixels.height), (4, 4));
        assert_eq!(pixels.pixels[0], 40);
        state.displays[0].name = "card0-DP-3".into();
        let (_, hotplugged) = prepare(
            targets(&state, &loaded.preferences, false),
            store.clone(),
            None,
        )
        .unwrap();
        assert_eq!(hotplugged[0].rgba, [5, 6, 7, 255]);
        let mut all = loaded.preferences.clone();
        all.apply_to_all(background);
        let (_, unified) = prepare(targets(&state, &all, false), store.clone(), None).unwrap();
        assert_eq!(
            (
                unified[0].image.as_ref().unwrap().width,
                unified[0].image.as_ref().unwrap().height
            ),
            (6, 10)
        );
        assert_eq!(
            store.load().unwrap(),
            saved,
            "previews never write preferences"
        );
    }

    #[test]
    fn unreadable_images_and_oversized_outputs_leave_the_committed_choice_intact() {
        let fixture = tempfile::tempdir().unwrap();
        let store = Store::new(fixture.path().to_owned());
        let saved = store.commit(0, Preferences::default()).unwrap();
        let preferences = Preferences {
            background: Background::Image {
                asset: "0".repeat(32),
                placement: Placement::Fit,
                position: [500; 2],
                backing: [0; 3],
            },
            ..Preferences::default()
        };
        let mut state = crate::desktop::tests::click_focus_state();
        assert!(prepare_background_change(&state, &preferences, &store)
            .unwrap_err()
            .contains("could not be opened"));
        state.outputs[0].width = 8192;
        state.outputs[0].height = 8192;
        assert!(prepare_background_change(&state, &preferences, &store)
            .unwrap_err()
            .contains("too large"));
        assert_eq!(store.load().unwrap(), saved);
        // The lock screen is prepared here too, so a choice that only the
        // curtain would have failed on is refused now rather than when the
        // session locks and there is no longer anything to refuse it to.
        let mut state = crate::desktop::tests::click_focus_state();
        state.outputs[0].width = 800;
        state.outputs[0].height = 600;
        let lock_only = Preferences {
            lock_background: LockBackground::Independent(Background::Image {
                asset: "1".repeat(32),
                placement: Placement::Fill,
                position: [500; 2],
                backing: [0; 3],
            }),
            ..Preferences::default()
        };
        assert!(prepare_background_change(&state, &lock_only, &store)
            .unwrap_err()
            .contains("could not be opened"));
        assert_eq!(store.load().unwrap(), saved);
    }

    #[test]
    fn unreadable_theme_background_image_falls_back_without_breaking_other_displays() {
        use visual::theme::{repository, BackgroundImageSource};

        let fixture = tempfile::tempdir().unwrap();
        let store_dir = fixture.path().join("backgrounds");
        std::fs::create_dir_all(&store_dir).unwrap();
        let store = Store::new(store_dir.clone());
        let personal_asset = "1234567890abcdef1234567890abcdef".to_owned();
        let personal_image = Image {
            width: 2,
            height: 2,
            pixels: [40, 80, 120, 255].repeat(4),
        };
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt builds the fixture before anything reads it
        personal_image
            .write(
                &mut std::fs::File::create(store_dir.join(format!("{personal_asset}.rgba")))
                    .unwrap(),
            )
            .unwrap();
        let built_in_rgba = [22, 33, 44, 255];
        let commit = "0123456789abcdef0123456789abcdef01234567";

        let make_key = |bg_image: ThemeBackgroundImage| Key {
            locked: false,
            built_in: built_in_rgba,
            targets: vec![
                Target {
                    name: "card0-DP-1".into(),
                    output: Rect {
                        x: 0,
                        y: 0,
                        width: 4,
                        height: 4,
                    },
                    scale: 100,
                    background: Background::BuiltIn,
                    background_image: Some(bg_image),
                },
                Target {
                    name: "card0-HDMI-A-1".into(),
                    output: Rect {
                        x: 4,
                        y: 0,
                        width: 4,
                        height: 4,
                    },
                    scale: 100,
                    background: Background::Image {
                        asset: personal_asset.clone(),
                        placement: Placement::Fill,
                        position: [500, 500],
                        backing: [0; 3],
                    },
                    background_image: None,
                },
                Target {
                    name: "card0-DP-2".into(),
                    output: Rect {
                        x: 8,
                        y: 0,
                        width: 4,
                        height: 4,
                    },
                    scale: 100,
                    background: Background::Solid { rgb: [9, 10, 11] },
                    background_image: None,
                },
            ],
        };

        // Case 1: Missing/unreadable repository background image file.
        let missing = ThemeBackgroundImage {
            theme_name: "repository:demo:broken".into(),
            asset_id: "bg".into(),
            path: "assets/missing.png".into(),
            sha256: "0".repeat(64),
            max_bytes: 1024,
            rotate_portrait: false,
            source: BackgroundImageSource::Repository {
                repository: "demo".into(),
                id: "broken".into(),
                commit: commit.into(),
                preview: false,
            },
        };
        let (_, art) = prepare(
            make_key(missing),
            store.clone(),
            Some(fixture.path().to_owned()),
        )
        .expect("missing theme background image must not fail other displays");
        assert_eq!(art[0].rgba, built_in_rgba);
        assert!(art[0].image.is_none());
        assert_eq!(art[1].image.as_ref().unwrap().pixels[0], 40);
        assert_eq!(art[2].rgba, [9, 10, 11, 255]);
        assert!(art[2].image.is_none());

        // Case 2: Valid SHA-256 and PNG IHDR, but corrupt/undecodable PNG stream.
        let mut corrupt_png = b"\x89PNG\r\n\x1a\n".to_vec();
        corrupt_png.extend_from_slice(&13_u32.to_be_bytes());
        corrupt_png.extend_from_slice(b"IHDR");
        corrupt_png.extend_from_slice(&4_u32.to_be_bytes());
        corrupt_png.extend_from_slice(&4_u32.to_be_bytes());
        corrupt_png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        let bundle_root = repository::bundle_dir(fixture.path(), "demo", "corrupt", commit);
        std::fs::create_dir_all(bundle_root.join("assets")).unwrap();
        seeddesk_atomic_file::write(bundle_root.join("assets/corrupt.png"), &corrupt_png).unwrap();
        // SHA-256 of the exact 33-byte corrupt PNG header above, so read_bytes passes
        // integrity and header framing and fails inside the PNG stream decoder.
        let corrupt = ThemeBackgroundImage {
            theme_name: "repository:demo:corrupt".into(),
            asset_id: "bg".into(),
            path: "assets/corrupt.png".into(),
            sha256: "e505e24af5ea25681d4369339103d3b0864f1b41c1b574dd41d46a93e3003d62".into(),
            max_bytes: corrupt_png.len() as u64,
            rotate_portrait: false,
            source: BackgroundImageSource::Repository {
                repository: "demo".into(),
                id: "corrupt".into(),
                commit: commit.into(),
                preview: false,
            },
        };
        let (_, art) = prepare(make_key(corrupt), store, Some(fixture.path().to_owned())).expect(
            "corrupt theme background image must fall back without breaking other displays",
        );
        assert_eq!(art[0].rgba, built_in_rgba);
        assert!(art[0].image.is_none());
        assert_eq!(art[1].image.as_ref().unwrap().pixels[0], 40);
        assert_eq!(art[2].rgba, [9, 10, 11, 255]);
        assert!(art[2].image.is_none());
    }
}

//! Cached output-sized background pixels, prepared outside the generation's
//! input/render request loop. The same placement math drives the Control app.
use super::*;
use seeddesk_ui::appearance::theme::DesktopPrint;
use seeddesk_ui::appearance::{self as visual, Background, Image, Store};
use std::sync::mpsc;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    name: String,
    output: Rect,
    scale: u32,
    background: Background,
    print: Option<DesktopPrint>,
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
    static REACTIVE_GROUND: Cell<bool> = const { Cell::new(false) };
}

// Identity is private to the composing generation. Neither the window
// extents nor a snapshot of the desktop ever crosses the thread boundary.
pub(super) struct ArtRequest {
    pub(super) theme: Arc<visual::theme::Theme>,
    pub(super) access: theme_access::Access,
    pub(super) outputs: Vec<(String, OutputGrid)>,
}
impl ArtRequest {
    pub(super) fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.theme, &other.theme)
            && self.access == other.access
            && self.outputs == other.outputs
    }
}

struct Pending<T> {
    request: ArtRequest,
    result: mpsc::Receiver<Vec<T>>,
}

pub(super) struct ArtWorker<T> {
    pending: Option<Pending<T>>,
    // The receiver goes away immediately on discard. Only this weak
    // reference remains until the old worker has finished painting.
    busy: std::sync::Weak<()>,
    pub(super) needed: bool,
}

pub(super) struct ArtDelivery<T> {
    send: mpsc::SyncSender<Vec<T>>,
    _busy: Arc<()>,
}

impl<T> ArtDelivery<T> {
    #[cfg(test)]
    pub(super) fn test_channel() -> (Self, mpsc::Receiver<Vec<T>>) {
        let (send, receive) = mpsc::sync_channel(1);
        (
            Self {
                send,
                _busy: Arc::new(()),
            },
            receive,
        )
    }

    pub(super) fn supply(self, art: Vec<T>) -> bool {
        self.send.send(art).is_ok()
    }
}

impl<T> Default for ArtWorker<T> {
    fn default() -> Self {
        Self {
            pending: None,
            busy: std::sync::Weak::new(),
            needed: false,
        }
    }
}

impl<T: Send + 'static> ArtDelivery<T> {
    pub(super) fn launch<I: Send + 'static, S: Send + 'static>(
        self,
        name: &'static str,
        inputs: Vec<I>,
        spec: S,
        paint: fn(Vec<I>, &S) -> Vec<T>,
    ) -> bool {
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                #[cfg(test)]
                let cpu = || {
                    seeddesk_core::clock::measurement_cpu(seeddesk_core::clock::CpuClock::Thread)
                        .unwrap_or_default()
                };
                #[cfg(test)]
                let start = cpu();
                let art = paint(inputs, &spec);
                #[cfg(test)]
                eprintln!(
                    "{name} cold art worker, {} displays, thread CPU {:?}",
                    art.len(),
                    cpu().saturating_sub(start)
                );
                if self.supply(art) {
                    ring_doorbell();
                }
            })
            .is_ok()
    }
}

impl<T> ArtWorker<T> {
    pub(super) fn discard(&mut self) {
        self.pending = None;
        self.needed = false;
    }
    pub(super) fn adopt<S: Clone>(
        &mut self,
        request: ArtRequest,
        spec: &S,
        start: impl FnOnce(Vec<OutputGrid>, S, ArtDelivery<T>) -> bool,
    ) -> Option<(ArtRequest, Vec<T>)> {
        if self
            .pending
            .as_ref()
            .is_some_and(|p| !p.request.matches(&request))
        {
            self.discard();
        }
        self.needed = true;
        if self.pending.is_none() {
            if self.busy.strong_count() > 0 {
                return None;
            }
            let grids = request.outputs.iter().map(|(_, g)| *g).collect();
            let (send, result) = mpsc::sync_channel(1);
            let busy = Arc::new(());
            self.busy = Arc::downgrade(&busy);
            if !start(grids, spec.clone(), ArtDelivery { send, _busy: busy }) {
                self.discard();
                return None;
            }
            self.pending = Some(Pending { request, result });
        }
        let pending = self.pending.as_ref()?;
        match pending.result.try_recv() {
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.discard();
                None
            }
            Ok(art) => {
                let request = self.pending.take()?.request;
                self.needed = false;
                Some((request, art))
            }
        }
    }
}

/// A new session and a rejected proposal both invalidate physical
/// history. A complete picture of the same session does not.
pub(super) fn discard_history() {
    granular::discard();
    puppet::discard();
    discard_on_hold();
}

/// Retire only art that cannot be kept through a held text selection.
/// The sand bed can stay frozen while its supporting picture is held.
pub(super) fn discard_on_hold() {
    contours::discard();
    braid::discard();
    growth::discard();
    flock::discard();
    inlay::discard();
    photogram::discard();
    magnetism::discard();
}

/// The cache key and the grid painter ask for the very same ground in
/// this scope. Keep that ground off personal pictures and colours.
pub(super) struct GridGround(bool);

pub(super) fn ground_operation() -> Option<theme_access::Operation> {
    visual::theme::with(|theme| {
        if theme.puppet.is_some() {
            Some(theme_access::Operation::ReadPointer)
        } else if theme.wave_field.is_some()
            || theme.route.is_some()
            || theme.optics.is_some()
            || theme.braid.is_some()
            || theme.photogram.is_some()
            || theme.contours.is_some()
            || theme.growth.is_some()
            || theme.magnetism.is_some()
            || theme.strings.is_some()
            || theme.granular.is_some()
            || theme.flock.is_some()
            || theme.inlay.is_some()
        {
            Some(theme_access::Operation::ReactToWindows)
        } else {
            None
        }
    })
}

impl GridGround {
    pub(super) fn enter(state: &DesktopState, index: Option<usize>) -> Self {
        let operation = ground_operation();
        let reactive = operation.is_some_and(|op| {
            index.is_some_and(|i| living_background::output_shows_built_in(state, i))
                && theme_access::allows(state, op)
        });
        Self(REACTIVE_GROUND.replace(reactive))
    }
}

impl Drop for GridGround {
    fn drop(&mut self) {
        REACTIVE_GROUND.set(self.0);
    }
}

/// The grid is composed separately from the pictures. Its labels always
/// keep the checked ground when a print is enabled, even while it loads.
pub(super) fn print_ground() -> Option<[u8; 4]> {
    (DesktopPrint::current().is_some() || REACTIVE_GROUND.get()).then(desktop_background_rgba)
}

/// Admit decorative artwork as a unit after composing the real controls.
/// Count placements even when outputs share immutable pixels. The retained
/// background has fewer raster slots than a full protocol scene.
pub(super) fn art_fits(state: &DesktopState, solids: usize, layers: usize, bytes: usize) -> bool {
    let images = state.background_rasters.len() + layers;
    let ground = state.background.len() + solids + images;
    let visible = state.scene.len() + state.scene_rasters.len();
    let capture = state.capture_scene.len() + state.capture_scene_rasters.len();
    images <= retained_scene::MAX_BACKGROUND_RASTERS
        && ground + visible.max(capture) <= SCENE_ELEMENT_BUDGET
        && ground + visible + capture <= DESKTOP_SCENE_ELEMENT_BUDGET
        && bytes
            + state
                .background_rasters
                .iter()
                .chain(&state.scene_rasters)
                .chain(&state.capture_scene_rasters)
                .map(|r| r.image.pixels.len())
                .sum::<usize>()
            <= MAX_DESKTOP_RASTER_BYTES
}

/// Place the complete set behind the desktop grid. A caller with sound or
/// animation can suppress it when the corresponding art did not fit.
pub(super) fn append_layers<'a>(
    state: &mut DesktopState,
    layers: impl Iterator<Item = &'a RasterSceneElement> + Clone,
) -> bool {
    let (count, bytes) = layers
        .clone()
        .fold((0, 0), |(n, b), r| (n + 1, b + r.image.pixels.len()));
    if !art_fits(state, 0, count, bytes) {
        return false;
    }
    let before = state.background.len() as u32;
    state
        .background_rasters
        .extend(layers.cloned().map(|mut layer| {
            layer.solid_elements_before = before;
            layer
        }));
    true
}

fn targets(state: &ProtocolDesktopState, preferences: &visual::Preferences, locked: bool) -> Key {
    let print = if locked {
        None
    } else {
        DesktopPrint::current()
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
                    print: if background == Background::BuiltIn {
                        print
                    } else {
                        None
                    },
                    background,
                })
            })
            .collect(),
    };
    // A print is optional. On a wall of large displays prioritise personal
    // pictures, and fall back to the theme's colour for the rest.
    if print.is_some() && validate_budget(&key).is_err() {
        for target in &mut key.targets {
            target.print = None;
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
        if target.print.is_none() && !matches!(target.background, Background::Image { .. }) {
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

/// Decode a built-in illustration once per preparation, on the same worker
/// as personal pictures.
fn illustration(print: DesktopPrint) -> Result<Image, String> {
    let bitmap =
        seeddesk_core::icon::decode_png_with_max_pixels(print.png(), visual::MAX_IMAGE_PIXELS)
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
            let pixel = match target.print {
                Some(print) => print.sample(source, [width, height], [x, y]),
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

fn prepare(key: Key, store: Store) -> std::result::Result<(Key, Vec<Art>), String> {
    validate_budget(&key)?;
    let mut images = BTreeMap::new();
    let print = key
        .targets
        .iter()
        .find_map(|target| target.print)
        .map(illustration)
        .transpose()?;
    let mut art = Vec::new();
    for target in &key.targets {
        let (rgba, image) = match &target.background {
            Background::BuiltIn => {
                let image = if let (Some(_), Some(source)) = (target.print, print.as_ref()) {
                    Some(raster(target, source)?)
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
                let (sender, receiver) = mpsc::sync_channel(1);
                let requested = key.clone();
                cache.requested = Some(key.clone());
                match std::thread::Builder::new()
                    .name("background-pixels".into())
                    .spawn(move || {
                        let _ = sender.send(prepare(requested, store));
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
                        && target.print == held.target.print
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
    if DesktopPrint::current().is_some() && !generation_state(state).locked() {
        let key = targets(state, &visual::current().preferences, false);
        BACKGROUNDS.with(|held| {
            let mut caches = held.borrow_mut();
            let cache = &mut caches[0];
            if cache.requested.as_ref() != Some(&key) || cache.receiver.is_some() {
                let store = Store::new(visual::directory_for_home(home));
                let (key, art) = prepare(key, store).expect("the gallery's desktop print");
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
    let (_, art) = prepare(targets(state, preferences, locked), store.clone())?;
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
/// in. Only the desktop can be waiting for an authorised theme's artwork.
pub(super) fn backgrounds_preparing(locked: bool) -> bool {
    BACKGROUNDS.with(|held| held.borrow()[usize::from(locked)].receiver.is_some())
        || (!locked
            && (contours::preparing()
                || optics::preparing()
                || growth::preparing()
                || strings::preparing()
                || flock::preparing()
                || photogram::preparing()
                || magnetism::preparing()
                || puppet::preparing()))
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
        let (_, held) = prepare(key.clone(), Store::new(fixture.path().to_owned())).unwrap();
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
        assert_eq!(key.targets[0].print, Some(DesktopPrint::Koi));
        let fixture = tempfile::tempdir().unwrap();
        let store = Store::new(fixture.path().to_owned());
        let (_, art) = prepare(key, store.clone()).unwrap();
        let placed = placements(art, &mut Vec::new());
        let landscape = &placed[0].image;
        let (pixels, remainder) = landscape.pixels.as_chunks::<4>();
        assert!(remainder.is_empty());
        assert!(pixels.iter().any(|pixel| *pixel != pixels[0]));
        state.outputs[0].width = 180;
        state.outputs[0].height = 320;
        let (_, art) = prepare(targets(&state, &preferences, false), store).unwrap();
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
        let plain =
            |locked, prefs: &Preferences| targets(&state, prefs, locked).targets[0].print.is_none();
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
        let (_, art) = prepare(targets(&state, &loaded.preferences, false), store.clone()).unwrap();
        assert_eq!(art[0].image.as_ref().unwrap().pixels[0], 40);
        assert_eq!(art[1].rgba, [9, 10, 11, 255]);
        let (_, locked) =
            prepare(targets(&state, &loaded.preferences, true), store.clone()).unwrap();
        assert!(locked
            .iter()
            .all(|art| art.rgba == [12, 13, 14, 255] && art.image.is_none()));
        state.outputs.swap(0, 1);
        state.displays.swap(0, 1);
        state.displays[1].scale_percent = 200;
        let (_, reordered) =
            prepare(targets(&state, &loaded.preferences, false), store.clone()).unwrap();
        assert_eq!(reordered[0].rgba, [9, 10, 11, 255]);
        let pixels = reordered[1].image.as_ref().unwrap();
        assert_eq!((pixels.width, pixels.height), (4, 4));
        assert_eq!(pixels.pixels[0], 40);
        state.displays[0].name = "card0-DP-3".into();
        let (_, hotplugged) =
            prepare(targets(&state, &loaded.preferences, false), store.clone()).unwrap();
        assert_eq!(hotplugged[0].rgba, [5, 6, 7, 255]);
        let mut all = loaded.preferences.clone();
        all.apply_to_all(background);
        let (_, unified) = prepare(targets(&state, &all, false), store.clone()).unwrap();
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
}

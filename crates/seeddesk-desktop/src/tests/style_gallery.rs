//! Software composition of the real shell scene for picture diagnostics.
use super::*;
use crate::scene_primitives::reference;
use seeddesk_core::desktop_protocol::{BackdropBlur, ScenePrimitive, ShapedBox};
use seeddesk_ui::appearance::theme::probe as gallery_theme; // style-gallery: theme
use seeddesk_ui::appearance::{self as visual, Snapshot, TextSize};

// Replayed against older production baselines lacking API 79/80 types/fields; read optional
// placement fields from the wire while still rejecting malformed lists.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct GalleryBox {
    solid_elements_before: u32,
    value: ShapedBox,
    #[serde(default)]
    clip: Vec<SceneRect>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct GalleryBackdrop {
    solid_elements_before: u32,
    value: BackdropBlur,
    #[serde(default)]
    clip: Vec<SceneRect>,
}

/// The single dispatch point for reference painting. Each kind of scene
/// element has an arm here, leaving ordering, clipping and output unchanged.
enum Paint<'a> {
    Solid(&'a SolidSceneElement, bool),
    Raster(&'a RasterSceneElement, bool),
    Primitive(&'a ScenePrimitive),
    Placed(ScenePrimitive, &'a [SceneRect]),
}

#[derive(Clone)]
pub(super) struct Picture {
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) pixels: Vec<u8>,
    pub(super) trusted: Vec<u8>,
}

impl Picture {
    pub(super) fn new(width: usize, height: usize, rgba: [u8; 4]) -> Self {
        Self {
            width,
            height,
            pixels: rgba.repeat(width * height),
            trusted: vec![0; width * height],
        }
    }

    fn blend(&mut self, x: usize, y: usize, rgba: [u8; 4], trusted: bool) {
        let offset = y * self.width + x;
        let pixel = &mut self.pixels[offset * 4..][..4];
        for (to, from) in pixel.iter_mut().zip(rgba) {
            *to = (u16::from(from) + (u16::from(*to) * u16::from(255 - rgba[3]) + 127) / 255)
                .min(255) as u8;
        }
        if rgba[3] > 0 {
            self.trusted[offset] = u8::from(trusted);
        }
    }

    fn paint(&mut self, paint: Paint<'_>, output: Rect, scale: u32) {
        let (rectangle, is_trusted) = match paint {
            Paint::Solid(s, trusted) => (s.rectangle, trusted),
            Paint::Raster(r, trusted) => (r.rectangle, trusted),
            Paint::Placed(primitive, clip) => {
                let before = self.pixels.clone();
                self.primitive(&primitive, output, scale);
                if clip.is_empty() {
                    for (index, (pixel, old)) in self
                        .pixels
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .zip(before.as_chunks::<4>().0)
                        .enumerate()
                    {
                        if pixel != old {
                            self.trusted[index] = 0;
                        }
                    }
                    return;
                }
                // Drawn whole over a copy, of which only the clip is kept.
                let kept = clip
                    .iter()
                    .map(|rectangle| self.device(*rectangle, output, scale))
                    .collect::<Vec<_>>();
                for (index, (pixel, old)) in self
                    .pixels
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(before.as_chunks::<4>().0)
                    .enumerate()
                {
                    let (x, y) = ((index % self.width) as i64, (index / self.width) as i64);
                    if !kept.iter().any(|&(left, top, right, bottom)| {
                        left <= x && x < right && top <= y && y < bottom
                    }) {
                        *pixel = *old;
                    } else if *pixel != *old {
                        self.trusted[index] = 0;
                    }
                }
                return;
            }
            Paint::Primitive(primitive) => {
                let before = self.pixels.clone();
                self.primitive(primitive, output, scale);
                for (index, (pixel, old)) in self
                    .pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(before.as_chunks::<4>().0)
                    .enumerate()
                {
                    if pixel != old {
                        self.trusted[index] = 0;
                    }
                }
                return;
            }
        };
        let origin_x = i64::from(output.x) * i64::from(SCENE_UNITS_PER_PIXEL);
        let origin_y = i64::from(output.y) * i64::from(SCENE_UNITS_PER_PIXEL);
        let left = scene_device_pixel(i64::from(rectangle.x) - origin_x, scale);
        let top = scene_device_pixel(i64::from(rectangle.y) - origin_y, scale);
        let right = scene_device_pixel(rectangle.right() - origin_x, scale);
        let bottom = scene_device_pixel(rectangle.bottom() - origin_y, scale);
        for y in top.max(0)..bottom.min(self.height as i64) {
            for x in left.max(0)..right.min(self.width as i64) {
                let rgba = match paint {
                    Paint::Solid(s, _) => s.rgba,
                    Paint::Primitive(_) | Paint::Placed(..) => {
                        unreachable!("primitives are drawn whole")
                    }
                    Paint::Raster(r, _) => {
                        let sx = (x - left) as usize;
                        let sy = (y - top) as usize;
                        assert_eq!(right - left, i64::from(r.image.width));
                        assert_eq!(bottom - top, i64::from(r.image.height));
                        r.image.pixels[(sy * r.image.width as usize + sx) * 4..][..4]
                            .try_into()
                            .unwrap()
                    }
                };
                self.blend(x as usize, y as usize, rgba, is_trusted);
            }
        }
    }

    fn device(&self, rectangle: SceneRect, output: Rect, scale: u32) -> (i64, i64, i64, i64) {
        let origin_x = i64::from(output.x) * i64::from(SCENE_UNITS_PER_PIXEL);
        let origin_y = i64::from(output.y) * i64::from(SCENE_UNITS_PER_PIXEL);
        let left = scene_device_pixel(i64::from(rectangle.x) - origin_x, scale);
        let top = scene_device_pixel(i64::from(rectangle.y) - origin_y, scale);
        (
            left,
            top,
            scene_device_pixel(rectangle.right() - origin_x, scale).max(left + 1),
            scene_device_pixel(rectangle.bottom() - origin_y, scale).max(top + 1),
        )
    }

    /// One GPU primitive over the whole picture, by the reference the
    /// broker's GLES drawing is held to. Every pixel the picture holds is
    /// opaque, so its straight and premultiplied colours are the same.
    fn primitive(&mut self, primitive: &ScenePrimitive, output: Rect, scale: u32) {
        let mut canvas = reference::RgbaCanvas {
            pixels: &mut self.pixels,
            size: [self.width as u32, self.height as u32],
            viewport: SceneRect::from_logical(output),
            scale_percent: scale,
        };
        match primitive {
            ScenePrimitive::Box(value) => reference::draw_shaped_box(&mut canvas, value),
            ScenePrimitive::Backdrop(value) => reference::draw_backdrop_blur(&mut canvas, value),
        }
        .expect("a primitive the generation composed draws on its reference");
    }

    fn primitives(&mut self, primitives: &[ScenePrimitive], output: Rect, scale: u32) {
        for primitive in primitives {
            self.paint(Paint::Primitive(primitive), output, scale);
        }
    }

    pub(super) fn scene(
        &mut self,
        solids: &[SolidSceneElement],
        rasters: &[RasterSceneElement],
        output: Rect,
        scale: u32,
    ) {
        self.scene_boxes(solids, rasters, &[], &[], &[], &[], output, scale);
    }

    pub(super) fn scene_trusted(
        &mut self,
        solids: &[SolidSceneElement],
        rasters: &[RasterSceneElement],
        trusted_solids: &[bool],
        trusted_rasters: &[bool],
        output: Rect,
        scale: u32,
    ) {
        self.scene_boxes(
            solids,
            rasters,
            trusted_solids,
            trusted_rasters,
            &[],
            &[],
            output,
            scale,
        );
    }

    /// The scene in its painter's order, with what the skins placed among it:
    /// front to back at one insertion point, rasters, backdrops, then boxes.
    #[allow(clippy::too_many_arguments)]
    fn scene_boxes(
        &mut self,
        solids: &[SolidSceneElement],
        rasters: &[RasterSceneElement],
        trusted_solids: &[bool],
        trusted_rasters: &[bool],
        boxes: &[GalleryBox],
        backdrops: &[GalleryBackdrop],
        output: Rect,
        scale: u32,
    ) {
        let mut ordered = Vec::new();
        let mut raster = rasters.iter().enumerate().peekable();
        let mut boxes = boxes.iter().peekable();
        let mut backdrops = backdrops.iter().peekable();
        for index in 0..=solids.len() {
            while raster
                .peek()
                .is_some_and(|(_, r)| r.solid_elements_before as usize == index)
            {
                let (raster_index, item) = raster.next().unwrap();
                let is_trusted = trusted_rasters.get(raster_index).copied().unwrap_or(false);
                ordered.push(Paint::Raster(item, is_trusted));
            }
            while let Some(placed) =
                backdrops.next_if(|placed| placed.solid_elements_before as usize == index)
            {
                ordered.push(Paint::Placed(
                    ScenePrimitive::Backdrop(placed.value.clone()),
                    &placed.clip,
                ));
            }
            while let Some(placed) =
                boxes.next_if(|placed| placed.solid_elements_before as usize == index)
            {
                ordered.push(Paint::Placed(
                    ScenePrimitive::Box(placed.value.clone()),
                    &placed.clip,
                ));
            }
            if let Some(solid) = solids.get(index) {
                let is_trusted = trusted_solids.get(index).copied().unwrap_or(false);
                ordered.push(Paint::Solid(solid, is_trusted));
            }
        }
        assert!(
            raster.next().is_none(),
            "raster insertion point exceeds the scene"
        );
        for layer in ordered.into_iter().rev() {
            self.paint(layer, output, scale);
        }
    }

    pub(super) fn keep(&self, label: &str) {
        let Some(directory) = std::env::var_os("SEEDDESK_APP_FRAME_DIR") else {
            return;
        };
        let directory = std::path::Path::new(&directory);
        assert!(directory.is_absolute());
        fs::create_dir_all(directory).unwrap();
        let png =
            seeddesk_core::png::encode_rgba(self.width as u32, self.height as u32, &self.pixels)
                .unwrap();
        let path = directory.join(format!("{label}.png"));
        seeddesk_atomic_file::write(&path, png).unwrap();
        let (w, h) = (self.width, self.height); // style-gallery: theme
        keep_trusted_mask(&path, w, h, &self.trusted); // style-gallery: theme
    }
}

/// Deterministic Start menu rows for style-gallery captures so `start-menu`
/// and `start-menu-search` never depend on host-installed `.desktop` entries
/// or icon PNGs on the worker running the gallery.
pub(super) struct GalleryStartMenu {
    _catalog: program::TestCatalog,
    _entries: tempfile::TempDir,
    previous: Option<MenuList>,
}

impl Drop for GalleryStartMenu {
    fn drop(&mut self) {
        MENU_ITEMS.with(|cache| *cache.borrow_mut() = self.previous.take());
        reset_menu_session();
    }
}

impl GalleryStartMenu {
    pub(super) fn install() -> Self {
        let catalog = program::hold_test_catalog();
        let previous = MENU_ITEMS.with(|cache| cache.borrow_mut().take());
        let entries = tempfile::tempdir().expect("gallery start menu entries");
        let rows = [
            (
                "calculator",
                "Calculator",
                "Calculate numbers and expressions",
                "Utility",
            ),
            (
                "calendar",
                "Calendar",
                "Plan days and upcoming events",
                "Office",
            ),
            ("clock", "Clock", "Timers, alarms and world time", "Utility"),
            (
                "file-explorer",
                "File Explorer",
                "Browse files and folders",
                "System",
            ),
            ("notepad", "Notepad", "Write and edit plain text", "Utility"),
            ("paint", "Paint", "Draw and edit pictures", "Graphics"),
            ("seedterm", "SeedTerm", "Open a terminal shell", "System"),
            (
                "settings",
                "Settings",
                "Adjust desktop appearance and devices",
                "Settings",
            ),
            (
                "task-manager",
                "Task Manager",
                "Watch running programs and memory",
                "System",
            ),
        ];
        for (id, name, comment, category) in rows {
            seeddesk_atomic_file::write(
                entries.path().join(format!("{id}.desktop")),
                format!(
                    "[Desktop Entry]\nType=Application\nName={name}\nComment={comment}\nExec=/bin/sh\nCategories={category};\n"
                ),
            )
            .expect("write gallery desktop entry");
        }
        reset_menu_session();
        catalog.publish(entries.path());
        let _ = menu_items();
        reset_menu_session();
        Self {
            _catalog: catalog,
            _entries: entries,
            previous,
        }
    }
}

pub(super) fn scene_picture(state: &DesktopState) -> Picture {
    let output = state.outputs[0];
    let scale = state.displays[0].scale_percent;
    let width = scene_device_pixel(
        i64::from(output.width) * i64::from(SCENE_UNITS_PER_PIXEL),
        scale,
    ) as usize;
    let height = scene_device_pixel(
        i64::from(output.height) * i64::from(SCENE_UNITS_PER_PIXEL),
        scale,
    ) as usize;
    // As the broker composes them: the desktop's art, its primitives over it,
    // then — the windows being absent — the scene's primitives under the
    // scene's own art.
    let gpu = &state.appearance.gpu_scene;
    let mut picture = Picture::new(width, height, state.appearance.background_rgba);
    // Behind everything, where the plain colour was: the theme's living
    // background, by the evaluator written beside its GLSL.
    let size = [picture.width as u32, picture.height as u32]; // style-gallery: theme
    super::super::living_background::fill(&mut picture.pixels, size, state); // style-gallery: theme
    picture.scene(&state.background, &state.background_rasters, output, scale);
    picture.primitives(&gpu.background, output, scale);
    picture.primitives(&gpu.scene, output, scale);
    let wire = serde_json::to_value(gpu).expect("the scene has a wire representation");
    let boxes = wire
        .get("scene_boxes")
        .cloned()
        .map_or_else(Vec::new, |wire| {
            serde_json::from_value::<Vec<GalleryBox>>(wire)
                .expect("present placed boxes have valid wire data")
        });
    let backdrops = wire
        .get("scene_backdrops")
        .cloned()
        .map_or_else(Vec::new, |wire| {
            serde_json::from_value::<Vec<GalleryBackdrop>>(wire)
                .expect("present placed backdrops have valid wire data")
        });
    let trusted = (Vec::<bool>::new(), Vec::<bool>::new());
    let trusted = scene_trusted_or(state.scene_id, trusted); // style-gallery: theme
    picture.scene_boxes(
        &state.scene,
        &state.scene_rasters,
        &trusted.0,
        &trusted.1,
        &boxes,
        &backdrops,
        output,
        scale,
    );
    let overlay = &state.appearance.decorative_overlay;
    if !overlay.is_empty() {
        let overlay_boxes = serde_json::to_value(&overlay.boxes)
            .ok()
            .and_then(|wire| serde_json::from_value::<Vec<GalleryBox>>(wire).ok())
            .unwrap_or_default();
        picture.scene_boxes(
            &overlay.elements,
            &[],
            &[],
            &[],
            &overlay_boxes,
            &[],
            output,
            scale,
        );
    }
    // Last, as the broker runs it over the composed display: the theme's
    // screen effect, by the evaluator written beside its GLSL.
    let size = [picture.width as u32, picture.height as u32]; // style-gallery: theme
    super::super::screen_effect::draw_over(&mut picture.pixels, size, output, scale, state); // style-gallery: theme
    picture
}

/// The scene around `centre` — `half` device pixels to each side — kept
/// enlarged `zoom` times, pixel for pixel, so that something drawn as small
/// as the pointer's decoration can be seen.
pub(super) fn keep_scene_around(
    state: &DesktopState,
    label: &str,
    centre: Point,
    half: usize,
    zoom: usize,
) {
    let picture = scene_picture(state);
    let scale = f64::from(state.displays[0].scale_percent) / 100.0;
    let output = state.outputs[0];
    let device = |value: f64, origin: i32, limit: usize| {
        (((value - f64::from(origin)) * scale).round().max(0.0) as usize)
            .clamp(half, limit.saturating_sub(half).max(half))
    };
    let (x, y) = (
        device(centre.x, output.x, picture.width),
        device(centre.y, output.y, picture.height),
    );
    let side = half * 2 * zoom;
    let mut kept = Picture::new(side, side, [0, 0, 0, 255]);
    for row in 0..side {
        for column in 0..side {
            let (from_x, from_y) = (x - half + column / zoom, y - half + row / zoom);
            if from_x < picture.width && from_y < picture.height {
                let from_pixel = from_y * picture.width + from_x;
                let to_pixel = row * side + column;
                let from = from_pixel * 4;
                let to = to_pixel * 4;
                kept.pixels[to..to + 4].copy_from_slice(&picture.pixels[from..from + 4]);
                kept.trusted[to_pixel] = picture.trusted[from_pixel];
            }
        }
    }
    kept.keep(label);
}

pub(super) fn keep_scene(state: &DesktopState, label: &str) {
    let picture = scene_picture(state);
    picture.keep(label);
    assert!(
        picture
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p != &picture.pixels[..4]),
        "{label} painted no shell"
    );
}

#[test]
fn composed_scene_preserves_order_alpha_and_raster_placement() {
    let output = rect(-1, -1, 2, 2);
    let full = SceneRect::from_logical(output);
    let solid = SolidSceneElement {
        rectangle: full,
        rgba: [128, 0, 0, 128],
        pointer_opaque: false,
    };
    let pixels: Arc<[u8]> = [0, 64, 0, 64].repeat(4).into();
    let image = RasterImage {
        id: raster_image_identity(2, 2, &pixels),
        width: 2,
        height: 2,
        pixels,
    };
    let raster = RasterSceneElement {
        rectangle: full,
        solid_elements_before: 0,
        image: Arc::new(image),
        pointer_opaque: false,
    };
    let mut picture = Picture::new(2, 2, [0, 0, 0, 255]);
    picture.scene(&[solid], &[raster], output, 100);
    assert_eq!(picture.pixels, [96, 64, 0, 255].repeat(4));
}

#[test]
fn style_gallery_shell() {
    let pictures = std::env::var_os("SEEDDESK_APP_FRAME_DIR").is_some();
    // The session's home is the process's for good once a desktop has
    // adopted it, so one Desktop folder outlives every profile.
    let home = desktop_session(&[(b"Pictures", true), (b"notes.txt", false)]);
    let checked = TextSize::CHECKED
        .map(|size| (size, false))
        .into_iter()
        .chain([(TextSize::STANDARD, true)]);
    let checked = gallery_theme::style_gallery_profiles(checked); // style-gallery: theme
    for (size, contrast) in checked {
        // An ordinary run draws both 100% profiles, so it draws one after
        // another exactly as the gallery does.
        if !pictures && size != TextSize::STANDARD {
            continue;
        }
        // Each profile runs on its own thread because held-key state is thread-local and earlier
        // fixtures leave keys (e.g., Print, Return) pressed, which would otherwise swallow presses
        // in later profiles.
        std::thread::scope(|scope| {
            let drawn = scope.spawn(|| shell_profile(home.path(), size, contrast, pictures));
            if let Err(panic) = drawn.join() {
                std::panic::resume_unwind(panic);
            }
        });
    }
}

fn shell_profile(home: &std::path::Path, size: TextSize, contrast: bool, pictures: bool) {
    let _restore = AppearanceGuard::capture();
    let _clock = StableTargetClock::new();
    let _secret = crate::polkit::hold_test_secret();
    adopt_session_home(home.to_str().unwrap()).unwrap();
    complete_desktop_read();
    {
        let mut snapshot = Snapshot::default();
        snapshot.preferences.text_size = size;
        snapshot.preferences.high_contrast = contrast;
        let snapshot = gallery_theme::style_gallery(snapshot); // style-gallery: theme
        visual::adopt(snapshot);
        let profile = format!(
            "text-{}{}",
            size.percent(),
            if contrast { "-contrast" } else { "" }
        );
        let show = |name: &str, mut state: DesktopState| {
            if pictures || matches!(name, "bar" | "start-menu" | "lock-screen-cards") {
                let _ = refresh_status(&state);
                fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
                // Settles only the motion clock so fading-in menus appear and closed ones finish
                // fading out without tripping notice/lock timers (the Original baseline has no
                // transition).
                let _ = advance_motion(&mut state, SETTLED_TRANSITIONS_MICROS); // style-gallery: theme
                advance_session_scenes(SETTLED_TRANSITIONS_MICROS); // style-gallery: theme
                super::super::backgrounds::prepare_gallery_print(&state, home); // style-gallery: theme
                refresh_scene(&mut state);
                assert!(!surfaces_in_motion(), "{name}: mid-way"); // style-gallery: theme
                let label = format!("{name}-{profile}");
                // Composing a whole screen is most of a picture's cost, and
                // the state above is built whether it is kept or not. A
                // baseline, which drops the marked line, keeps every one.
                let kept = true;
                let kept = kept && gallery_theme::style_gallery_keeps(&label); // style-gallery: theme
                if kept {
                    keep_scene(&state, &label);
                }
            }
        };
        show("bar", ticked_desk_state());
        super::pointer_flair::keep_gallery_frames(&profile); // style-gallery: theme
        let status = status_state();
        ordinary_status(&status);
        show("bar-status-connected", status.clone());
        // The microphone's two dots: amber while the desktop has no answer
        // about recording, red while a program records the microphone.
        for (name, activity) in [
            ("bar-microphone-unknown", sound::CaptureActivity::default()),
            (
                "bar-microphone-recording",
                sound::CaptureActivity {
                    known: true,
                    microphone_running: 1,
                    ..sound::CaptureActivity::default()
                },
            ),
        ] {
            status_with_sound(
                &status,
                &sound::StandInMachine {
                    activity: Some(activity),
                    ..ordinary_machine()
                },
            );
            show(name, status.clone());
        }
        for (name, state) in [
            ("unknown", NetworkState::Unknown),
            ("off", NetworkState::Off),
            ("disconnected", NetworkState::Disconnected),
            ("connecting", NetworkState::Connecting),
        ] {
            let mut network = connected_network();
            network.state = state;
            machine(
                &status,
                &ordinary_machine(),
                SystemStatus {
                    network,
                    bluetooth: BluetoothStatus::default(),
                },
            );
            show(&format!("bar-network-{name}"), status.clone());
        }
        for (name, powered, connected) in
            [("off", false, 0), ("idle", true, 0), ("connected", true, 1)]
        {
            machine(
                &status,
                &ordinary_machine(),
                SystemStatus {
                    network: connected_network(),
                    bluetooth: BluetoothStatus {
                        checked: true,
                        service: true,
                        adapter: true,
                        powered,
                        connected,
                        connected_name: (connected != 0).then(|| "Headphones".into()),
                        connected_devices: Vec::new(),
                    },
                },
            );
            show(&format!("bar-bluetooth-{name}"), status.clone());
        }
        let mut muted = ordinary_machine();
        muted.output.as_mut().unwrap().muted = true;
        machine(
            &status,
            &muted,
            SystemStatus {
                network: connected_network(),
                bluetooth: BluetoothStatus::default(),
            },
        );
        show("bar-audio-muted", status.clone());
        with_bluetooth(&status);
        show("bar-bluetooth", status.clone());
        let mut tooltip = status.clone();
        tooltip.pointer = centre_of(button_rect(&tooltip, SystemButton::Audio));
        show("tooltip", tooltip);
        let _warnings = hold_warnings(3);
        show("bar-warnings", ticked_desk_state());
        let tray = publishing(
            ticked_desk_state(),
            &[
                ("Available", Some([40, 190, 120, 255])),
                ("Missing icon", None),
            ],
        );
        show("bar-tray-icons", tray);
        let tray = publishing_menu(
            ticked_desk_state(),
            vec![
                published_menu_row(1, "Show", Vec::new()),
                published_menu_row(2, "Quit", Vec::new()),
            ],
        );
        let _ = refresh_status(&tray);
        fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
        if let Some((rectangle, _)) = tray_item_boxes(&tray).first() {
            let aim = centre_of(*rectangle);
            let tray = press_button_at(tray, aim.x, aim.y, CONTEXT_MENU_BUTTON).0;
            show("tray-menu", tray);
        } else if pictures {
            // The 75% settings panel is below the live shell's fixed minimum
            // width, so its bar withholds program tray icons. The gallery can
            // still inspect the real menu painter at this checked text size.
            let output = tray.outputs[0];
            let anchor = rect(
                output.right() - 240,
                bar_rect(shell(output)).y,
                24,
                bar_height(),
            );
            let entries = tray_items();
            let layout = tray_menu_layout(shell(output), anchor, &entries[0].entries, &[]).unwrap();
            let mut solids = Vec::new();
            push_tray_menu(
                &mut solids,
                OutputGrid::of(&tray, 0),
                &layout,
                centre_of(layout.panels[0].rows[0].rectangle),
                true,
            );
            if visual::high_contrast() {
                for element in &mut solids {
                    element.rgba = visual::contrasted_premultiplied(
                        element.rgba,
                        visual::Ink::of_box(
                            i64::from(element.rectangle.width),
                            i64::from(element.rectangle.height),
                            i64::from(2 * SCENE_UNITS_PER_PIXEL),
                        ),
                    );
                }
            }
            solids.reverse();
            let mut picture = Picture::new(1920, 1080, tray.appearance.background_rgba);
            picture.scene(&solids, &[], output, 100);
            picture.keep(&format!("tray-menu-{profile}"));
            let directory = std::env::var_os("SEEDDESK_APP_FRAME_DIR").unwrap();
            seeddesk_atomic_file::write(std::path::Path::new(&directory).join(format!("tray-menu-{profile}-availability.txt")), "The live shell withholds program tray icons at this text size. This fixture draws its menu painter at a fixed bar anchor.\n").unwrap();
        }
        {
            let _start_menu = GalleryStartMenu::install();
            show("start-menu", open_desk_menu(ticked_desk_state()));
            let searched = open_desk_menu(ticked_desk_state());
            update_menu_query(|editor| editor.insert_str("term"));
            show("start-menu-search", searched);
            reset_menu_session();
        }
        show(
            "context-menu",
            open_desktop_menu_by_pressing(desk_state(), Point { x: 800.0, y: 400.0 }),
        );
        let mut grouped = grouped_desk();
        let chip = grouped_chip(&grouped);
        grouped = press_in(grouped, chip).0;
        show("window-list", grouped);
        show("switcher", tab(grouped_desk(), alt()));
        show("calendar", open_calendar_panel(ticked_desk_state()));
        let mut notifications = ticked_desk_state();
        add_notification(
            &mut notifications,
            published_notification(
                1,
                "Your download is ready",
                &[("open", "Open"), ("dismiss", "Dismiss")],
            ),
            true,
        );
        show("notification", notifications.clone());
        update_generation_state(&mut notifications, |g| {
            g.notification_center = Some(NotificationCenter {
                output: 0,
                selected: 0,
                first: 0,
            })
        });
        show("notification-history", notifications);
        for muted in [false, true] {
            let mut state = desk_state();
            update_generation_state(&mut state, |g| {
                g.volume = Some(VolumeNotice {
                    output: 0,
                    percent: 65,
                    muted,
                    remaining_micros: 1_000_000,
                })
            });
            show(if muted { "volume-muted" } else { "volume" }, state);
        }
        for (name, kind) in [
            ("brightness", FeedbackKind::Brightness { percent: 70 }),
            ("caps-lock-on", FeedbackKind::CapsLock { on: true }),
            ("caps-lock-off", FeedbackKind::CapsLock { on: false }),
        ] {
            let mut state = desk_state();
            update_generation_state(&mut state, |g| {
                g.feedback = Some(FeedbackNotice {
                    output: 0,
                    kind,
                    remaining_micros: 1_000_000,
                })
            });
            show(name, state);
        }
        hold_lock_forecast(Some(sample_forecast()));
        hold_lock_cards(vec![PublishedCard {
            id: "org.example.gallery".into(),
            document: status_document(),
        }]);
        let mut lock = locked_state();
        lock.outputs = vec![desk_output()];
        rehome_displays(&mut lock);
        show("lock-screen-cards", lock.clone());
        let password = type_passphrase(lock, "Example");
        show("lock-screen-password", password.clone());
        let (checking, _, _) = press_key(password, MOD_NONE, RETURN_EVDEV_CODE);
        show("lock-screen-checking", checking.clone());
        show(
            "lock-screen-refused",
            answer_attempt(
                checking,
                0,
                AuthenticationOutcome::Rejected {
                    retry_after_micros: 2_000_000,
                },
            ),
        );
        let mut prompt = desk_state();
        open_polkit_prompt(&mut prompt, 801, 91);
        show("password-prompt", prompt);
        show("focus-ring", bordered_desk_state());
        show(
            "keyboard-ring",
            ring_key(desk_state(), super_b(), FOCUS_BAR_EVDEV_CODE).0,
        );
        let mut framed = framed_state();
        framed.outputs = vec![desk_output()];
        rehome_displays(&mut framed);
        for active in [false, true] {
            for (name, control) in [
                ("idle", None),
                ("minimize", Some(TitleControl::Minimize)),
                ("maximize", Some(TitleControl::Maximize)),
                ("close", Some(TitleControl::Close)),
            ] {
                let mut state = framed.clone();
                state.focused_window = active.then_some(1);
                if let Some(control) = control {
                    state.pointer = centre_of(framed_control(&state, control));
                }
                show(
                    &format!(
                        "title-{}-{name}",
                        if active { "active" } else { "inactive" }
                    ),
                    state,
                );
            }
        }
        let snip = snipping_state(Point { x: 600.0, y: 400.0 }, &[desk_output()]);
        show("screenshot-controls", snip.clone());
        let mut video = snip;
        update_generation_state(&mut video, |g| {
            g.snip.as_mut().unwrap().kind = SnipKind::Video
        });
        show("recording-controls", video);
        let catalog = type_ahead_terminal();
        let (state, _, _) = launched_terminal(&catalog);
        show("launch-placeholder", state);
        let mut desktop = bare_desktop_state();
        desktop.outputs = vec![desk_output()];
        rehome_displays(&mut desktop);
        show("desktop-icons", desktop);
        if pictures {
            let state = desk_state();
            let mut solids = Vec::new();
            push_window_snap_preview(&mut solids, rect(240, 160, 800, 500));
            if visual::high_contrast() {
                for element in &mut solids {
                    element.rgba = visual::contrasted_premultiplied(
                        element.rgba,
                        visual::Ink::of_box(
                            i64::from(element.rectangle.width),
                            i64::from(element.rectangle.height),
                            i64::from(2 * SCENE_UNITS_PER_PIXEL),
                        ),
                    );
                }
            }
            let mut picture = Picture::new(1920, 1080, [24, 26, 30, 255]);
            solids.reverse();
            picture.scene(&solids, &[], state.outputs[0], 100);
            picture.keep(&format!("snap-preview-{profile}"));
        }
        hold_lock_forecast(None);
        hold_lock_cards(Vec::new());
    }
}

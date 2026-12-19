use seeddesk_performance_support as perf_support;

/// Composes one scene the way the desktop always composes one. The private
/// states are typed values shared by every reader, so calling straight into
/// the scene measures what a request pays.
fn refresh_scene_as_a_request_does(state: &mut DesktopState) {
    refresh_scene(state);
}

#[test]
#[ignore = "opt-in performance workload"]
fn performance_shell_refresh() {
    let mut state = desk_state();
    let windows = 8 * perf_support::scale();
    state.windows = (1..=windows)
        .map(|id| window_at(id as u64, "notepad"))
        .collect();
    state = migrate_state(state);
    perf_support::measure(
        || {
            let next_x = (state.pointer.x + 13.0) % 1800.0;
            state.set_pointer(Point {
                x: next_x,
                y: state.pointer.y,
            });
            refresh_scene_as_a_request_does(&mut state);
            assert!(!state.scene.is_empty() || !state.scene_rasters.is_empty());
            state.scene_id
        },
        windows,
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn performance_menu_compose() {
    let mut state = open_desk_menu(desk_state());
    let windows = 8 * perf_support::scale();
    state.windows = (1..=windows)
        .map(|id| window_at(id as u64, "notepad"))
        .collect();
    perf_support::measure(
        || {
            refresh_scene_as_a_request_does(&mut state);
            assert!(open_menu_output(&state).is_some());
            state.scene_id
        },
        windows,
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn performance_menu_hover_hd() {
    measure_menu_interaction(100, false);
}

#[test]
#[ignore = "opt-in performance workload"]
fn performance_menu_hover_4k() {
    measure_menu_interaction(200, false);
}

#[test]
#[ignore = "opt-in performance workload"]
fn performance_menu_scroll_hd() {
    measure_menu_interaction(100, true);
}

#[test]
#[ignore = "opt-in performance workload"]
fn performance_menu_scroll_4k() {
    measure_menu_interaction(200, true);
}

fn measure_menu_interaction(scale: u32, scroll: bool) {
    let programs = 32 * perf_support::scale();
    let (mut state, _fixture) = menu_raster_fixture(scale, programs);
    let mut step = 0;
    let rows = menu_layout(shell(state.outputs[0])).unwrap().rows.len();
    perf_support::measure(
        || {
            step = (step + 1) % (programs - rows);
            update_menu_session(|session| {
                session.first = if scroll { step } else { 0 };
                session.selected = if scroll { step } else { step % rows };
            });
            refresh_scene_as_a_request_does(&mut state);
            assert!(open_menu_output(&state).is_some());
            state.scene_id
        },
        programs,
    );
    println!(
        "MENU_SCENE solids={} rasters={} bytes={}",
        state.scene.len(),
        state.scene_rasters.len(),
        state
            .scene_rasters
            .iter()
            .map(|raster| raster.image.pixels.len())
            .sum::<usize>()
            * 2
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn performance_warnings_scroll_hd() {
    measure_warnings_scroll(100);
}

#[test]
#[ignore = "opt-in performance workload"]
fn performance_warnings_scroll_4k() {
    measure_warnings_scroll(200);
}

/// Measures one wheel notch in the warnings window (moving every visible row so all text
/// re-renders) across a 175% ultrawide, HD, and `scale` display, with `32 * scale` warnings.
fn measure_warnings_scroll(scale: u32) {
    let count = 32 * perf_support::scale();
    let _warnings = hold_snapshot(
        (0..count)
            .map(|index| {
                warnings::for_test(
                    &format!("package-{index}"),
                    &format!("libreoffice-component-{index:03}"),
                    &format!(
                        "4:24.2.{index}-0ubuntu0.24.04.1 installed; 4:24.8.{index}-0ubuntu1 available"
                    ),
                )
            })
            .collect(),
    );
    let mut state = scaled_desktop(scale);
    state.outputs = [(0, 1920, 1080), (1920, 1920, 1080), (3840, 1966, 823)]
        .into_iter()
        .map(|(x, width, height)| Rect {
            x,
            y: 0,
            width,
            height,
        })
        .collect();
    rehome_displays(&mut state);
    for (display, scale) in state.displays.iter_mut().zip([scale, 100, 175]) {
        display.scale_percent = scale;
        display.mode = mode(
            display.mode.width * scale as i32 / 100,
            display.mode.height * scale as i32 / 100,
            144_000,
        );
        display.modes = vec![display.mode];
    }
    update_generation_state(&mut state, |generation| {
        generation.warning_window = Some(WarningWindow {
            output: 0,
            first: 0,
        });
    });
    state = migrate_state(state);
    let (_, layout) = open_warning_window(&state).expect("the warning window stands open");
    let shown = layout.shown;
    let last = count - shown;
    state.pointer = centre_of(layout.rows[0].rectangle);
    let mut held = Some(state);
    let mut down = true;
    perf_support::measure(
        || {
            let state = held
                .take()
                .expect("the previous notch answered with a desktop");
            let first = owned_generation_state(&state).warning_window.unwrap().first;
            if first == last {
                down = false;
            } else if first == 0 {
                down = true;
            }
            let (answered, _) = pointer_event(
                state,
                DesktopEvent::PointerAxis {
                    vertical: if down { 1.0 } else { -1.0 },
                },
            );
            let identity = answered.scene_id;
            held = Some(answered);
            identity
        },
        count,
    );
    let state = held.expect("the last notch answered with a desktop");
    let (_, layout) = open_warning_window(&state).expect("the warning window stands open");
    // Compares rasterised text against the older coverage-run path in the same process under
    // identical load so A/B regression data does not depend on an archived build.
    let compose = |detail| {
        let state = &state;
        {
            let compositions = 64;
            let stage = seeddesk_core::clock::measurement();
            let mut scene = compose_scene(state, None, detail);
            for _ in 1..compositions {
                scene = compose_scene(state, None, detail);
            }
            let elapsed = seeddesk_core::clock::measured_since(stage) / compositions;
            let solids = scene
                .elements
                .iter()
                .filter(|element| element.rectangle.fits(layout.panel))
                .count();
            let rasters = scene
                .rasters
                .iter()
                .filter(|raster| raster.rectangle.fits(layout.panel))
                .count();
            (solids, rasters, elapsed.as_secs_f64() * 1e3)
        }
    };
    let (image_solids, image_rasters, image_ms) = compose(SceneDetail::IMAGES);
    let (run_solids, run_rasters, run_ms) = compose(SceneDetail::FULL);
    println!(
        "WARNINGS_PANEL rows={shown} images: panel_solids={image_solids} \
         panel_rasters={image_rasters} compose_ms={image_ms:.3} runs: panel_solids={run_solids} \
         panel_rasters={run_rasters} compose_ms={run_ms:.3}"
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn performance_state_migration() {
    let mut state = desk_state();
    let windows = 8 * perf_support::scale();
    state.windows = (1..=windows)
        .map(|id| window_at(id as u64, "notepad"))
        .collect();
    let wire = serde_json::to_vec(&state).unwrap();
    perf_support::measure(
        || {
            let decoded: DesktopState = serde_json::from_slice(&wire).unwrap();
            let migrated = migrate_state(decoded);
            assert_eq!(migrated.windows.len(), windows);
            migrated.scene_id
        },
        windows,
    );
}

/// Reproduces the reported image-background stall setup (3440x1440@175%, 3840x2160@200%,
/// 1920x1080@100% = 15.3M device pixels) and repeats it by `scale` since total pixel count drives
/// sampling and IPC cost.
fn background_desktop(
    store: &seeddesk_ui::appearance::Store,
    asset: &str,
) -> (DesktopState, seeddesk_ui::appearance::Preferences) {
    let mut state = desk_state();
    let logical = [(1966, 823), (1920, 1080), (1920, 1080)];
    let scales: [u32; 3] = [175, 200, 100];
    let mut x = 0;
    state.outputs = (0..perf_support::scale())
        .flat_map(|_| logical)
        .map(|(width, height)| {
            let output = rect(x, 0, width, height);
            x += width;
            output
        })
        .collect();
    rehome_displays(&mut state);
    let outputs = state.outputs.len();
    for (display, scale) in state
        .displays
        .iter_mut()
        .zip(scales.into_iter().cycle().take(outputs))
    {
        display.scale_percent = scale;
        display.mode = mode(
            display.mode.width * scale as i32 / 100,
            display.mode.height * scale as i32 / 100,
            144_000,
        );
        display.modes = vec![display.mode];
    }
    // A photograph rather than flat colour: sampling reads a different source
    // pixel for every output pixel whatever the picture is, but a compressible
    // one would flatter every byte the protocol then carries.
    let source = seeddesk_ui::appearance::Image {
        width: 1024,
        height: 1024,
        pixels: (0..1024 * 1024)
            .flat_map(|i: u32| {
                let value = i.wrapping_mul(2_654_435_761);
                [
                    (value >> 24) as u8,
                    (value >> 16) as u8,
                    (value >> 8) as u8,
                    255,
                ]
            })
            .collect(),
    };
    #[allow(clippy::disallowed_methods)]
    // atomic-write: exempt builds the fixture before anything reads it
    source
        .write(&mut std::fs::File::create(store.directory.join(format!("{asset}.rgba"))).unwrap())
        .unwrap();
    let mut preferences = seeddesk_ui::appearance::Preferences::default();
    preferences.apply_to_all(seeddesk_ui::appearance::Background::Image {
        asset: asset.to_owned(),
        placement: seeddesk_ui::appearance::Placement::Fill,
        position: [500; 2],
        backing: [18, 22, 28],
    });
    (state, preferences)
}

fn background_device_pixels(state: &DesktopState) -> usize {
    state
        .outputs
        .iter()
        .zip(&state.displays)
        .map(|(output, display)| {
            (output.width as usize * display.scale_percent as usize / 100)
                * (output.height as usize * display.scale_percent as usize / 100)
        })
        .sum()
}

/// What Apply spends before any preference is written: proving both the
/// desktop and the lock composition can be sampled at every display's native
/// device size.
#[test]
#[ignore = "opt-in performance workload"]
fn performance_background_prepare() {
    let fixture = tempfile::tempdir().unwrap();
    let store = seeddesk_ui::appearance::Store::new(fixture.path().to_owned());
    let asset = "0".repeat(32);
    let (state, preferences) = background_desktop(&store, &asset);
    let pixels = background_device_pixels(&state);
    perf_support::measure(
        || {
            crate::desktop::backgrounds::prepare_background_change(&state, &preferences, &store)
                .unwrap();
            pixels as u64
        },
        // Both compositions are sampled, so the work is twice the desktop's.
        pixels * 2,
    );
}

/// Measures response encoding, broker parsing, and raster validation for the background; all three
/// run on the compositor thread that owes every display a frame, causing visible desktop freezes.
#[test]
#[ignore = "opt-in performance workload"]
fn performance_background_roundtrip() {
    let fixture = tempfile::tempdir().unwrap();
    let store = seeddesk_ui::appearance::Store::new(fixture.path().to_owned());
    let asset = "1".repeat(32);
    let (before, preferences) = background_desktop(&store, &asset);
    let mut solids = Vec::new();
    let rasters = crate::desktop::backgrounds::rasterized_background(
        &before,
        &preferences,
        &store,
        false,
        &mut solids,
    )
    .unwrap();
    let pixels = background_device_pixels(&before);
    let mut after = before.clone();
    after.background = solids;
    after.background_rasters = rasters;
    after.background_id = seeddesk_core::desktop_protocol::composition_identity(
        &after.background,
        &after.background_rasters,
    );
    let bytes: usize = after
        .background_rasters
        .iter()
        .map(|raster| raster.image.pixels.len())
        .sum();
    // Which of the three stages the freeze is in decides what is worth
    // changing, and the answer moves with the machine, so it is reported
    // beside the measurement rather than written down once.
    let stage = seeddesk_core::clock::measurement();
    let wire = serde_json::to_vec(&after).unwrap();
    let encode = seeddesk_core::clock::measured_since(stage);
    let stage = seeddesk_core::clock::measurement();
    let decoded: DesktopState = serde_json::from_slice(&wire).unwrap();
    let parse = seeddesk_core::clock::measured_since(stage);
    let stage = seeddesk_core::clock::measurement();
    seeddesk_core::desktop_protocol::validate_migration(&before, &decoded).unwrap();
    let validate = seeddesk_core::clock::measured_since(stage);
    println!(
        "BACKGROUND_RESPONSE displays={} rasters={} decoded_bytes={bytes} wire_bytes={} \
         encode_ms={:.1} parse_ms={:.1} validate_ms={:.1}",
        after.outputs.len(),
        after.background_rasters.len(),
        wire.len(),
        encode.as_secs_f64() * 1e3,
        parse.as_secs_f64() * 1e3,
        validate.as_secs_f64() * 1e3,
    );
    perf_support::measure(
        || {
            let wire = serde_json::to_vec(&after).unwrap();
            let decoded: DesktopState = serde_json::from_slice(&wire).unwrap();
            seeddesk_core::desktop_protocol::validate_migration(&before, &decoded).unwrap();
            wire.len() as u64
        },
        pixels,
    );
}

/// Measures typing latency: the broker queries the shell on every keystroke before forwarding to a
/// window, scaling window count since taskbar buttons and title bars depend on it.
#[test]
#[ignore = "opt-in performance workload"]
fn performance_key_request() {
    let _skip_post_check = suspend_post_request_validation();
    let policy = desktop_policy();
    let windows = 8 * perf_support::scale();
    let mut state = desk_state();
    state.windows = (1..=windows)
        .map(|id| window_at(id as u64, "notepad"))
        .collect();
    state = migrate_state(state);
    let mut held = Some(state);
    let mut pressed = false;
    perf_support::measure(
        || {
            pressed = !pressed;
            let response = handle_request(
                BrokerRequest::Key {
                    source: KeyInputSource::Physical,
                    state: held
                        .take()
                        .expect("the previous request answered with a desktop"),
                    key: KeyPress {
                        press_serial: 0,
                        other_modifiers: false,
                        keysym: 0,
                        modifiers: MOD_NONE,
                        evdev_code: 30,
                        state: if pressed {
                            ShortcutKeyState::Pressed
                        } else {
                            ShortcutKeyState::Released
                        },
                        physical_modifiers: None,
                        broker_owned: false,
                        remote: false,
                        text: pressed.then_some('a'),
                    },
                },
                &policy,
            );
            let (answered, _, _) = expect_key(response);
            let identity = answered.scene_id;
            held = Some(answered);
            identity
        },
        windows,
    );
}

/// A mismatching request that forces full migration and scene refresh on every
/// iteration: moving a window among many windows while a full clipboard
/// history is present.
#[test]
#[ignore = "opt-in performance workload"]
fn performance_window_move_request() {
    let _skip_post_check = suspend_post_request_validation();
    use seeddesk_core::desktop_protocol::{
        ClipboardHistoryEntry, ClipboardHistoryKind, ClipboardHistorySource,
        MAX_CLIPBOARD_HISTORY_ENTRIES,
    };

    let policy = desktop_policy();
    let windows = 8 * perf_support::scale();
    let mut state = desk_state();
    state.windows = (1..=windows)
        .map(|id| {
            let mut window = window_at(id as u64, "notepad");
            window.rectangle.x = 80 + ((id as i32) % 8) * 140;
            window.rectangle.y = 80 + ((id as i32) / 8) * 90;
            window
        })
        .collect();
    state.clipboard_history = (1..=MAX_CLIPBOARD_HISTORY_ENTRIES)
        .map(|entry| ClipboardHistoryEntry {
            entry: u64::from(entry),
            copied_at: 1_700_000_000 + u64::from(entry),
            kind: ClipboardHistoryKind::Text,
            preview: format!(
                "Clipboard history entry {entry}: copied paragraph preview for desktop migration measurement"
            ),
            size: None,
            bytes: 128,
            source: ClipboardHistorySource {
                application_id: Some("notepad".to_owned()),
                client_app_id: Some("notepad".to_owned()),
            },
            saved: true,
        })
        .collect();
    state = migrate_state(state);
    let mut held = Some(state);
    let mut step = 0_i32;
    perf_support::measure(
        || {
            step = (step + 1) % 200;
            let mut next = held
                .take()
                .expect("the previous request answered with a desktop");
            next.windows[0].rectangle.x = 80 + step;
            let response = handle_request(
                BrokerRequest::Event {
                    state: next,
                    event: DesktopEvent::StateChanged,
                },
                &policy,
            );
            let (answered, _) = expect_updated(response);
            let identity = answered.scene_id;
            held = Some(answered);
            identity
        },
        windows,
    );
}

/// Applies `SEEDDESK_MOTION_THEME` (defaulting to `default`) for the guard's lifetime, using
/// largest text size when `SEEDDESK_MOTION_TEXT_SIZE=largest`.
fn adopt_motion_theme(default: &str) -> (impl Drop, String) {
    struct Restore(seeddesk_ui::appearance::Snapshot);
    impl Drop for Restore {
        fn drop(&mut self) {
            window_bend::discard_fabric();
            window_bend::discard_concertina();
            let _ = take_armed_title_bar_press();
            forget_pointer_motion();
            seeddesk_ui::appearance::adopt(self.0.clone());
            forget_processor_art();
        }
    }
    let name = std::env::var("SEEDDESK_MOTION_THEME").unwrap_or_else(|_| default.into());
    assert!(
        seeddesk_ui::appearance::theme::named(&name).is_some(),
        "SEEDDESK_MOTION_THEME names a shipped theme"
    );
    let previous = seeddesk_ui::appearance::current();
    let mut snapshot = previous.clone();
    snapshot.preferences.theme =
        seeddesk_ui::appearance::theme::ThemeName::new(&name).expect("a theme name");
    let name = match std::env::var("SEEDDESK_MOTION_TEXT_SIZE").as_deref() {
        Err(_) => name,
        Ok("largest") => {
            snapshot.preferences.text_size = seeddesk_ui::appearance::TextSize::LARGEST;
            format!("{name} text=largest")
        }
        Ok(other) => panic!("SEEDDESK_MOTION_TEXT_SIZE is largest or unset, not {other}"),
    };
    seeddesk_ui::appearance::adopt(snapshot);
    forget_processor_art();
    (Restore(previous), name)
}

/// The shipped theme the motion workloads move under, chosen for as long as
/// the answer lives: the one `SEEDDESK_MOTION_THEME` names, or Paper, which
/// opens and closes menus and windows with transitions, with its text at the
/// largest size a person can choose when `SEEDDESK_MOTION_TEXT_SIZE` says
/// `largest`.
fn transitions_of_the_chosen_theme() -> (impl Drop, String) {
    adopt_motion_theme("paper")
}

/// The desk the motion workloads move on: its one 1920×1080 display drawn
/// at the render scale `SEEDDESK_MOTION_SCALE_PERCENT` names (100 unless it
/// names another, up to 200), beside `windows` windows, standing still.
fn motion_desk(windows: usize) -> (DesktopState, u32) {
    let scale = perf_support::setting("SEEDDESK_MOTION_SCALE_PERCENT", 100, 200) as u32;
    assert!(scale >= 100, "a display renders at 100 % or more");
    let mut state = desk_state();
    state.windows = (1..=windows)
        .map(|id| window_at(id as u64, "notepad"))
        .collect();
    let mut state = themed_shell::at_scale(migrate_state(state), scale);
    let _ = advance_motion(&mut state, SETTLED_TRANSITIONS_MICROS);
    refresh_scene_as_a_request_does(&mut state);
    (state, scale)
}

/// Frame-by-frame composition stats for a transition; pre-budget requested-solid/CPU-box counts are
/// gathered in an untimed pass because computing them costs a second composition.
#[derive(Default)]
struct TransitionFrames {
    compositions: usize,
    peak_solids: usize,
    peak_rasters: usize,
    peak_requested_solids: usize,
    requested_box_fallbacks: usize,
    requested_box_fallback_solids: usize,
    requested_fits: bool,
    shedding: Vec<String>,
}

impl TransitionFrames {
    fn record(&mut self, state: &DesktopState, asked: bool) {
        self.compositions += 1;
        self.peak_solids = self.peak_solids.max(state.scene.len());
        self.peak_rasters = self.peak_rasters.max(state.scene_rasters.len());
        if !asked {
            return;
        }
        let rungs = composed_rungs().expect("the frame was composed");
        if rungs != SceneRungs::TOP {
            self.shedding.push(format!(
                "{}:{:?}/{:?}",
                self.compositions, rungs.standing, rungs.moving
            ));
        }
        trace_fallbacks();
        let requested = compose_scene(state, None, SceneDetail::IMAGES);
        let (boxes, box_solids) = (take_fallbacks().len(), take_fallback_solids());
        if requested.elements.len() > self.peak_requested_solids {
            self.peak_requested_solids = requested.elements.len();
            self.requested_box_fallbacks = boxes;
            self.requested_box_fallback_solids = box_solids;
        }
        self.requested_fits &=
            composition_fits(&requested, &requested, &state.background, &state.outputs);
    }

    fn line(&self) -> String {
        format!(
            "compositions={} peak_solids={} peak_rasters={} peak_requested_solids={} of_which_processor_boxes={}/{} requested_fits={} frames_shedding_detail={} shedding=[{}]",
            self.compositions,
            self.peak_solids,
            self.peak_rasters,
            self.peak_requested_solids,
            self.requested_box_fallbacks,
            self.requested_box_fallback_solids,
            self.requested_fits,
            self.shedding.len(),
            self.shedding.join(",")
        )
    }
}

/// Steps a transition wake-up by wake-up until settled; `asked` enables the extra pre-budget
/// composition pass (omitted in timed runs).
fn compose_until_still(
    state: &mut DesktopState,
    change: impl FnOnce(&mut DesktopState),
    asked: bool,
) -> TransitionFrames {
    let mut frames = TransitionFrames {
        requested_fits: true,
        ..TransitionFrames::default()
    };
    change(state);
    refresh_scene_as_a_request_does(state);
    frames.record(state, asked);
    while let Some(wait) = motion_wake() {
        assert!(frames.compositions < 200, "a transition settles");
        advance_motion(state, wait);
        refresh_scene_as_a_request_does(state);
        frames.record(state, asked);
    }
    frames
}

#[test]
#[ignore = "opt-in performance workload"]
fn performance_menu_transition() {
    let (_theme, theme) = transitions_of_the_chosen_theme();
    let windows = 8 * perf_support::scale();
    let (mut state, scale) = motion_desk(windows);
    let still = state.scene.len();
    let open = |state: &mut DesktopState| {
        update_generation_state(state, |generation| generation.menu_output = Some(0));
    };
    let close = |state: &mut DesktopState| {
        update_generation_state(state, |generation| generation.menu_output = None);
    };
    let opening = compose_until_still(&mut state, open, true);
    let closing = compose_until_still(&mut state, close, true);
    perf_support::measure(
        || {
            compose_until_still(&mut state, open, false);
            compose_until_still(&mut state, close, false);
            state.scene_id
        },
        windows,
    );
    println!(
        "MENU_TRANSITION theme={theme} scale_percent={scale} still_solids={still} opening: {} closing: {}",
        opening.line(),
        closing.line()
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn performance_window_transition() {
    let (_theme, theme) = transitions_of_the_chosen_theme();
    let windows = 8 * perf_support::scale();
    let (mut state, scale) = motion_desk(windows);
    let mut next = 1_000;
    let mut open = |state: &mut DesktopState, asked: bool| {
        next += 1;
        let id = next;
        let frames = compose_until_still(
            state,
            |state| state.windows.push(window_at(id, "notepad")),
            asked,
        );
        state.windows.retain(|window| window.id != id);
        refresh_scene_as_a_request_does(state);
        frames
    };
    let opening = open(&mut state, true);
    perf_support::measure(
        || {
            open(&mut state, false);
            state.scene_id
        },
        windows,
    );
    println!(
        "WINDOW_TRANSITION theme={theme} scale_percent={scale} opening: {}",
        opening.line()
    );
    let maximising = compose_until_still(&mut state, |state| maximize_window(state, 1), true);
    let restoring = compose_until_still(&mut state, |state| unmaximize_window(state, 1), true);
    let minimising = compose_until_still(&mut state, |state| minimize_window(state, 1), true);
    let returning = compose_until_still(&mut state, |state| restore_window(state, 1), true);
    println!(
        "WINDOW_STATE_TRANSITION theme={theme} scale_percent={scale} maximising: {} restoring: {} minimising: {} returning: {}",
        maximising.line(),
        restoring.line(),
        minimising.line(),
        returning.line()
    );
}

#[derive(Default)]
struct DragMeasurement {
    press_cpu: Duration,
    single_display_cpu: Duration,
    cross_seam_cpu: Duration,
    reverse_cpu: Duration,
    pause_cpu: Duration,
    release_cpu: Duration,
    settle_cpu: Duration,
    drag_peak_window_deform_bytes: usize,
    pause_peak_window_deform_bytes: usize,
    settle_peak_window_deform_bytes: usize,
    peak_frame_deform_bytes: usize,
    total_deform_bytes: usize,
    drag_deformed_frames: usize,
    drag_catchup_wakes: usize,
    pause_wakes: usize,
    settle_wakes: usize,
}

#[derive(Clone, Copy)]
enum DragDeformPhase {
    Drag,
    Pause,
    Settle,
}

fn drag_theme_grants() -> Vec<theme_access::Operation> {
    use theme_access::Operation::{DeformWindows, ReactToWindows, ReadPointer};
    seeddesk_ui::appearance::theme::with(|theme| {
        let mut grants = Vec::new();
        if theme.motion.window_fabric.is_some() {
            grants.extend([DeformWindows, ReadPointer]);
        }
        if theme.motion.window_concertina.is_some() {
            for op in [DeformWindows, ReadPointer, ReactToWindows] {
                if !grants.contains(&op) {
                    grants.push(op);
                }
            }
        }
        grants
    })
}

fn drag_theme_grant_labels(grants: &[theme_access::Operation]) -> String {
    use theme_access::Operation::{DeformWindows, LinkControls, ReactToWindows, ReadPointer};
    grants
        .iter()
        .map(|op| match op {
            ReactToWindows => "ReactToWindows",
            DeformWindows => "DeformWindows",
            LinkControls => "LinkControls",
            ReadPointer => "ReadPointer",
        })
        .collect::<Vec<_>>()
        .join(",")
}

struct DragFixture {
    start_rect: Rect,
    grab: Point,
    stationary_rects: Vec<(u64, Rect)>,
    grants: Vec<theme_access::Operation>,
}

/// Three mixed-scale, mixed-refresh displays beside `windows` server-decorated
/// windows, standing still with explicit drag-theme fixture permissions ready.
fn window_drag_desk(windows: usize) -> (DesktopState, DragFixture) {
    let mut state = desk_state();
    let displays = [
        (0, 1966, 823, 175_u32, 165_000_i32),
        (1966, 1920, 1080, 200_u32, 144_000_i32),
        (3886, 1920, 1080, 100_u32, 60_000_i32),
    ];
    state.outputs = displays
        .into_iter()
        .map(|(x, width, height, _, _)| rect(x, 0, width, height))
        .collect();
    rehome_displays(&mut state);
    for (display, (_, _, _, scale, refresh_millihz)) in state.displays.iter_mut().zip(displays) {
        display.scale_percent = scale;
        display.mode = mode(
            display.mode.width * scale as i32 / 100,
            display.mode.height * scale as i32 / 100,
            refresh_millihz,
        );
        display.modes = vec![display.mode];
    }

    let start_rect = rect(1280, 160, 420, 280);
    let mut stationary_rects = Vec::with_capacity(windows.saturating_sub(1));
    state.windows = (1..=windows)
        .map(|index| {
            let id = index as u64;
            let mut window = window_at(id, "notepad").with_decoration(WindowDecoration::Server);
            window.rectangle = match index {
                1 => start_rect,
                // Placed just past the 175% -> 200% seam on display 1 so the
                // seam-crossing pull enters this stationary neighbour from
                // outside, exercising concertina alongside wobble and fabric.
                2 => rect(2180, 140, 320, 380),
                other => {
                    let slot = (other - 3) as i32;
                    match slot % 3 {
                        0 => rect(60 + (slot % 4) * 110, 80 + ((slot / 4) % 3) * 140, 300, 220),
                        1 => rect(
                            2760 + (slot % 4) * 140,
                            100 + ((slot / 4) % 3) * 160,
                            320,
                            240,
                        ),
                        _ => rect(
                            3960 + (slot % 5) * 240,
                            100 + ((slot / 5) % 3) * 160,
                            320,
                            240,
                        ),
                    }
                }
            };
            window.title = if index == 1 {
                "Drag Subject".into()
            } else {
                format!("Window {index}")
            };
            if index != 1 {
                stationary_rects.push((id, window.rectangle));
            }
            window
        })
        .collect();

    let mut state = migrate_state(state);
    let grants = drag_theme_grants();
    theme_access::grant_for_test(&mut state, &grants);
    focus_and_raise(&mut state, 1);
    let _ = advance_motion(&mut state, SETTLED_TRANSITIONS_MICROS);
    window_bend::discard_fabric();
    window_bend::discard_concertina();
    let _ = take_armed_title_bar_press();
    forget_pointer_motion();
    refresh_scene_as_a_request_does(&mut state);

    let bar = state
        .windows
        .iter()
        .find(|window| window.id == 1)
        .and_then(window_title_bar)
        .expect("carried server-decorated window has a title bar");
    let grab = Point {
        x: f64::from(bar.x + 80),
        y: f64::from(bar.y + bar.height / 2),
    };
    assert!(
        bar.contains(grab)
            && !title_controls(bar)
                .iter()
                .any(|(_, control)| control.contains(grab)),
        "grab point lies on the draggable title-bar strip"
    );
    state.set_pointer(grab);
    refresh_scene_as_a_request_does(&mut state);
    assert_eq!(state.wake_after_micros, None, "drag fixture starts idle");
    assert_eq!(
        window_bend::bends_wake(),
        None,
        "drag fixture starts with no active bend"
    );
    (
        state,
        DragFixture {
            start_rect,
            grab,
            stationary_rects,
            grants,
        },
    )
}

fn assert_drag_input_targets(
    state: &DesktopState,
    stationary_rects: &[(u64, Rect)],
    check_stationary: bool,
) {
    let scene = &state.appearance.gpu_scene;
    assert!(
        scene.accepts_window_input(1),
        "dragged window keeps accepting input"
    );
    for transform in scene.windows.iter().filter(|window| window.window == 1) {
        assert!(
            transform.takes_input(),
            "dragged window transform keeps input"
        );
        if let Some(bend) = transform.deform.as_ref() {
            assert!(
                bend.keeps_input,
                "drag deformation preserves window input targets"
            );
        }
    }
    if check_stationary {
        for &(id, expected_rect) in stationary_rects {
            assert!(
                scene.accepts_window_input(id),
                "stationary window {id} keeps accepting input"
            );
            assert_eq!(
                window_rectangle(state, id),
                expected_rect,
                "stationary window {id} stays unmoved during drag"
            );
        }
    }
}

fn record_drag_deform_bytes(
    state: &DesktopState,
    phase: DragDeformPhase,
    moving_drag: bool,
    has_wobble: bool,
    has_fabric: bool,
    measurement: &mut DragMeasurement,
) {
    let scene = &state.appearance.gpu_scene;
    let mut frame_bytes = 0_usize;
    if let Some(bend) = scene
        .windows
        .iter()
        .find(|window| window.window == 1)
        .and_then(|window| window.deform.as_ref())
    {
        if has_wobble && moving_drag {
            assert!(
                bend.frames.len() <= 4,
                "moving wobble prediction stays bounded to three intervals"
            );
        }
        if has_fabric && moving_drag {
            let point = [state.pointer.x, state.pointer.y].map(|coord| {
                coord * f64::from(seeddesk_core::desktop_protocol::SCENE_UNITS_PER_PIXEL)
            });
            assert_eq!(
                bend.at(0).displacement(point).0,
                [0.0, 0.0],
                "fabric deformation stays pinned at the pointer grip"
            );
        }
        let bytes = serde_json::to_vec(bend).unwrap().len();
        frame_bytes += bytes;
        match phase {
            DragDeformPhase::Drag => {
                measurement.drag_deformed_frames += 1;
                measurement.drag_peak_window_deform_bytes =
                    measurement.drag_peak_window_deform_bytes.max(bytes);
            }
            DragDeformPhase::Pause => {
                measurement.pause_peak_window_deform_bytes =
                    measurement.pause_peak_window_deform_bytes.max(bytes);
            }
            DragDeformPhase::Settle => {
                measurement.settle_peak_window_deform_bytes =
                    measurement.settle_peak_window_deform_bytes.max(bytes);
            }
        }
    }
    for run in scene
        .scene_presentations
        .iter()
        .chain(&scene.capture_presentations)
    {
        if let Some(bend) = run.deform.as_ref() {
            frame_bytes += serde_json::to_vec(bend).unwrap().len();
        }
    }
    measurement.peak_frame_deform_bytes = measurement.peak_frame_deform_bytes.max(frame_bytes);
    measurement.total_deform_bytes += frame_bytes;
}

/// Replays one sustained title-bar drag through the real generation input
/// path: title-bar press (`begin_window_drag`), 8 steps on display 0 (175%
/// @ 165 Hz), 16 steps across the mixed-scale seam onto display 1 (200% @
/// 144 Hz), 8 reverse steps back across the seam, an 80 ms pause while held,
/// button release, and every settle wake until the desktop is idle again.
fn replay_window_drag(
    mut state: DesktopState,
    fixture: &DragFixture,
    policy: &DesktopPolicy,
    base_clock: std::time::Instant,
    inspect: bool,
) -> (DesktopState, DragMeasurement) {
    use seeddesk_core::clock::{measurement_cpu, CpuClock};

    const STEP_MICROS: u64 = 6_061;
    const SINGLE_DISPLAY_STEPS: usize = 8;
    const CROSS_SEAM_STEPS: usize = 16;
    const REVERSE_STEPS: usize = 8;
    const PAUSE_MICROS: u64 = 80_000;
    const SEAM_X: i32 = 1966;

    let start_rect = fixture.start_rect;
    let grab = fixture.grab;
    let stationary_rects = &fixture.stationary_rects;

    let (has_wobble, has_fabric, has_concertina) = seeddesk_ui::appearance::theme::with(|theme| {
        (
            theme.motion.window_drag.is_some(),
            theme.motion.window_fabric.is_some(),
            theme.motion.window_concertina.is_some(),
        )
    });
    let mut stats = DragMeasurement::default();
    let offset_x = grab.x - f64::from(start_rect.x);
    let offset_y = grab.y - f64::from(start_rect.y);

    let deliver = |state: DesktopState, event: DesktopEvent, cpu: &mut Duration| -> DesktopState {
        if inspect {
            let before = state.clone();
            let start = measurement_cpu(CpuClock::Thread).unwrap_or_default();
            let (answered, _) = expect_updated(handle_request(
                BrokerRequest::Event { state, event },
                policy,
            ));
            *cpu += measurement_cpu(CpuClock::Thread)
                .unwrap_or_default()
                .saturating_sub(start);
            seeddesk_core::desktop_protocol::validate_migration(&before, &answered)
                .expect("broker adopts every drag event answer");
            answered
        } else {
            let (answered, _) = expect_updated(handle_request(
                BrokerRequest::Event { state, event },
                policy,
            ));
            answered
        }
    };

    let _ = take_armed_title_bar_press();
    forget_pointer_motion();
    let mut clock = base_clock;
    fix_pointer_clock(clock);
    let mut pointer = grab;

    // Press the title bar through the real pointer-button path.
    state = deliver(
        state,
        pointer_down_event(PRIMARY_POINTER_BUTTON, grab),
        &mut stats.press_cpu,
    );
    let initial_drag = drag_state(&state).expect("title-bar press begins a window drag");
    assert_eq!(initial_drag.window, 1);
    assert_eq!(initial_drag.button, PRIMARY_POINTER_BUTTON);
    assert!((initial_drag.offset_x - offset_x).abs() < 1e-6);
    assert!((initial_drag.offset_y - offset_y).abs() < 1e-6);
    assert_drag_input_targets(&state, stationary_rects, inspect);

    let phases = [
        (SINGLE_DISPLAY_STEPS, 24.0_f64, 4.0_f64, 0_u8),
        (CROSS_SEAM_STEPS, 32.0_f64, 4.0_f64, 1_u8),
        (REVERSE_STEPS, -8.0_f64, -2.0_f64, 2_u8),
    ];
    for (steps, dx, dy, phase_index) in phases {
        let mut phase_cpu = Duration::ZERO;
        for _ in 0..steps {
            clock += Duration::from_micros(STEP_MICROS);
            fix_pointer_clock(clock);
            // Match the broker's catch-up wake before pointer motion whenever a
            // wake is armed and at least one refresh interval has passed.
            if state.wake_after_micros.is_some() {
                state = deliver(
                    state,
                    DesktopEvent::Wake {
                        elapsed_micros: STEP_MICROS,
                    },
                    &mut phase_cpu,
                );
                stats.drag_catchup_wakes += 1;
                if inspect {
                    record_drag_deform_bytes(
                        &state,
                        DragDeformPhase::Drag,
                        false,
                        has_wobble,
                        has_fabric,
                        &mut stats,
                    );
                    assert_drag_input_targets(&state, stationary_rects, true);
                }
            }
            pointer.x += dx;
            pointer.y += dy;
            state = deliver(state, pointer_motion(pointer.x, pointer.y), &mut phase_cpu);
            let drag = drag_state(&state).expect("title-bar grip stays held through drag");
            assert_eq!(drag.window, 1);
            assert!((drag.offset_x - offset_x).abs() < 1e-6);
            assert!((drag.offset_y - offset_y).abs() < 1e-6);
            let current = window_rectangle(&state, 1);
            assert_eq!(current.x, (pointer.x - offset_x).round() as i32);
            assert_eq!(current.y, (pointer.y - offset_y).round() as i32);
            assert_eq!(
                (current.width, current.height),
                (start_rect.width, start_rect.height)
            );
            assert_drag_input_targets(&state, stationary_rects, inspect);
            if inspect {
                record_drag_deform_bytes(
                    &state,
                    DragDeformPhase::Drag,
                    true,
                    has_wobble,
                    has_fabric,
                    &mut stats,
                );
            }
        }
        match phase_index {
            0 => stats.single_display_cpu += phase_cpu,
            1 => stats.cross_seam_cpu += phase_cpu,
            _ => stats.reverse_cpu += phase_cpu,
        }
        let current = window_rectangle(&state, 1);
        match phase_index {
            0 => assert!(
                current.right() < SEAM_X,
                "single-display pull stays wholly on display 0"
            ),
            1 => assert!(
                current.x >= SEAM_X,
                "seam-crossing pull carries window onto display 1"
            ),
            _ => assert!(
                current.x < SEAM_X && current.right() > SEAM_X,
                "reverse pull crosses back across the mixed-scale seam"
            ),
        }
    }

    // Pause while still holding the title bar so short moving predictions run
    // out and schedule their held settle tail.
    let held_rect = window_rectangle(&state, 1);
    let mut remaining_pause = PAUSE_MICROS;
    while remaining_pause > 0 {
        if let Some(wake) = state
            .wake_after_micros
            .filter(|&wake| wake <= remaining_pause)
        {
            clock += Duration::from_micros(wake);
            fix_pointer_clock(clock);
            state = deliver(
                state,
                DesktopEvent::Wake {
                    elapsed_micros: wake,
                },
                &mut stats.pause_cpu,
            );
            remaining_pause -= wake;
            stats.pause_wakes += 1;
            assert!(
                drag_state(&state).is_some_and(|drag| drag.window == 1),
                "grip remains held through pause"
            );
            assert_eq!(window_rectangle(&state, 1), held_rect);
            assert_drag_input_targets(&state, stationary_rects, inspect);
            if inspect {
                record_drag_deform_bytes(
                    &state,
                    DragDeformPhase::Pause,
                    false,
                    has_wobble,
                    has_fabric,
                    &mut stats,
                );
            }
        } else {
            clock += Duration::from_micros(remaining_pause);
            fix_pointer_clock(clock);
            break;
        }
    }

    // Release the title bar (catching up any unconsumed pause time first when a
    // wake is armed) and verify the window stays placed without snapping.
    if state.wake_after_micros.is_some() && remaining_pause >= STEP_MICROS {
        state = deliver(
            state,
            DesktopEvent::Wake {
                elapsed_micros: remaining_pause,
            },
            &mut stats.release_cpu,
        );
        stats.pause_wakes += 1;
        if inspect {
            record_drag_deform_bytes(
                &state,
                DragDeformPhase::Pause,
                false,
                has_wobble,
                has_fabric,
                &mut stats,
            );
        }
    }
    state = deliver(
        state,
        pointer_up_event(PRIMARY_POINTER_BUTTON, pointer),
        &mut stats.release_cpu,
    );
    assert!(
        drag_state(&state).is_none(),
        "button release ends the title-bar drag"
    );
    assert_eq!(
        window_rectangle(&state, 1),
        held_rect,
        "button release keeps the carried window rectangle"
    );
    if !has_wobble && !has_fabric {
        assert_eq!(
            window_bend::bends_wake(),
            None,
            "non-decaying theme leaves no bend wake after release"
        );
        assert!(
            state
                .appearance
                .gpu_scene
                .windows
                .iter()
                .all(|window| window.deform.is_none()),
            "non-decaying theme clears window deformation immediately on release"
        );
    }
    assert_drag_input_targets(&state, stationary_rects, inspect);
    if inspect {
        record_drag_deform_bytes(
            &state,
            DragDeformPhase::Settle,
            false,
            has_wobble,
            has_fabric,
            &mut stats,
        );
    }

    // Step every requested settle wake until the desktop returns to idle.
    while let Some(wake) = state.wake_after_micros {
        stats.settle_wakes += 1;
        assert!(
            stats.settle_wakes < 200,
            "a released title-bar drag settles to idle"
        );
        clock += Duration::from_micros(wake);
        fix_pointer_clock(clock);
        state = deliver(
            state,
            DesktopEvent::Wake {
                elapsed_micros: wake,
            },
            &mut stats.settle_cpu,
        );
        assert_drag_input_targets(&state, stationary_rects, inspect);
        if inspect {
            record_drag_deform_bytes(
                &state,
                DragDeformPhase::Settle,
                false,
                has_wobble,
                has_fabric,
                &mut stats,
            );
        }
    }

    assert_eq!(state.wake_after_micros, None, "settled drag reaches idle");
    assert_eq!(
        window_bend::bends_wake(),
        None,
        "settled drag leaves no bend wake"
    );
    assert!(
        state
            .appearance
            .gpu_scene
            .windows
            .iter()
            .all(|window| window.deform.is_none()),
        "settled window transforms carry no deformation"
    );
    assert!(
        state
            .appearance
            .gpu_scene
            .scene_presentations
            .iter()
            .chain(&state.appearance.gpu_scene.capture_presentations)
            .all(|run| run.deform.is_none()),
        "settled chrome presentations carry no deformation"
    );
    assert_eq!(
        cursor_growth(&state),
        0,
        "drag trajectory stays below cursor-growth shake"
    );
    assert_eq!(window_rectangle(&state, 1), held_rect);

    if inspect {
        if has_wobble || has_fabric {
            assert!(
                stats.drag_deformed_frames > 0 && stats.drag_peak_window_deform_bytes > 0,
                "deforming theme publishes window meshes during drag"
            );
            assert!(
                stats.settle_wakes > 0,
                "wobble and fabric drags require post-release settle wakes"
            );
        } else if has_concertina {
            if stationary_rects.len() <= 64 {
                assert!(
                    stats.drag_deformed_frames > 0 && stats.drag_peak_window_deform_bytes > 0,
                    "concertina publishes window meshes when crossing a stationary neighbour"
                );
            }
        } else {
            assert_eq!(stats.drag_deformed_frames, 0);
            assert_eq!(stats.drag_peak_window_deform_bytes, 0);
            if seeddesk_ui::appearance::theme::with(|theme| theme.name == "original") {
                assert_eq!(stats.settle_wakes, 0);
            }
        }
    }

    (state, stats)
}

/// A sustained title-bar drag through the real generation input path across
/// three mixed-scale, mixed-refresh displays (175% 165 Hz, 200% 144 Hz, 100%
/// 60 Hz) under `SEEDDESK_MOTION_THEME` (Kintsugi by default; select
/// `original`, `sailcloth`, `concertina`, etc. for single-theme comparison):
/// pull on one display, cross the mixed-scale seam, reverse, pause while held,
/// release and settle to idle. Excludes GPU execution, IPC transport and
/// display scanout time.
#[test]
#[ignore = "opt-in performance workload"]
fn performance_window_drag() {
    let _skip_post_check = suspend_post_request_validation();
    let (_theme, theme) = adopt_motion_theme("kintsugi");
    let windows = 8 * perf_support::scale();
    let policy = desktop_policy();
    let (state, fixture) = window_drag_desk(windows);
    let base_clock = seeddesk_core::clock::behaviour();

    let (settled, stats) = replay_window_drag(state, &fixture, &policy, base_clock, true);
    let mut held = Some(settled);
    let reset_for_replay = |mut state: DesktopState| -> DesktopState {
        let carried = state
            .windows
            .iter_mut()
            .find(|window| window.id == 1)
            .expect("carried window exists");
        carried.rectangle = fixture.start_rect;
        state.set_pointer(fixture.grab);
        state
    };
    held = Some(reset_for_replay(held.take().unwrap()));

    perf_support::measure(
        || {
            let state = held
                .take()
                .expect("the previous drag replay answered with a desktop");
            let (answered, _) = replay_window_drag(state, &fixture, &policy, base_clock, false);
            let identity = answered.scene_id;
            held = Some(reset_for_replay(answered));
            identity
        },
        windows,
    );

    let total_cpu = stats.press_cpu
        + stats.single_display_cpu
        + stats.cross_seam_cpu
        + stats.reverse_cpu
        + stats.pause_cpu
        + stats.release_cpu
        + stats.settle_cpu;
    let drag_steps_cpu = stats.single_display_cpu + stats.cross_seam_cpu + stats.reverse_cpu;
    let total_steps = 32_u32;
    println!(
        "WINDOW_DRAG theme={theme} grants=[{}] displays=3 scales=175/200/100 refreshes_hz=165/144/60 \
         windows={windows} steps={total_steps} \
         generation_cpu_us: total={:.1} press={:.1} single_display={:.1} cross_seam={:.1} \
         reverse={:.1} pause={:.1} release={:.1} settle={:.1} mean_step={:.1} \
         deform_json_bytes: drag_peak={} pause_peak={} settle_peak={} frame_peak={} total={} \
         deformed_frames={} \
         wakes: drag_catchup={} pause={} settle={} \
         excludes=gpu,transport,scanout",
        drag_theme_grant_labels(&fixture.grants),
        total_cpu.as_secs_f64() * 1e6,
        stats.press_cpu.as_secs_f64() * 1e6,
        stats.single_display_cpu.as_secs_f64() * 1e6,
        stats.cross_seam_cpu.as_secs_f64() * 1e6,
        stats.reverse_cpu.as_secs_f64() * 1e6,
        stats.pause_cpu.as_secs_f64() * 1e6,
        stats.release_cpu.as_secs_f64() * 1e6,
        stats.settle_cpu.as_secs_f64() * 1e6,
        (drag_steps_cpu.as_secs_f64() * 1e6) / f64::from(total_steps),
        stats.drag_peak_window_deform_bytes,
        stats.pause_peak_window_deform_bytes,
        stats.settle_peak_window_deform_bytes,
        stats.peak_frame_deform_bytes,
        stats.total_deform_bytes,
        stats.drag_deformed_frames,
        stats.drag_catchup_wakes,
        stats.pause_wakes,
        stats.settle_wakes,
    );
}

// Benchmark tests for the shared UI toolkit (editor, line wrapping, viewport index, frame
// coalescing) live here rather than in seeddesk-core because core does not link the toolkit.

#[test]
#[ignore = "opt-in performance workload"]
fn performance_text_edit() {
    let source = "synthetic λ text with words\n".repeat(1024 * perf_support::scale());
    let mut editor = seeddesk_ui::text_edit::Editor::with_text(source.clone());
    editor.place_caret(source.len() / 2, false);
    perf_support::measure(
        || {
            editor.insert_str(std::hint::black_box("λ"));
            editor.backspace();
            assert_eq!(editor.text().len(), source.len());
            editor.text().len() as u64
        },
        source.len(),
    );
    assert_eq!(editor.text(), source);
}

#[test]
#[ignore = "opt-in performance workload"]
fn performance_text_wrap() {
    let source = "synthetic λ text with words ".repeat(1024 * perf_support::scale());
    perf_support::measure(
        || {
            let lines =
                seeddesk_ui::text_edit::wrap_offsets(std::hint::black_box(&source), 640.0, |_| 8.0);
            assert!(!lines.is_empty());
            assert_eq!(lines.last().unwrap().end, source.len());
            lines.len() as u64
        },
        source.len(),
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn performance_viewport_seek() {
    let rows = 10_000 * perf_support::scale();
    let flow = seeddesk_ui::ViewportFlow::new((0..rows).map(|i| 18 + (i % 7) as i32));
    let mut index = 0;
    perf_support::measure(
        || {
            index = (index + 7919) % rows;
            let top = flow.height_above(index);
            assert_eq!(flow.index_at(top), index);
            let visible = flow
                .visible(0, 800, flow.height_above(rows) - top - 800)
                .count();
            assert!((1..100).contains(&visible));
            visible as u64
        },
        rows,
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn performance_viewport_rebuild() {
    let rows = 10_000 * perf_support::scale();
    perf_support::measure(
        || {
            let flow = seeddesk_ui::ViewportFlow::new((0..rows).map(|i| 18 + (i % 7) as i32));
            assert_eq!(flow.heights().len(), rows);
            std::hint::black_box(flow.height_above(rows)) as u64
        },
        rows,
    );
}

#[test]
#[ignore = "opt-in performance workload"]
fn performance_frame_coalescing() {
    let scheduler = seeddesk_ui::FrameScheduler::new();
    let count = 1000 * perf_support::scale();
    perf_support::measure(
        || {
            let now = seeddesk_core::clock::behaviour();
            scheduler.submitted(now);
            for _ in 0..count {
                std::hint::black_box(&scheduler).invalidate();
                assert!(!scheduler.should_draw(true));
            }
            assert!(scheduler.presented(now).is_some());
            assert!(scheduler.should_draw(true));
            count as u64
        },
        count,
    );
}

/// Measures screen-reader inventory generation (run after a desktop answer when reader access is
/// active), scaling window count since taskbar buttons and title bars drive probe cost.
#[test]
#[ignore = "opt-in performance workload"]
fn performance_reader_describe() {
    let windows = 8 * perf_support::scale();
    let mut state = desk_state();
    state.windows = (1..=windows)
        .map(|id| window_at(id as u64, "notepad"))
        .collect();
    state = migrate_state(state);
    // A request waits at most for the longest stretch the description runs
    // without looking for one: its start, one probe, or its end.
    let stage = seeddesk_core::clock::measurement();
    let mut collection = ShellInventoryCollection::start(state.clone(), READER_NODES, false);
    let start = seeddesk_core::clock::measured_since(stage);
    let mut probes = 0_usize;
    let mut longest_probe = Duration::ZERO;
    loop {
        let stage = seeddesk_core::clock::measurement();
        let probed = collection.probe();
        longest_probe = longest_probe.max(seeddesk_core::clock::measured_since(stage));
        if !probed {
            break;
        }
        probes += 1;
    }
    let stage = seeddesk_core::clock::measurement();
    let (described, inventory) = collection.finish();
    let windows_described = reader_windows_from(&described, &inventory);
    let finish = seeddesk_core::clock::measured_since(stage);
    assert_eq!(windows_described, reader_windows(&state));
    println!(
        "READER_DESCRIPTION_STEPS windows={windows} probes={probes} start_ms={:.3} \
         longest_probe_ms={:.3} finish_ms={:.3}",
        start.as_secs_f64() * 1e3,
        longest_probe.as_secs_f64() * 1e3,
        finish.as_secs_f64() * 1e3,
    );
    perf_support::measure(
        || {
            let described = reader_windows(&state);
            assert!(!described.is_empty());
            described.len() as u64
        },
        windows,
    );
}

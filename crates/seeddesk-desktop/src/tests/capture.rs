fn snip_press(state: DesktopState, pointer: Point) -> (DesktopState, DesktopAction) {
    pointer_event(state, pointer_down_event(RESIZE_BUTTON, pointer))
}

fn snip_release(state: DesktopState, pointer: Point) -> (DesktopState, DesktopAction) {
    pointer_event(state, pointer_up_event(RESIZE_BUTTON, pointer))
}

fn snip_drag(state: DesktopState, from: Point, to: Point) -> (DesktopState, DesktopAction) {
    let (state, action) = snip_press(state, from);
    assert_eq!(action, DesktopAction::None, "pressing only starts the drag");
    let (state, _) = pointer_event(state, DesktopEvent::PointerMotion { position: to });
    snip_release(state, to)
}

#[test]
fn print_opens_the_snipping_tool_on_the_screen_the_pointer_is_on() {
    let outputs = two_screens();
    for (index, pointer) in [
        (0, Point { x: 12.0, y: 34.0 }),
        (1, pt(2500.0, 900.0)),
        // The last pixel of a screen still belongs to it, and the first
        // pixel of its neighbour already belongs to the neighbour.
        (0, pt(1919.0, 1079.0)),
        (1, Point { x: 1920.0, y: 0.0 }),
    ] {
        let state = snipping_state(pointer, &outputs);
        let snip = snip_state(&state).expect("Print opens the tool");
        assert_eq!(
            snip.output, index,
            "the toolbar stands on the screen the pointer at {pointer:?} is on"
        );
        assert_eq!(
            snip.mode,
            SnipMode::Region,
            "the tool opens ready to drag a rectangle out"
        );
        assert_eq!(snip.drag, None);
    }
}

#[test]
fn a_region_snip_keeps_the_client_cursor_off_its_selection_outline() {
    let outputs = two_screens();
    let pointer = Point { x: 400.0, y: 300.0 };
    let mut state = snipping_state(pointer, &outputs);
    state.pointer_cursor = PointerCursor::ClientSurface;
    let (state, action) = pointer_event(state, DesktopEvent::PointerCursorChanged);
    assert_eq!(action, DesktopAction::None);
    let grid = OutputGrid::under(&state, pointer);
    assert_eq!(
        state.appearance.cursor,
        cursor_spans(grid, 0, PointerCursor::Crosshair),
        "the modal region tool must show its own precise cursor rather than one inherited from \
         the client underneath it"
    );
    assert_eq!(
        state.appearance.cursor_presentation,
        CursorPresentation::Generation,
        "a client cursor surface must not stand over the modal snipping tool"
    );

    let (dragging, action) = snip_press(state, pointer);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        dragging.appearance.cursor,
        cursor_spans(grid, 0, PointerCursor::Crosshair),
        "a press that has not formed an outline yet must leave the crosshair visible"
    );
    let moved = move_pointer(dragging, Point { x: 900.0, y: 700.0 });
    assert_eq!(
        moved.appearance.cursor,
        snip_corner_cursor(
            OutputGrid::under(&moved, moved.pointer),
            snip_target(&moved, &snip_state(&moved).expect("the tool remains open"),)
                .expect("the drag has a selection"),
            pointer,
            moved.pointer,
        ),
        "the selection's moving corner must carry the cursor without replacing its green pixel"
    );
    assert!(
        moved
            .scene
            .iter()
            .any(|element| element.rgba == seed_rgba()),
        "the corner cursor is meaningful only once the selection outline is visible"
    );
}

#[test]
fn a_region_snips_cursor_is_a_green_outline_pixel_at_every_scale() {
    let output = rect(0, 0, 1920, 1080);
    let origin = pt(960.25, 540.75);
    let fractions = [0.01, 0.24, 0.49, 0.51, 0.74, 0.99];
    for scale_percent in MIN_DISPLAY_SCALE_PERCENT..=MAX_DISPLAY_SCALE_PERCENT {
        let grid = OutputGrid {
            output,
            scale_percent,
        };
        let device_grid = seeddesk_core::scene::OutputGrid {
            rectangle: output,
            device_width: i32::try_from(scene_device_pixel(
                i64::from(output.width) * i64::from(SCENE_UNITS_PER_PIXEL),
                scale_percent,
            ))
            .expect("the test display width fits i32"),
            device_height: i32::try_from(scene_device_pixel(
                i64::from(output.height) * i64::from(SCENE_UNITS_PER_PIXEL),
                scale_percent,
            ))
            .expect("the test display height fits i32"),
            scale_percent,
        };
        for x_fraction in fractions {
            for y_fraction in fractions {
                for (x, y) in [
                    (1200.0 + x_fraction, 800.0 + y_fraction),
                    (600.0 + x_fraction, 800.0 + y_fraction),
                    (1200.0 + x_fraction, 300.0 + y_fraction),
                    (600.0 + x_fraction, 300.0 + y_fraction),
                ] {
                    let pointer = Point { x, y };
                    let selection = snip_drag_rectangle(origin, pointer, &[output])
                        .expect("every test pointer makes a region");
                    let cursor = snip_corner_cursor(grid, selection, origin, pointer);
                    assert_eq!(cursor.len(), 1);
                    assert_eq!(cursor[0].rgba, seed_rgba());
                    let cursor = seeddesk_core::scene::cursor_rects(pointer, device_grid, &cursor);
                    assert_eq!(cursor.len(), 1);
                    let cursor = cursor[0];
                    assert_eq!((cursor.width, cursor.height), (1, 1));

                    let mut outline = Vec::new();
                    push_snip_outline(&mut outline, grid, selection, &[output]);
                    assert!(
                        outline.iter().any(|edge| {
                            seeddesk_core::scene::device_rect(edge.rectangle, device_grid)
                                .is_some_and(|edge| {
                                    edge.x <= cursor.x
                                        && cursor.x < edge.x + edge.width
                                        && edge.y <= cursor.y
                                        && cursor.y < edge.y + edge.height
                                })
                        }),
                        "the cursor at ({}, {}) missed the {selection:?} outline at \
                         {scale_percent}%: {cursor:?}",
                        pointer.x,
                        pointer.y,
                    );
                }
            }
        }
    }
}

#[test]
fn picture_holds_the_print_frame_and_only_video_returns_to_live_clients() {
    let outputs = two_screens();
    let picture = snipping_state(Point { x: 12.0, y: 34.0 }, &outputs);
    let frame = snip_state(&picture).expect("the tool is open").frame;
    assert!(
        !picture
            .scene
            .iter()
            .any(|element| element.rgba == bar_rgba()),
        "the live bar is already inside the held pixels and is not redrawn over them"
    );

    let (video, action) = snip_key(picture, DIGIT_SIX_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        video.appearance.held_desktop_frame,
        Some(HeldDesktopFrame {
            frame,
            presented: false,
        }),
        "Video retains the Print frame but presents the live desktop"
    );
    assert!(
        video.scene.iter().any(|element| element.rgba == bar_rgba()),
        "Video recomposes the live shell underneath the tool"
    );

    let (picture_again, action) = snip_key(video, DIGIT_FIVE_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        picture_again.appearance.held_desktop_frame,
        Some(HeldDesktopFrame {
            frame,
            presented: true,
        }),
        "returning to Picture shows the original frame rather than taking another one"
    );
    assert!(
        !picture_again
            .scene
            .iter()
            .any(|element| element.rgba == bar_rgba()),
        "the live shell is hidden again in Picture"
    );
}

#[test]
fn the_snipping_tool_copies_the_screen_the_pointer_is_on() {
    let outputs = two_screens();
    for (index, pointer) in [(0, Point { x: 12.0, y: 34.0 }), (1, pt(2500.0, 900.0))] {
        let state = snipping_state(pointer, &outputs);
        let (state, action) = snip_key(state, DIGIT_THREE_EVDEV_CODE);
        assert_eq!(
            action,
            DesktopAction::None,
            "choosing a mode copies nothing"
        );
        let (state, action) = snip_key(state, RETURN_EVDEV_CODE);
        assert_eq!(
            captured_region(&action),
            outputs[index],
            "the pointer at {pointer:?} is on screen {index}"
        );
        assert_eq!(
            snip_state(&state),
            None,
            "a taken snip puts the tool away with it"
        );
    }
}

#[test]
fn the_snipping_tool_copies_every_screen_at_once() {
    // Bounding box across uneven displays includes uncovered corners; broker fills dead areas with
    // desktop background rather than rejecting the snip.
    let state = snipping_state(Point { x: 12.0, y: 34.0 }, &two_screens());
    let (state, action) = snip_key(state, DIGIT_FOUR_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    let (state, action) = snip_key(state, RETURN_EVDEV_CODE);
    assert_eq!(captured_region(&action), rect(0, 0, 3200, 1080));
    assert_eq!(snip_state(&state), None);
}

#[test]
fn the_snipping_tool_copies_the_rectangle_the_pointer_drags_out() {
    // Drags name a rectangle by two opposite corners, so they may run in any direction and cross
    // display seams.
    for (from, to) in [
        (Point { x: 100.0, y: 200.0 }, pt(2000.0, 700.0)),
        (pt(2000.0, 700.0), Point { x: 100.0, y: 200.0 }),
    ] {
        let state = snipping_state(Point { x: 12.0, y: 34.0 }, &two_screens());
        let frame = snip_state(&state).expect("the tool is open").frame;
        let (state, action) = snip_drag(state, from, to);
        assert_eq!(
            captured_region(&action),
            rect(100, 200, 1900, 500),
            "a drag from {from:?} to {to:?} names one rectangle"
        );
        assert_eq!(snip_state(&state), None);
        assert_eq!(
            state.appearance.held_desktop_frame,
            Some(HeldDesktopFrame {
                frame,
                presented: false,
            }),
            "taking the picture stops showing its frame, which stays held only \
             until the picture's file is written"
        );
    }
}

/// A snipping tool with a rectangle already dragged out, on a display at a
/// raised render scale: every label of its toolbar is hundreds of
/// anti-aliased coverage runs there, which is where a drag costs the most.
fn snip_dragging_at_a_raised_scale() -> DesktopState {
    let mode = mode(3840, 2160, 144_000);
    let scale_percent = 200;
    let (width, height) =
        display_logical_size(mode, scale_percent).expect("a supported render scale");
    let corner = Point { x: 400.0, y: 300.0 };
    let mut state = snipping_state(corner, &[rect(0, 0, width, height)]);
    state.displays = vec![DesktopDisplay {
        adaptive_sync: Default::default(),
        adaptive_sync_state: Default::default(),
        physical: None,
        output_color: None,
        orientation: Default::default(),
        mirror_of: None,
        name: "card0-DP-1".to_owned(),
        modes: vec![mode],
        mode,
        scale_percent,
        primary: true,
    }];
    let (state, action) = snip_press(state, corner);
    assert_eq!(action, DesktopAction::None, "pressing only starts the drag");
    move_pointer(state, Point { x: 900.0, y: 700.0 })
}

/// Varying anti-aliased coverage-run counts in the toolbar readout must not shift later scene
/// elements, which would repaint most of the shell per pixel and drop 144 Hz to 1/5 refresh rate.
/// Hiding the toolbar during drags keeps all other scene elements unchanged.
#[test]
fn one_step_of_a_snip_drag_moves_only_the_selection() {
    let before = snip_dragging_at_a_raised_scale();
    let after = move_pointer(before.clone(), Point { x: 901.0, y: 701.0 });
    assert_ne!(
        before.scene_id, after.scene_id,
        "the rectangle really did change"
    );
    let (prefix, suffix) = shared_composition_ends(&before.scene, &after.scene);
    let moved = after.scene.len() - prefix - suffix;
    assert!(
        moved <= 24,
        "one pixel of a drag recomposed {moved} of {} elements; only the veil \
         bands and the selection outline may move",
        after.scene.len()
    );
    let (prefix, suffix) = shared_composition_ends(&before.scene_rasters, &after.scene_rasters);
    assert_eq!(
        after.scene_rasters.len() - prefix - suffix,
        0,
        "and no line image is rewritten while the toolbar stands aside"
    );
}

/// Toolbar hides during drag so the area behind it can be selected without hitting toolbar buttons,
/// and returns on a slipped drag.
#[test]
fn the_snipping_toolbar_stands_aside_while_a_rectangle_is_dragged_out() {
    let outputs = two_screens();
    let state = snipping_state(Point { x: 12.0, y: 34.0 }, &outputs);
    let snip = snip_state(&state).expect("the tool is open");
    let layout = snip_layout(&state, &snip).expect("the toolbar stands before a drag");
    let over_the_toolbar = centre_of(layout.cancel);
    let origin = Point { x: 900.0, y: 700.0 };
    let with_toolbar = move_pointer(state.clone(), over_the_toolbar);
    let (dragging, action) = snip_press(state, origin);
    assert_eq!(action, DesktopAction::None, "pressing only starts the drag");
    let dragging = move_pointer(dragging, over_the_toolbar);
    let snip = snip_state(&dragging).expect("a drag keeps the tool open");
    assert!(snip.drag.is_some());
    assert!(
        snip_layout(&dragging, &snip).is_none(),
        "no toolbar stands in the way of the rectangle"
    );
    assert!(
        dragging.scene.len() < with_toolbar.scene.len(),
        "the toolbar's elements leave the scene while the drag goes on"
    );
    // Releasing where Cancel stood copies the rectangle rather than pressing
    // a button nobody can see.
    let (released, action) = snip_release(dragging, over_the_toolbar);
    let (corner_x, corner_y) = (over_the_toolbar.x as i32, over_the_toolbar.y as i32);
    assert_eq!(
        captured_region(&action),
        rect(
            corner_x.min(900),
            corner_y.min(700),
            (corner_x - 900).abs(),
            (corner_y - 700).abs()
        )
    );
    assert_eq!(snip_state(&released), None);

    let state = snipping_state(Point { x: 12.0, y: 34.0 }, &outputs);
    let (slipped, _) = snip_drag(
        state,
        Point { x: 400.0, y: 400.0 },
        Point { x: 402.0, y: 401.0 },
    );
    let snip = snip_state(&slipped).expect("a slipped drag leaves the tool open");
    assert!(
        snip_layout(&slipped, &snip).is_some(),
        "and the toolbar returns"
    );
}

/// Readout uses a fixed-width column so gaining a digit never re-centers and shifts neighboring
/// words, avoiding full image repaints.
#[test]
fn a_snip_reading_gains_a_figure_without_moving_the_words_around_it() {
    // A region drag takes the toolbar away, so the reading is watched where it
    // still stands while the pointer moves: pointing at displays of
    // different sizes.
    let outputs = vec![rect(0, 0, 1920, 1080), rect(1920, 0, 800, 600)];
    let mut state = snipping_state(Point { x: 900.0, y: 700.0 }, &outputs);
    set_snip_mode(&mut state, SnipMode::Screen);
    let narrow = move_pointer(state, pt(2300.0, 300.0));
    assert_eq!(
        snip_status(&narrow, &snip_state(&narrow).expect("the tool is open")).line(),
        "PNG picture · 800×600 logical pixels"
    );
    let wide = move_pointer(narrow.clone(), Point { x: 900.0, y: 700.0 });
    assert_eq!(
        snip_status(&wide, &snip_state(&wide).expect("the tool is open")).line(),
        "PNG picture · 1920×1080 logical pixels",
        "the wider display reads out one figure more"
    );
    let (prefix, suffix) = shared_composition_ends(&narrow.scene, &wide.scene);
    let moved = wide.scene.len() - prefix - suffix;
    assert!(
        moved <= 24,
        "a reading that grew a figure recomposed {moved} of {} elements; the words \
         either side of it stand in fixed places and must not move",
        wide.scene.len()
    );
    let (prefix, suffix) = shared_composition_ends(&narrow.scene_rasters, &wide.scene_rasters);
    assert_eq!(
        wide.scene_rasters.len() - prefix - suffix,
        1,
        "and the figures themselves move nothing but their own line image"
    );
}

/// Translucent veil bands must cover every screen outside the selection once without overlap
/// (overlap creates darker seams, gaps leave bright holes).
#[test]
fn the_veil_dims_every_screen_except_the_selection_exactly_once() {
    // Two screens with a gap and a step between them, so a selection can
    // straddle both, fall in the gap, or lie beside one of them on an axis
    // it shares no pixel with.
    let outputs = vec![rect(0, 0, 24, 16), rect(30, 4, 16, 20)];
    for selection in [
        rect(4, 4, 8, 6),
        rect(34, 10, 6, 8),
        rect(10, 6, 26, 4),
        rect(25, 6, 4, 4),
        // Level with the second screen's rows but nowhere near its
        // columns: the case a clamped band answers with three bands the
        // selection's own edges decide.
        rect(2, 8, 6, 6),
        rect(-6, -4, 12, 9),
        desktop_bounds(&outputs).expect("two screens have bounds"),
    ] {
        let mut elements = Vec::new();
        let grids = outputs
            .iter()
            .map(|output| OutputGrid {
                output: *output,
                scale_percent: MIN_DISPLAY_SCALE_PERCENT,
            })
            .collect::<Vec<_>>();
        push_snip_veil(&mut elements, selection, &grids);
        for y in -4..30 {
            for x in -4..52 {
                let point = pt(f64::from(x) + 0.5, f64::from(y) + 0.5);
                let dimmed = elements
                    .iter()
                    .filter(|element| element.rectangle.contains(point))
                    .count();
                let veiled = outputs.iter().any(|output| output.contains(point))
                    && !selection.contains(point);
                assert_eq!(
                    dimmed,
                    usize::from(veiled),
                    "({x}, {y}) is under {dimmed} bands of the veil of {selection:?}"
                );
            }
        }
    }
}

fn scene_on(state: &DesktopState, output: Rect) -> Vec<SolidSceneElement> {
    state
        .scene
        .iter()
        .filter(|element| element.rectangle.intersects(output))
        .cloned()
        .collect()
}

/// Broker diffs per-screen scene runs positionally, so splitting an untouched screen's veil into
/// bands forces full-screen repaints on every drag motion.
#[test]
fn a_screen_the_selection_never_reaches_keeps_its_veil_for_the_whole_drag() {
    let outputs = two_screens();
    let far = outputs[1];
    let state = snipping_state(Point { x: 12.0, y: 34.0 }, &outputs);
    let (state, action) = snip_press(state, Point { x: 100.0, y: 400.0 });
    assert_eq!(action, DesktopAction::None, "pressing only starts the drag");
    let mut veil: Option<Vec<SolidSceneElement>> = None;
    for corner in [
        Point { x: 700.0, y: 500.0 },
        Point { x: 300.0, y: 900.0 },
        Point { x: 1900.0, y: 20.0 },
        pt(1919.0, 1079.0),
    ] {
        let (dragged, _) = pointer_event(
            state.clone(),
            DesktopEvent::PointerMotion { position: corner },
        );
        let drawn = scene_on(&dragged, far);
        assert_eq!(
            drawn
                .iter()
                .filter(|element| element.rgba == snip_veil_rgba())
                .map(|element| element.rectangle)
                .collect::<Vec<_>>(),
            vec![SceneRect::from_logical(far)],
            "a screen the selection does not reach is dimmed whole, by one rectangle"
        );
        if let Some(veil) = veil.as_ref() {
            assert_eq!(
                &drawn, veil,
                "dragging to {corner:?} must leave the far screen's art untouched"
            );
        }
        veil = Some(drawn);
    }
}

#[test]
fn a_dragged_selection_stays_inside_the_desktop() {
    // Even though the pointer stays on-screen, non-contiguous monitor layouts have gap coordinates;
    // clamping keeps any drag inside desktop bounds.
    let outputs = two_screens();
    let state = snipping_state(Point { x: 12.0, y: 34.0 }, &outputs);
    let (_, action) = snip_drag(state, Point { x: -50.0, y: -80.0 }, pt(9000.0, 9000.0));
    assert_eq!(
        captured_region(&action),
        desktop_bounds(&outputs).expect("two screens have bounds")
    );
}

#[test]
fn a_slipped_click_copies_nothing_and_leaves_the_tool_standing() {
    let state = snipping_state(Point { x: 12.0, y: 34.0 }, &two_screens());
    let (state, action) = snip_drag(
        state,
        Point { x: 400.0, y: 400.0 },
        Point { x: 402.0, y: 401.0 },
    );
    assert_eq!(action, DesktopAction::None);
    let snip = snip_state(&state).expect("a slipped click leaves the tool open");
    assert_eq!(snip.drag, None, "the slipped drag is over");
    assert_eq!(snip.mode, SnipMode::Region);
}

/// Desktop caches session home once per process from the broker handshake, so recording fixtures
/// must share a standing home rather than creating per-test ones that cause order-dependent
/// failures.
fn a_session_home_is_standing() {
    /// Retained for the process lifetime because session_home() caches this path globally.
    static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
    if session_home().is_some() {
        return;
    }
    let home = HOME.get_or_init(|| tempfile::tempdir().expect("a session home to record into"));
    adopt_session_home(
        home.path()
            .to_str()
            .expect("a temporary directory is named in text"),
    )
    .unwrap();
}

fn recording_completion_file(recording: &Recording, frames: u64) {
    let draft = Path::new(&recording.path);
    if frames > 0 && !draft.exists() && !draft.with_extension("json").exists() {
        fs::create_dir_all(draft.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(draft, b"synthetic completed recording").unwrap();
        let inode = fs::metadata(draft).unwrap();
        let duration = frames.saturating_mul(1000) / u64::from(recording.frames_per_second.max(1));
        let mut metadata = completed_sidecar(&inode, duration);
        metadata["width"] = recording.width.into();
        metadata["height"] = recording.height.into();
        metadata["frames_per_second"] = recording.frames_per_second.into();
        metadata["quality"] = recording.quality.key().into();
        metadata["microphone"] = recording.microphone.is_some().into();
        metadata["system"] = recording.system.is_some().into();
        metadata["audio_lost"] = serde_json::to_value(&recording.audio_lost).unwrap();
        seeddesk_atomic_file::write(
            draft.with_extension("json"),
            serde_json::to_vec(&metadata).unwrap(),
        )
        .unwrap();
    }
}

fn recording_completed_event(
    state: DesktopState,
    event: DesktopEvent,
) -> (DesktopState, DesktopAction) {
    if let DesktopEvent::DesktopCaptureEnded {
        frames,
        outcome: DesktopCaptureOutcome::Completed,
        ..
    } = &event
    {
        if let Some(recording) = generation_state(&state).recording.as_ref() {
            recording_completion_file(recording, *frames);
        }
    }
    let (mut state, action) = pointer_event(state, event);
    let action = desktop_actions([action, complete_recording_metadata(&mut state)]);
    refresh_scene(&mut state);
    (state, action)
}

fn recording_state(pointer: Point, outputs: &[Rect]) -> (DesktopState, DesktopAction) {
    a_session_home_is_standing();
    let state = snipping_state(pointer, outputs);
    let (state, action) = snip_key(state, DIGIT_SIX_EVDEV_CODE);
    assert_eq!(
        action,
        DesktopAction::None,
        "choosing what the tool makes of a snip records nothing by itself"
    );
    let (state, action) = snip_key(state, DIGIT_THREE_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    snip_key(state, RETURN_EVDEV_CODE)
}

fn open_snip_on(state: DesktopState) -> DesktopState {
    let _drafts = no_abandoned_draft();
    let (state, action, consumed) = press_key(state, MOD_NONE, PRINT_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert!(consumed);
    assert!(snip_state(&state).is_some());
    state
}

fn stand_in_audio_sources(
    microphone: Option<&[u8]>,
    microphone_muted: Option<bool>,
    system: Option<&[u8]>,
) {
    sound::stand_in_capture(sound::CaptureSources {
        server_checked: true,
        server_available: true,
        microphone_known: true,
        system_known: true,
        microphone: microphone.map(<[u8]>::to_vec),
        microphone_muted,
        system: system.map(<[u8]>::to_vec),
    });
}

fn available_capture_sources() {
    stand_in_audio_sources(
        Some(b"synthetic-microphone"),
        Some(false),
        Some(b"synthetic-output.monitor"),
    );
}

fn recording_with_audio(microphone: bool, system: bool) -> (DesktopState, DesktopAction) {
    a_session_home_is_standing();
    available_capture_sources();
    let state = snipping_state(Point { x: 12.0, y: 200.0 }, &two_screens());
    let (state, _) = snip_key(state, DIGIT_SIX_EVDEV_CODE);
    let (state, _) = if microphone {
        snip_key(state, MICROPHONE_EVDEV_CODE)
    } else {
        (state, DesktopAction::None)
    };
    let (state, _) = if system {
        snip_key(state, SYSTEM_AUDIO_EVDEV_CODE)
    } else {
        (state, DesktopAction::None)
    };
    let (state, _) = snip_key(state, DIGIT_THREE_EVDEV_CODE);
    snip_key(state, RETURN_EVDEV_CODE)
}

fn finished_recording_state() -> DesktopState {
    let (state, action) = recording_state(Point { x: 12.0, y: 200.0 }, &two_screens());
    let capture = expect_start_capture_id(&action);
    let (state, action) = recording_completed_event(
        state,
        capture_ended_event(
            capture,
            u64::from(RecordingQuality::Balanced.frames_per_second()) * 8,
            DesktopCaptureOutcome::Completed,
        ),
    );
    assert!(
        matches!(action, DesktopAction::StartBackgroundJob { .. }),
        "a finished recording claims itself"
    );
    state
}

fn set_modified(path: &Path, when: SystemTime) {
    fs::File::options()
        .write(true)
        .open(path)
        .expect("the fixture wrote this file")
        .set_times(fs::FileTimes::new().set_modified(when))
        .expect("a test states its own fixture's age");
}

fn completed_sidecar(inode: &fs::Metadata, duration_millis: u64) -> serde_json::Value {
    serde_json::json!({
        "version": RECORDING_SIDECAR_VERSION,
        "width": 1440,
        "height": 810,
        "frames_per_second": RecordingQuality::Balanced.frames_per_second(),
        "duration_millis": duration_millis,
        "quality": RecordingQuality::Balanced.key(),
        "microphone": false,
        "system": false,
        "device": inode.dev(),
        "inode": inode.ino(),
    })
}

#[test]
fn window_picture_uses_the_print_time_clicked_or_focused_rectangle() {
    let mut base = click_focus_state();
    base.pointer = Point { x: 200.0, y: 250.0 };

    let mut state = open_snip_on(base.clone());
    let frame = snip_state(&state).expect("the tool is open").frame;
    state.windows[0].rectangle.x = 450;
    let (state, _) = snip_key(state, DIGIT_TWO_EVDEV_CODE);
    let (_, focused) = snip_key(state, RETURN_EVDEV_CODE);
    assert_eq!(
        held_capture(&focused),
        (frame, rect(0, 0, 300, 300),),
        "Enter crops where the focused window stood at Print, not where it moved"
    );

    let mut state = open_snip_on(base);
    let frame = snip_state(&state).expect("the tool is open").frame;
    state.windows[1].rectangle.x = 450;
    let (state, _) = snip_key(state, DIGIT_TWO_EVDEV_CODE);
    let (_, clicked) = snip_press(state, Point { x: 200.0, y: 250.0 });
    assert_eq!(
        held_capture(&clicked),
        (frame, rect(100, 100, 300, 300),),
        "a click crops the topmost Print-time window even after live windows move"
    );

    let mut framed = click_focus_state();
    framed.windows[1].decoration = WindowDecoration::Server;
    framed.windows[1].title = "Framed".to_owned();
    framed.windows[1].rectangle.y = 250;
    framed.focused_window = Some(2);
    let framed = migrate_state(framed);
    let state = open_snip_on(framed);
    let snip = snip_state(&state).expect("the tool is open");
    let frozen = snip
        .windows
        .iter()
        .find(|window| window.window == 2)
        .copied()
        .expect("the framed window was visible at Print");
    assert_ne!(
        frozen.hit_rectangle, frozen.capture_rectangle,
        "server-side chrome gives the frozen window a distinct hit target"
    );
    let title_bar = pt(
        f64::from(frozen.hit_rectangle.x + frozen.hit_rectangle.width / 2),
        f64::from(frozen.capture_rectangle.y - 1),
    );
    assert!(frozen.hit_rectangle.contains(title_bar));
    assert!(!frozen.capture_rectangle.contains(title_bar));
    let (state, _) = snip_key(state, DIGIT_TWO_EVDEV_CODE);
    let (_, clicked_title_bar) = snip_press(state, title_bar);
    assert_eq!(
        held_capture(&clicked_title_bar).1,
        frozen.capture_rectangle,
        "clicking frozen window chrome keeps selecting that window's client picture"
    );
}

#[test]
fn a_window_recording_follows_identity_and_loses_its_outline_when_hidden_or_closed() {
    a_session_home_is_standing();
    let mut base = click_focus_state();
    base.pointer = Point { x: 200.0, y: 250.0 };
    let state = open_snip_on(base);
    let (state, _) = snip_key(state, DIGIT_SIX_EVDEV_CODE);
    let (state, _) = snip_key(state, DIGIT_TWO_EVDEV_CODE);
    let (mut state, action) = snip_press(state, pt(200.0, 250.0));
    let started = expect_start_capture(&action);
    assert!(matches!(
        started.source,
        DesktopCaptureSource::Window { window: 2, .. }
    ));
    let initial = started.source.initial_region();

    let window = state
        .windows
        .iter_mut()
        .find(|window| window.id == 2)
        .unwrap();
    window.rectangle.x = 450;
    window.rectangle.y = 220;
    let moved = recording_outline(
        &state,
        &owned_generation_state(&state)
            .recording
            .expect("recording survives motion"),
    )
    .expect("the moved window is still outlined");
    assert_ne!(moved, initial);
    assert_eq!(
        owned_generation_state(&state).recording.unwrap().source,
        *started.source,
        "movement never retargets the stream"
    );

    state
        .windows
        .iter_mut()
        .find(|window| window.id == 2)
        .unwrap()
        .presentation
        .shown = false;
    assert_eq!(
        recording_outline(&state, &owned_generation_state(&state).recording.unwrap()),
        None,
        "a minimized source is no longer presented as live"
    );
    state.windows.retain(|window| window.id != 2);
    assert_eq!(
        recording_outline(&state, &owned_generation_state(&state).recording.unwrap()),
        None,
        "a closed source cannot leave a misleading outline"
    );
    let (state, _) = recording_completed_event(
        state,
        capture_ended_event(
            started.capture,
            u64::from(RecordingQuality::Balanced.frames_per_second()),
            DesktopCaptureOutcome::Completed,
        ),
    );
    assert_eq!(
        recording_readout(&state),
        Some(RecordingReadout::Saving),
        "an otherwise playable window draft is claimed rather than offered"
    );
    assert_eq!(
        owned_generation_state(&state)
            .recording_save
            .first()
            .unwrap()
            .reason,
        Some(RecordingFailure::TargetChanged),
        "the bar is told why a recording nobody stopped ended when it did"
    );
}

#[test]
fn every_quality_changes_scale_rate_encoder_policy_and_persists() {
    a_session_home_is_standing();
    let outputs = vec![rect(0, 0, 1920, 1080)];
    for (key, quality, scale, rate, shape) in [
        (
            DIGIT_SEVEN_EVDEV_CODE,
            RecordingQuality::Smaller,
            50,
            24,
            (960, 540),
        ),
        (
            DIGIT_EIGHT_EVDEV_CODE,
            RecordingQuality::Balanced,
            75,
            30,
            (1440, 810),
        ),
        (
            DIGIT_NINE_EVDEV_CODE,
            RecordingQuality::High,
            100,
            60,
            (1920, 1080),
        ),
    ] {
        let state = snipping_state(Point { x: 12.0, y: 200.0 }, &outputs);
        let (state, _) = snip_key(state, DIGIT_SIX_EVDEV_CODE);
        let (state, _) = snip_key(state, key);
        let (state, _) = snip_key(state, DIGIT_THREE_EVDEV_CODE);
        assert_eq!(
            snip_status(&state, &snip_state(&state).unwrap()).line(),
            format!(
                "{}×{} @ {rate} fps · {}",
                shape.0,
                shape.1,
                match quality {
                    RecordingQuality::Smaller => "smaller file",
                    RecordingQuality::Balanced => "balanced",
                    RecordingQuality::High => "high quality",
                }
            )
        );
        let (state, action) = snip_key(state, RETURN_EVDEV_CODE);
        let started = expect_start_capture(&action);
        assert_eq!(
            (started.scale_percent, started.frames_per_second),
            (scale, rate)
        );
        assert_eq!(
            started
                .parameters
                .get(RECORDER_QUALITY_PARAMETER)
                .map(Vec::as_slice),
            Some(quality.key().as_bytes())
        );
        assert_eq!(owned_persistent_state(&state).recording_quality, quality);

        let mut reopened = state;
        update_generation_state(&mut reopened, |generation| generation.recording = None);
        let reopened = open_snip_on(reopened);
        assert_eq!(snip_state(&reopened).unwrap().quality, quality);
    }
}

#[test]
fn audio_consent_starts_off_and_all_four_combinations_stay_distinct() {
    let clock_directory = tempfile::tempdir().unwrap();
    seeddesk_core::clock::harness::HarnessClock::install(clock_directory.path());
    let expected_consent_started = super::super::desktop::autostart::monotonic_micros().unwrap();
    available_capture_sources();
    let state = snipping_state(Point { x: 12.0, y: 200.0 }, &two_screens());
    let snip = snip_state(&state).unwrap();
    assert!(!snip.microphone && !snip.system);
    let (state, _) = snip_key(state, DIGIT_SIX_EVDEV_CODE);
    let (state, _) = snip_key(state, MICROPHONE_EVDEV_CODE);
    let (state, _) = snip_key(state, SYSTEM_AUDIO_EVDEV_CODE);
    assert!(snip_state(&state).unwrap().microphone);
    assert!(snip_state(&state).unwrap().system);
    let (state, _) = snip_key(state, PRINT_EVDEV_CODE);
    let reopened = open_snip_on(state);
    let snip = snip_state(&reopened).unwrap();
    assert!(
        !snip.microphone && !snip.system,
        "consent is per invocation"
    );

    for (microphone, system) in [(false, false), (true, false), (false, true), (true, true)] {
        let (state, action) = recording_with_audio(microphone, system);
        let parameters = expect_start_capture(&action).parameters;
        assert_eq!(
            parameters
                .get(RECORDER_MICROPHONE_PARAMETER)
                .is_some_and(|name| !name.is_empty()),
            microphone
        );
        assert_eq!(
            parameters
                .get(RECORDER_SYSTEM_PARAMETER)
                .is_some_and(|name| !name.is_empty()),
            system
        );
        // The recorder is told when this consent began, on the clock it
        // shares with the generation, so a slow launch cannot shorten the
        // recording the person was told they were making.
        let consent_started = parameters
            .get(RECORDER_CONSENT_STARTED_PARAMETER)
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .and_then(|text| text.parse::<u64>().ok())
            .expect("the consent start is a monotonic reading in microseconds");
        assert_eq!(consent_started, expected_consent_started);
        assert_eq!(
            recording_readout(&state),
            Some(RecordingReadout::Running {
                seconds: 0,
                microphone,
                microphone_muted: false,
                system,
            })
        );
    }

    let (state, _) = recording_with_audio(true, false);
    stand_in_audio_sources(
        Some(b"synthetic-microphone"),
        Some(true),
        Some(b"synthetic-output.monitor"),
    );
    assert_eq!(
        recording_readout(&state),
        Some(RecordingReadout::Running {
            seconds: 0,
            microphone: true,
            microphone_muted: true,
            system: false,
        }),
        "server mute is visible but does not revoke microphone consent"
    );
}

#[test]
fn unavailable_audio_never_crosses_sources_and_defaults_do_not_revoke_consent() {
    // Exercise the running desktop after its independent initial device query.
    let _ = settle_mouse();
    stand_in_audio_sources(None, None, Some(b"only-system.monitor"));
    let state = snipping_state(Point { x: 12.0, y: 200.0 }, &two_screens());
    let (state, _) = snip_key(state, DIGIT_SIX_EVDEV_CODE);
    let (state, _) = snip_key(state, MICROPHONE_EVDEV_CODE);
    let (state, _) = snip_key(state, SYSTEM_AUDIO_EVDEV_CODE);
    let snip = snip_state(&state).unwrap();
    assert!(!snip.microphone, "system audio never substitutes for a mic");
    assert!(snip.system);

    // A source which disappears after it was selected can still be
    // unchecked. Losing one option must never trap the tool in a state
    // where video-only or the other source cannot be started.
    stand_in_audio_sources(None, None, None);
    let (state, _) = snip_key(state, SYSTEM_AUDIO_EVDEV_CODE);
    assert!(!snip_state(&state).unwrap().system);

    let (state, action) = recording_with_audio(true, true);
    let capture = expect_start_capture_id(&action);
    stand_in_audio_sources(
        Some(b"replacement-microphone"),
        Some(false),
        Some(b"synthetic-output.monitor"),
    );
    let (state, action) = pointer_event(
        state,
        DesktopEvent::Clock {
            time: CLOCK_LAYOUT_SAMPLE,
        },
    );
    assert!(flatten_actions(action)
        .into_iter()
        .all(|action| { !matches!(action, DesktopAction::StopDesktopCapture { .. }) }));
    let recording = owned_generation_state(&state).recording.unwrap();
    assert_eq!(recording.capture, capture);
    assert_eq!(
        recording.microphone.as_deref(),
        Some(b"synthetic-microphone".as_slice())
    );
    assert_eq!(
        recording.system.as_deref(),
        Some(b"synthetic-output.monitor".as_slice())
    );
    assert!(!recording.finalizing);
    assert_eq!(recording.stop_reason, None);
}

#[test]
fn locking_stops_the_exact_stream_before_the_curtain_can_capture() {
    let (state, action) = recording_with_audio(true, true);
    let capture = expect_start_capture_id(&action);
    let (state, action, consumed) = press_key(state, MOD_SUPER, LOCK_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(action, DesktopAction::StopDesktopCapture { capture });
    assert!(owned_generation_state(&state).recording.unwrap().finalizing);
    assert!(owned_generation_state(&state).locked());
    assert!(snip_state(&state).is_none());
}

#[test]
fn the_snipping_tool_records_the_screen_the_pointer_is_on() {
    let outputs = two_screens();
    let (state, action) = recording_state(pt(12.0, 34.0), &outputs);
    let started = expect_start_capture(&action);
    assert_eq!(
        *started.source,
        DesktopCaptureSource::DesktopRegion { region: outputs[0] },
        "the screen the pointer is on"
    );
    let region = started.source.initial_region();
    assert_eq!(started.application_id, RECORDER_APPLICATION_ID);
    assert_eq!(
        started.frames_per_second,
        RecordingQuality::Balanced.frames_per_second()
    );
    // Balanced deliberately trades some resolution for encoder headroom.
    assert_eq!(started.scale_percent, 75);
    assert!(
        validate_capture_stream(region, started.scale_percent, started.frames_per_second).is_ok()
    );
    // The program reading the frames is told their shape, because a raw
    // frame carries no header that could tell it.
    let (width, height) = capture_device_size(region, started.scale_percent);
    assert_eq!(
        started
            .parameters
            .get(RECORDER_FRAME_WIDTH_PARAMETER)
            .cloned(),
        Some(width.to_string().into_bytes())
    );
    assert_eq!(
        started
            .parameters
            .get(RECORDER_FRAME_HEIGHT_PARAMETER)
            .cloned(),
        Some(height.to_string().into_bytes())
    );
    assert_eq!(
        started
            .parameters
            .get(RECORDER_FRAME_RATE_PARAMETER)
            .cloned(),
        Some(started.frames_per_second.to_string().into_bytes())
    );
    assert_eq!(
        started.parameters.get(RECORDER_QUALITY_PARAMETER),
        Some(&b"balanced".to_vec())
    );
    assert_eq!(
        started.parameters.get(RECORDER_MICROPHONE_PARAMETER),
        Some(&Vec::new())
    );
    assert_eq!(
        started.parameters.get(RECORDER_SYSTEM_PARAMETER),
        Some(&Vec::new())
    );
    let written = String::from_utf8(
        started
            .parameters
            .get(RECORDER_OUTPUT_PARAMETER)
            .cloned()
            .expect("a recording states the file it is written to"),
    )
    .expect("a recording's path is text");
    assert!(
        written.ends_with(RECORDING_FILE_SUFFIX),
        "a recording is written to a video file, not to {written}"
    );
    // The tool goes with the recording it started, so nothing it drew can
    // stand in the frames that follow.
    assert_eq!(snip_state(&state), None);
    let recording = owned_generation_state(&state)
        .recording
        .expect("a started recording is what the desktop is now showing");
    assert_eq!(recording.capture, started.capture);
    assert_eq!(recording.path, written);
}

#[test]
fn a_recording_is_stopped_by_the_key_that_started_it() {
    let outputs = two_screens();
    let (state, action) = recording_state(Point { x: 12.0, y: 34.0 }, &outputs);
    let capture = expect_start_capture_id(&action);
    // Print opened the tool and started the recording; while one runs it
    // is the key that stops it rather than the key that opens the tool
    // again, because the tool is not on the screen to say so any more.
    let (state, action, consumed) = press_key(state, MOD_NONE, PRINT_EVDEV_CODE);
    assert!(consumed, "Print is the desktop's key");
    assert_eq!(action, DesktopAction::StopDesktopCapture { capture });
    assert_eq!(
        snip_state(&state),
        None,
        "stopping a recording does not also open the tool"
    );
    assert!(
        owned_generation_state(&state).recording.is_some(),
        "the recording stands until the broker says its file is written"
    );
    assert!(owned_generation_state(&state).recording.unwrap().finalizing);
    assert_eq!(
        recording_readout(&state),
        Some(RecordingReadout::Finalizing),
        "Stop removes sensitive-source indicators before media finalization"
    );
    assert_eq!(
        recording_outline(
            &state,
            &owned_generation_state(&state)
                .recording
                .expect("the draft is finalizing")
        ),
        None,
        "a stopped capture no longer wears the live target outline"
    );
    let reloaded = migrate_state(state.clone());
    assert_eq!(
        recording_readout(&reloaded),
        Some(RecordingReadout::Finalizing),
        "reload preserves the stopped consent boundary without restoring live indicators"
    );
    let (reloaded, repeated, consumed) = press_key(reloaded, MOD_NONE, PRINT_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(repeated, DesktopAction::None, "Stop is sent only once");
    assert!(
        owned_generation_state(&reloaded)
            .recording
            .unwrap()
            .finalizing
    );
}

fn region_recording_state(outputs: &[Rect], from: Point, to: Point) -> (DesktopState, Rect) {
    a_session_home_is_standing();
    let state = snipping_state(from, outputs);
    let (state, action) = snip_key(state, DIGIT_SIX_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    let (state, action) = snip_drag(state, from, to);
    (state, expect_start_capture(&action).source.initial_region())
}

/// Extracts recording-frame rects while excluding same-colored bar indicator dots (which stay
/// wholly inside the bar, unlike frame bands).
fn recording_frame_art(state: &DesktopState) -> Vec<SceneRect> {
    state
        .scene
        .iter()
        .filter(|element| element.rgba == recording_rgba())
        .map(|element| element.rectangle)
        .filter(|box_rectangle| {
            !state
                .outputs
                .iter()
                .any(|output| box_rectangle.fits(bar_rect(shell(*output))))
        })
        .collect()
}

#[test]
fn a_running_recording_is_framed_just_outside_what_it_records() {
    let outputs = vec![rect(0, 0, 1920, 1080)];
    let (state, region) = region_recording_state(
        &outputs,
        Point { x: 300.0, y: 200.0 },
        Point { x: 900.0, y: 600.0 },
    );
    assert_eq!(region, rect(300, 200, 600, 400));
    let framed = recording_frame_art(&state);
    assert!(!framed.is_empty(), "a running recording is framed");
    // The whole reason the frame can stand there at all: a recording
    // composes the very scene the displays are showing, so a mark on the
    // recorded rectangle would be burned into every frame of the file.
    for box_rectangle in &framed {
        assert!(
            !box_rectangle.intersects(region),
            "{box_rectangle:?} is inside {region:?}, so it would be in the recording"
        );
    }
    let gap = f64::from(RECORDING_FRAME_GAP);
    let left = f64::from(region.x) - gap - 0.5;
    let right = f64::from(region.right()) + gap + 0.5;
    let top = f64::from(region.y) - gap - 0.5;
    let bottom = f64::from(region.bottom()) + gap + 0.5;
    let middle_x = f64::from(region.x) + f64::from(region.width) / 2.0;
    let middle_y = f64::from(region.y) + f64::from(region.height) / 2.0;
    // Four sides and four corners: the corners are what say the frame
    // closes rather than leaving the recorded area's extent to be guessed
    // from four separate strokes.
    for point in [
        pt(middle_x, top),
        pt(middle_x, bottom),
        pt(left, middle_y),
        pt(right, middle_y),
        Point { x: left, y: top },
        Point { x: right, y: top },
        Point { x: left, y: bottom },
        pt(right, bottom),
    ] {
        assert!(
            framed
                .iter()
                .any(|box_rectangle| box_rectangle.contains(point)),
            "{point:?} is on the frame around {region:?}"
        );
    }
    // And the gap itself stays bare. It is what keeps the frame out of the
    // file even where a display's scale puts the capture's own edge a
    // fraction of a logical pixel outside the rectangle this desktop named.
    for point in [
        pt(f64::from(region.x) - 0.5, middle_y),
        pt(f64::from(region.right()) + 0.5, middle_y),
        pt(middle_x, f64::from(region.y) - 0.5),
        pt(middle_x, f64::from(region.bottom()) + 0.5),
    ] {
        assert!(
            !framed
                .iter()
                .any(|box_rectangle| box_rectangle.contains(point)),
            "{point:?} is the gap between {region:?} and its frame"
        );
    }
    // A frame that ate clicks for the length of a recording would be worse
    // than no frame at all.
    assert!(
        state
            .scene
            .iter()
            .all(|element| element.rgba != recording_rgba() || !element.pointer_opaque),
        "nothing drawn in the recording red claims the pointer"
    );
}

#[test]
fn a_recording_of_a_whole_screen_is_framed_on_the_screen_beside_it() {
    // Recorded screen itself cannot show a frame without capturing it, so only the shared edge on
    // the adjacent screen is drawn.
    let outputs = two_screens();
    let (state, _) = recording_state(Point { x: 12.0, y: 34.0 }, &outputs);
    let recorded = outputs[0];
    let framed = recording_frame_art(&state);
    assert_eq!(
        framed,
        vec![SceneRect::from_logical(Rect {
            x: recorded.right() + RECORDING_FRAME_GAP,
            y: 0,
            width: RECORDING_FRAME_THICKNESS,
            // Clipped to the screen it lands on, which is shorter than the
            // one being recorded.
            height: outputs[1].height,
        })],
        "the only band with a screen to fall on is the one between them"
    );
}

#[test]
fn the_frame_goes_when_the_recording_it_marks_does() {
    let outputs = vec![rect(0, 0, 1920, 1080)];
    let (state, _) = region_recording_state(
        &outputs,
        Point { x: 300.0, y: 200.0 },
        Point { x: 900.0, y: 600.0 },
    );
    let capture = owned_generation_state(&state)
        .recording
        .expect("a recording is running")
        .capture;
    let (state, _) = recording_completed_event(
        state,
        capture_ended_event(
            capture,
            u64::from(RecordingQuality::Balanced.frames_per_second()),
            DesktopCaptureOutcome::Completed,
        ),
    );
    assert_eq!(
        recording_frame_art(&state),
        Vec::new(),
        "nothing is being recorded, so nothing is framed"
    );
}

#[test]
fn the_broker_owned_capture_source_keeps_the_outline_across_reload() {
    // The stable source is now broker state as well as generation state.
    // A legacy optional outline hint can be absent without losing either
    // the stream or the visible target derived from that source.
    let outputs = two_screens();
    let (state, action) = recording_state(Point { x: 12.0, y: 34.0 }, &outputs);
    let capture = expect_start_capture_id(&action);
    let expected_frame = recording_frame_art(&state);
    let mut older = state;
    older.generation_state.edit_json(|wire| {
        let recording = wire
            .get_mut("recording")
            .and_then(serde_json::Value::as_object_mut)
            .expect("a running recording is an object in the generation's state");
        recording
            .remove("region")
            .expect("this desktop writes the rectangle it records");
        recording
            .remove("finalizing")
            .expect("this desktop writes the capture lifecycle");
    });
    assert!(
        validate_private_state(&older).is_ok(),
        "a state written without the rectangle is still a state this desktop can take over"
    );
    let older = migrate_state(older);
    let recording = owned_generation_state(&older)
        .recording
        .expect("the recording carries on across the reload");
    assert_eq!(recording.capture, capture);
    assert_eq!(recording.region, None);
    assert_eq!(
        recording_frame_art(&older),
        expected_frame,
        "the broker-owned source still names the exact outline"
    );
    assert_eq!(
        recording_readout(&older),
        Some(RecordingReadout::Running {
            seconds: 0,
            microphone: false,
            microphone_muted: false,
            system: false,
        }),
        "the bar still says a recording is running"
    );
}

#[test]
fn a_finished_recording_saves_itself_without_asking_or_touching_the_clipboard() {
    let outputs = two_screens();
    let (mut state, action) = recording_state(pt(12.0, 34.0), &outputs);
    let started = expect_start_capture(&action);
    let capture = started.capture;
    let path = owned_generation_state(&state)
        .recording
        .expect("a recording is running")
        .path;
    state.captures = vec![seeddesk_core::desktop_protocol::DesktopCapture {
        capture,
        width: 1440,
        height: 810,
        frames_per_second: RecordingQuality::Balanced.frames_per_second(),
        source: started.source.identity(),
        cursor_mode: DesktopCaptureCursorMode::Embedded,
        scale_percent: started.scale_percent,
        application_instance: None,
        frames: u64::from(RecordingQuality::Balanced.frames_per_second()) * 7,
    }];
    assert_eq!(
        recording_readout(&state),
        Some(RecordingReadout::Running {
            seconds: 7,
            microphone: false,
            microphone_muted: false,
            system: false,
        }),
        "the bar counts the recording's length as the broker counts its frames"
    );
    let (state, action) = recording_completed_event(
        state,
        capture_ended_event(
            capture,
            u64::from(RecordingQuality::Balanced.frames_per_second()) * 7,
            DesktopCaptureOutcome::Completed,
        ),
    );
    let saver = expect_background_job(&action);
    assert_eq!(saver.application_id, SAVER_APPLICATION_ID);
    assert_eq!(
        saver
            .parameters
            .get(MEDIA_INPUT_PARAMETER)
            .map(Vec::as_slice),
        Some(path.as_bytes()),
        "the saver is pointed at the draft the recording just wrote"
    );
    let filename = String::from_utf8(
        saver
            .parameters
            .get(MEDIA_FILENAME_PARAMETER)
            .cloned()
            .expect("the desktop names the file itself"),
    )
    .expect("a recording's name is text");
    let job = saver.job;
    assert!(valid_recording_filename(&filename));
    let generation = owned_generation_state(&state);
    assert_eq!(
        generation.recording, None,
        "a recording that has ended is not still running"
    );
    assert_eq!(
        generation
            .recording_save
            .first()
            .map(|save| save.draft.clone()),
        Some(path),
        "the draft being claimed is the one the recording wrote"
    );
    assert_eq!(
        recording_readout(&state),
        Some(RecordingReadout::Saving),
        "the bar says the recording is being put away, not that it is waiting on anybody"
    );

    // Nothing modal stands over the desktop, so the keys that follow a
    // recording belong to whatever had the keyboard before it.
    for evdev_code in [RETURN_EVDEV_CODE, ESCAPE_EVDEV_CODE, LEFT_EVDEV_CODE] {
        let (_, action, consumed) = press_key(state.clone(), MOD_NONE, evdev_code);
        assert_eq!(action, DesktopAction::None);
        assert!(
            !consumed,
            "a finished recording swallows no key, and {evdev_code} is not the desktop's"
        );
    }

    let (saved, action) = pointer_event(
        state,
        background_job_ended(job, BackgroundJobOutcome::Completed),
    );
    assert_eq!(
        action,
        DesktopAction::None,
        "saving a recording never puts anything on the clipboard"
    );
    assert_eq!(owned_generation_state(&saved).recording_save, Vec::new());
    assert_eq!(
        recording_readout(&saved),
        Some(RecordingReadout::Saved { reason: None })
    );
    let saved_path = owned_generation_state(&saved)
        .recording_notice
        .and_then(|notice| notice.path)
        .expect("the bar names the file that now exists");
    assert!(valid_saved_recording_path(&saved_path));
    assert!(saved_path.ends_with(&filename));
}

#[test]
fn a_save_that_failed_leaves_the_draft_for_the_next_opening_of_the_tool() {
    a_session_home_is_standing();
    let state = finished_recording_state();
    let save = owned_generation_state(&state)
        .recording_save
        .first()
        .cloned()
        .expect("a finished recording is being claimed");
    let failed = pointer_event(
        state,
        background_job_ended(save.job, BackgroundJobOutcome::Failed),
    )
    .0;
    assert_eq!(
        owned_generation_state(&failed).recording_save,
        Vec::new(),
        "a job that came back is no longer running"
    );
    assert_eq!(
        recording_readout(&failed),
        Some(RecordingReadout::Failed),
        "the bar never claims a file that does not exist"
    );

    // The draft the failed save left behind is a complete recording. The
    // next time the tool is opened it is claimed, silently, and the tool
    // opens exactly as it would have anyway.
    let _drafts = one_abandoned_draft();
    let directory = recording_draft_directory().expect("the session has a draft directory");
    fs::create_dir_all(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let draft = Path::new(&save.draft);
    seeddesk_atomic_file::write(draft, b"synthetic completed media").unwrap();
    let inode = fs::metadata(draft).unwrap();
    seeddesk_atomic_file::write(
        draft.with_extension("json"),
        serde_json::to_vec(&completed_sidecar(&inode, 3_000)).unwrap(),
    )
    .unwrap();

    let mut reopened = failed;
    reopened.pointer = Point { x: 12.0, y: 34.0 };
    let (mut reopened, action, consumed) = press_key(reopened, MOD_NONE, PRINT_EVDEV_CODE);
    assert!(consumed, "Print is the desktop's key");
    assert_eq!(
        action,
        DesktopAction::None,
        "Print opens the tool without waiting for recovery"
    );
    assert!(
        snip_state(&reopened).is_some(),
        "the tool is usable before recovery replies"
    );
    supply_recording_recovery(seeddesk_core::recording_store::Recovery {
        drafts: vec![draft.to_path_buf()],
        unreadable: 0,
        kept: 0,
    });
    let action = poll_recording_recovery(&mut reopened);
    let saver = expect_background_job(&action);
    assert_eq!(saver.application_id, SAVER_APPLICATION_ID);
    assert_eq!(
        saver
            .parameters
            .get(MEDIA_INPUT_PARAMETER)
            .map(Vec::as_slice),
        Some(save.draft.as_bytes())
    );
    assert!(
        snip_state(&reopened).is_some(),
        "claiming an old draft is not what Print was pressed for"
    );

    let _ = fs::remove_file(draft);
    let _ = fs::remove_file(draft.with_extension("json"));
}

#[test]
fn a_save_in_flight_survives_a_reload_and_still_answers_its_own_job() {
    let state = finished_recording_state();
    let save = owned_generation_state(&state)
        .recording_save
        .first()
        .cloned()
        .expect("a finished recording is being claimed");
    assert!(
        recording_job_running(&state),
        "powering off through a half-moved draft is what this stops"
    );
    let migrated = migrate_state(state);
    assert_eq!(
        owned_generation_state(&migrated).recording_save,
        vec![save.clone()]
    );
    let stale = pointer_event(
        migrated.clone(),
        background_job_ended(save.job.saturating_add(1), BackgroundJobOutcome::Completed),
    )
    .0;
    assert_eq!(
        owned_generation_state(&stale).recording_save,
        vec![save.clone()],
        "another generation's job is not this save coming back"
    );
    let saved = pointer_event(
        migrated,
        background_job_ended(save.job, BackgroundJobOutcome::Completed),
    )
    .0;
    assert_eq!(
        owned_generation_state(&saved)
            .recording_notice
            .and_then(|notice| notice.path)
            .as_deref(),
        Some(save.saved.as_str())
    );
    assert!(!recording_job_running(&saved));
}

#[test]
fn draft_names_are_unique_private_and_migrated_media_state_is_bounded() {
    a_session_home_is_standing();
    let state = screen_state(Point { x: 12.0, y: 200.0 }, &two_screens());
    let first = recording_path(&state).expect("a private staging name");
    let second = recording_path(&state).expect("another private staging name");
    assert_ne!(first, second);
    assert!(valid_draft_path(&first));
    assert!(valid_draft_path(&second));

    let mut state = finished_recording_state();
    update_generation_state(&mut state, |generation| {
        generation.recording_save.first_mut().unwrap().draft = "/etc/passwd".to_owned();
    });
    assert!(validate_private_state(&state).is_err());

    let mut state = finished_recording_state();
    update_generation_state(&mut state, |generation| {
        generation.recording_save.first_mut().unwrap().saved = "../escape.mp4".to_owned();
    });
    assert!(validate_private_state(&state).is_err());
}

#[test]
fn a_recording_that_failed_names_no_file() {
    let outputs = two_screens();
    let (state, action) = recording_state(Point { x: 12.0, y: 34.0 }, &outputs);
    let capture = expect_start_capture_id(&action);
    let (state, action) = recording_completed_event(
        state,
        capture_ended_event(capture, 0, DesktopCaptureOutcome::Failed),
    );
    assert_eq!(
        action,
        DesktopAction::None,
        "a recording with no file behind it puts nothing on the clipboard"
    );
    assert_eq!(recording_readout(&state), Some(RecordingReadout::Failed));
    let mut state = state;
    for _ in 0..RECORDING_NOTICE_SECONDS {
        assert!(recording_readout(&state).is_some());
        let (next, _) = pointer_event(
            state,
            DesktopEvent::Clock {
                time: CLOCK_LAYOUT_SAMPLE,
            },
        );
        state = next;
    }
    assert_eq!(
        recording_readout(&state),
        None,
        "the bar is the clock's again a few seconds later"
    );
}

#[test]
fn completed_recording_keeps_the_admitted_library_through_save_and_restore() {
    a_session_home_is_standing();
    let (state, action) = recording_state(Point { x: 12.0, y: 34.0 }, &two_screens());
    let capture = expect_start_capture_id(&action);
    let recording = owned_generation_state(&state).recording.unwrap();
    let _drafts = one_abandoned_draft();
    let draft = Path::new(&recording.path);
    let directory = draft.parent().unwrap();
    fs::create_dir_all(directory).unwrap();
    fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
    seeddesk_atomic_file::write(draft, b"completed media").unwrap();
    seeddesk_atomic_file::write(
        draft.with_extension("json"),
        serde_json::to_vec(&completed_sidecar(&fs::metadata(draft).unwrap(), 1_250)).unwrap(),
    )
    .unwrap();
    let library = tempfile::tempdir().unwrap();
    let inode = fs::metadata(library.path()).unwrap();
    let destination = seeddesk_core::recording_store::VideoDestination {
        path: library.path().to_owned(),
        device: inode.dev(),
        inode: inode.ino(),
    };
    seeddesk_core::recording_store::retain_video_destination(
        session_home().unwrap(),
        draft,
        &destination,
    )
    .unwrap();
    let (state, action) = recording_completed_event(
        state,
        capture_ended_event(capture, 30, DesktopCaptureOutcome::Completed),
    );
    assert!(matches!(action, DesktopAction::StartBackgroundJob { .. }));
    let generation = owned_generation_state(&state);
    let save = generation.recording_save.last().unwrap();
    assert_eq!(save.destination.as_ref(), Some(&destination));
    assert_eq!(Path::new(&save.saved).parent(), Some(library.path()));
    let restored: GenerationState =
        serde_json::from_value(serde_json::to_value(&generation).unwrap()).unwrap();
    // Drop library before validating so validation cannot rely on XDG config or filesystem probing.
    drop(library);
    assert!(validate_recording_state(&state, &restored).is_ok());
    let mut forged = restored;
    forged.recording_save.last_mut().unwrap().saved = session_home()
        .unwrap()
        .join("Videos/other.mp4")
        .to_string_lossy()
        .into_owned();
    assert!(validate_recording_state(&state, &forged).is_err());
    fs::remove_file(draft).unwrap();
    fs::remove_file(draft.with_extension("json")).unwrap();
    fs::remove_file(seeddesk_core::recording_store::video_destination_receipt(
        draft,
    ))
    .unwrap();
}

#[test]
fn a_failed_stream_saves_its_inode_bound_playable_prefix_and_says_it_ended_early() {
    a_session_home_is_standing();
    let outputs = two_screens();
    let (state, action) = recording_state(Point { x: 12.0, y: 34.0 }, &outputs);
    let capture = expect_start_capture_id(&action);
    let recording = owned_generation_state(&state)
        .recording
        .expect("the recording policy survives until completion");
    let _drafts = one_abandoned_draft();
    let draft = Path::new(&recording.path);
    let directory = draft.parent().expect("a draft has a private directory");
    fs::create_dir_all(directory).unwrap();
    fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
    seeddesk_atomic_file::write(draft, b"synthetic playable prefix from the trusted helper")
        .unwrap();
    let inode = fs::metadata(draft).unwrap();
    seeddesk_atomic_file::write(
        draft.with_extension("json"),
        serde_json::to_vec(&completed_sidecar(&inode, 1_250)).unwrap(),
    )
    .unwrap();

    let (state, action) = recording_completed_event(
        state,
        capture_ended_event(
            capture,
            u64::from(recording.frames_per_second),
            DesktopCaptureOutcome::Failed,
        ),
    );
    let job = expect_background_job(&action).job;
    let saved = pointer_event(
        state,
        background_job_ended(job, BackgroundJobOutcome::Completed),
    )
    .0;
    assert_eq!(
        recording_readout(&saved),
        Some(RecordingReadout::Saved {
            reason: Some(RecordingFailure::Capture),
        }),
        "the file exists, and the bar says nobody asked the recording to stop"
    );

    let _ = fs::remove_file(draft);
    let _ = fs::remove_file(draft.with_extension("json"));
}

#[test]
fn the_snipping_toolbar_fits_the_narrowest_screen_this_desktop_draws_a_bar_on() {
    // Video mode is the tallest toolbar state, so it must fit within the 1280x1024 minimum
    // bar-capable screen to remain discoverable.
    let (width, height) = snip_panel_size(SnipKind::Video);
    let narrow = rect(0, 0, 1280, 1024);
    assert!(
        width <= narrow.width && height + SNIP_TOOLBAR_MARGIN * 2 <= narrow.height,
        "the {width}x{height} toolbar does not fit a {}x{} screen",
        narrow.width,
        narrow.height
    );
    let state = snipping_state(Point { x: 12.0, y: 34.0 }, &[narrow]);
    let snip = snip_state(&state).expect("the tool is open");
    assert!(snip_layout(&state, &snip).is_some());
}

#[test]
fn a_recording_reserves_one_place_on_every_bar() {
    let outputs = two_screens();
    let quiet = screen_state(Point { x: 12.0, y: 34.0 }, &outputs);
    for output in shell_outputs(&migrate_state(quiet)) {
        assert_eq!(
            bar_status(output).recording,
            None,
            "a desktop recording nothing says nothing about recording"
        );
    }
    let (recording, _) = recording_state(Point { x: 12.0, y: 34.0 }, &outputs);
    let outputs = shell_outputs(&recording);
    assert!(
        outputs.iter().all(|output| output.recording),
        "a recording is the desktop's, so every bar says so"
    );
    for output in outputs {
        let status = bar_status(output);
        let box_rectangle = status
            .recording
            .expect("a 1920x1080 bar has room for the readout");
        assert!(
            status
                .frame_rate
                .is_none_or(|frame_rate| box_rectangle.right() <= frame_rate.x),
            "the readout stands left of everything else the status area carries"
        );
    }
}

#[test]
fn a_recordings_own_location_survives_being_written_as_a_reference() {
    // Whatever a session's home is called, the reference a file manager
    // reads has to survive it: a space is not a separator, and no byte
    // outside the unreserved set is left standing as itself.
    assert_eq!(
        program::file_uri(b"/home/a b/Videos/SeedDesk-2026.mp4"),
        "file:///home/a%20b/Videos/SeedDesk-2026.mp4"
    );
    assert_eq!(
        program::file_uri("/home/uwe/Videos/ü.mp4".as_bytes()),
        "file:///home/uwe/Videos/%C3%BC.mp4"
    );
}

#[test]
fn restart_recovery_claims_the_newest_draft_and_refuses_a_replaced_one() {
    a_session_home_is_standing();
    let _drafts = one_abandoned_draft();
    let directory = recording_draft_directory().expect("the session has a draft directory");
    fs::create_dir_all(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let nonce = uuid::Uuid::new_v4();
    let older = directory.join(format!(".draft-recovery-{nonce}-older.mp4"));
    let trimmed = directory.join(format!(".draft-recovery-{nonce}-newer.mp4"));

    let write_complete = |path: &Path| {
        seeddesk_atomic_file::write(path, b"synthetic completed media").unwrap();
        let inode = fs::metadata(path).unwrap();
        seeddesk_atomic_file::write(
            path.with_extension("json"),
            serde_json::to_vec(&completed_sidecar(&inode, 86_401_000)).unwrap(),
        )
        .unwrap();
    };
    write_complete(&older);
    assert_eq!(
        completed_recording_metadata(older.to_str().unwrap())
            .unwrap()
            .0
            .duration_millis,
        86_401_000,
        "a complete recording beyond one day remains recoverable"
    );
    // Two sidecars written in the same second are ordered by nothing this
    // can rely on, so each is dated, at fixed times, and the one that must
    // win is made plainly newer.
    let written = SystemTime::UNIX_EPOCH + Duration::from_secs(1_767_268_800);
    set_modified(&older.with_extension("json"), written);
    write_complete(&trimmed);
    set_modified(
        &trimmed.with_extension("json"),
        written + Duration::from_secs(60),
    );

    let mut state = desk_state();
    supply_recording_recovery(seeddesk_core::recording_store::Recovery {
        drafts: vec![older.clone(), trimmed.clone()],
        ..Default::default()
    });
    let action = poll_recording_recovery(&mut state);
    assert!(matches!(action, DesktopAction::StartBackgroundJob { .. }));
    let claimed = generation_state(&state).recording_save[0].draft.clone();
    assert_eq!(Path::new(&claimed), trimmed);
    // The production completion cannot overtake a save already in flight.
    supply_recording_recovery(seeddesk_core::recording_store::Recovery {
        drafts: vec![older.clone()],
        ..Default::default()
    });
    assert_eq!(poll_recording_recovery(&mut state), DesktopAction::None);
    assert_eq!(generation_state(&state).recording_save.len(), 1);
    assert_eq!(generation_state(&state).recording_save[0].draft, claimed);

    // Hard-link to keep the inode allocated so ext4 cannot reuse it for the replacement file.
    let pinned = trimmed.with_extension("pinned");
    fs::hard_link(&trimmed, &pinned).unwrap();
    fs::remove_file(&trimmed).unwrap();
    seeddesk_atomic_file::write(&trimmed, b"replacement").unwrap();
    assert_ne!(
        fs::metadata(&trimmed).unwrap().ino(),
        fs::metadata(&pinned).unwrap().ino(),
        "the replacement has to be a different file for the guard to be what refuses it"
    );
    assert!(
        completed_recording_metadata(trimmed.to_str().unwrap()).is_none(),
        "an inode-bound sidecar never blesses a replacement at the same path"
    );

    update_generation_state(&mut state, |generation| generation.recording_save.clear());
    supply_recording_recovery(seeddesk_core::recording_store::Recovery {
        drafts: vec![trimmed.clone()],
        ..Default::default()
    });
    assert_eq!(
        poll_recording_recovery(&mut state),
        DesktopAction::None,
        "a replaced candidate cannot be handed to the saver"
    );
    assert!(generation_state(&state).recording_save.is_empty());
    assert!(generation_state(&state)
        .media_warnings
        .iter()
        .any(|warning| warning
            .lines
            .iter()
            .any(|line| line.contains("1 unreadable"))));

    let _ = fs::remove_file(&pinned);
    for path in [&older, &trimmed] {
        let _ = fs::remove_file(path);
        let _ = fs::remove_file(path.with_extension("json"));
    }
}

#[test]
fn the_snipping_tool_is_put_away_by_escape_and_by_print() {
    for evdev_code in [ESCAPE_EVDEV_CODE, PRINT_EVDEV_CODE] {
        let state = snipping_state(Point { x: 12.0, y: 34.0 }, &two_screens());
        let (state, action) = snip_key(state, evdev_code);
        assert_eq!(
            action,
            DesktopAction::None,
            "abandoning a snip copies nothing"
        );
        assert_eq!(snip_state(&state), None);
        assert_eq!(
            state.appearance.held_desktop_frame, None,
            "abandoning the tool releases its broker-owned frame"
        );
    }
}

#[test]
fn the_snipping_tool_borrows_the_pointer_for_exactly_as_long_as_it_stands() {
    // Desktop borrows the pointer while snipping so apps holding a pointer lock or confinement
    // cannot block selection, releasing it on close.
    let outputs = two_screens();
    let pointer = Point { x: 12.0, y: 34.0 };
    assert!(
        !screen_state(pointer, &outputs).pointer_borrowed,
        "the desktop borrowed the pointer with no tool standing"
    );
    let open = snipping_state(pointer, &outputs);
    assert!(
        open.pointer_borrowed,
        "the snipping tool left the pointer with whatever program holds it"
    );
    let (video, _) = snip_key(open.clone(), DIGIT_SIX_EVDEV_CODE);
    assert!(
        video.pointer_borrowed,
        "changing the tool's mode gave the pointer back while the tool still stands"
    );
    let (taken, action) = snip_drag(
        open.clone(),
        Point { x: 100.0, y: 200.0 },
        Point { x: 400.0, y: 500.0 },
    );
    captured_region(&action);
    assert_eq!(snip_state(&taken), None);
    assert!(
        !taken.pointer_borrowed,
        "taking the picture did not give the pointer back"
    );
    for evdev_code in [ESCAPE_EVDEV_CODE, PRINT_EVDEV_CODE] {
        let (closed, _) = snip_key(open.clone(), evdev_code);
        assert_eq!(snip_state(&closed), None);
        assert!(
            !closed.pointer_borrowed,
            "putting the tool away with key {evdev_code} did not give the pointer back"
        );
    }
}

#[test]
fn the_open_snipping_tool_keeps_every_key_it_has_no_meaning_for() {
    // The tool is modal, so a key it does not use is swallowed rather
    // than delivered to the application it is standing over — including
    // the ones this desktop would otherwise act on itself.
    let state = snipping_state(Point { x: 12.0, y: 34.0 }, &two_screens());
    for evdev_code in [TERMINAL_EVDEV_CODE, LEFT_EVDEV_CODE, 999] {
        let (after, action, consumed) = press_key(state.clone(), MOD_NONE, evdev_code);
        assert_eq!(action, DesktopAction::None);
        assert!(consumed, "key {evdev_code} must not reach a client");
        assert!(snip_state(&after).is_some(), "and must not close the tool");
    }
}

#[test]
fn the_snipping_toolbar_chooses_the_mode_and_abandons_the_snip() {
    let outputs = two_screens();
    let state = snipping_state(Point { x: 12.0, y: 34.0 }, &outputs);
    let snip = snip_state(&state).expect("the tool is open");
    let layout = snip_layout(&state, &snip).expect("a 1920x1080 screen has room for the toolbar");
    for (mode, box_rectangle) in SnipMode::ALL.into_iter().zip(layout.modes) {
        let (after, action) = snip_press(state.clone(), centre_of(box_rectangle));
        assert_eq!(action, DesktopAction::None, "a mode button copies nothing");
        assert_eq!(
            snip_state(&after).expect("the tool stays open").mode,
            mode,
            "the {mode:?} button chooses that mode"
        );
    }
    let (after, action) = snip_press(state.clone(), centre_of(layout.cancel));
    assert_eq!(action, DesktopAction::None);
    assert_eq!(snip_state(&after), None, "Cancel abandons the snip");
    // The panel is one surface: a press on its background is the
    // toolbar's, never the beginning of a drag on the screen behind it.
    let (after, action) = snip_press(
        state,
        pt(
            f64::from(layout.panel.x) + 2.0,
            f64::from(layout.panel.bottom()) - 2.0,
        ),
    );
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        snip_state(&after).expect("the tool stays open").drag,
        None,
        "the toolbar's own background starts no selection"
    );
}

#[test]
fn a_picture_leaves_out_the_rows_only_a_recording_has() {
    // Quality and audio rows are omitted rather than shown disabled in Picture mode, appearing only
    // when Video is selected.
    let outputs = two_screens();
    let picture = snipping_state(Point { x: 12.0, y: 34.0 }, &outputs);
    let snip = snip_state(&picture).expect("the tool is open");
    assert_eq!(snip.kind, SnipKind::Picture, "the tool opens on a picture");
    let taking_a_picture = snip_layout(&picture, &snip).expect("the toolbar stands");
    assert!(
        taking_a_picture.recording.is_none(),
        "a picture has no quality to choose and no sound to record"
    );

    let (video, _) = snip_key(picture.clone(), DIGIT_SIX_EVDEV_CODE);
    let recording_snip = snip_state(&video).expect("the tool stays open");
    let while_recording = snip_layout(&video, &recording_snip).expect("the toolbar stands");
    let rows = while_recording
        .recording
        .as_ref()
        .expect("a recording has both of them");

    // The rows come and go below everything that chooses between the two
    // kinds, so the Video button stays exactly under the pointer that
    // just clicked it.
    assert_eq!(taking_a_picture.panel.y, while_recording.panel.y);
    assert_eq!(taking_a_picture.modes, while_recording.modes);
    assert_eq!(taking_a_picture.kinds, while_recording.kinds);
    assert_eq!(taking_a_picture.cancel, while_recording.cancel);
    assert_eq!(
        while_recording.panel.height - taking_a_picture.panel.height,
        (SNIP_BUTTON_HEIGHT + SNIP_BUTTON_GAP) * 2,
        "the picture toolbar is exactly those two rows shorter"
    );
    assert!(
        taking_a_picture.hint.bottom() <= taking_a_picture.panel.bottom(),
        "and the line saying what to do next still stands inside it"
    );

    let boxes = [
        rows.qualities[0],
        rows.qualities[1],
        rows.qualities[2],
        rows.microphone,
        rows.system,
    ];
    let drawn = |state: &DesktopState, box_rectangle: Rect| {
        compose_scene(state, None, SceneDetail::FULL)
            .elements
            .iter()
            .any(|element| element.rectangle == SceneRect::from_logical(box_rectangle))
    };
    for box_rectangle in boxes {
        assert!(
            drawn(&video, box_rectangle),
            "a recording draws its own rows"
        );
        assert!(
            !drawn(&picture, box_rectangle),
            "a picture draws nothing where they would stand"
        );
    }

    // And a press where they would have been is no longer a press on
    // anything, however the toolbar happens to have moved underneath it.
    for box_rectangle in boxes {
        let (after, action) = snip_press(picture.clone(), centre_of(box_rectangle));
        assert_eq!(action, DesktopAction::None);
        let after = snip_state(&after).expect("the tool stays open");
        assert_eq!(
            (after.kind, after.quality, after.microphone, after.system),
            (snip.kind, snip.quality, snip.microphone, snip.system),
            "a picture's toolbar answers no press with a recording's choice"
        );
    }
}

#[test]
fn the_quality_keys_reach_no_further_than_the_row_they_belong_to() {
    // Quality digit keys must be ignored in Picture mode so users cannot silently change hidden
    // recording quality without visual feedback.
    let outputs = two_screens();
    let state = snipping_state(Point { x: 12.0, y: 34.0 }, &outputs);
    let opened = snip_state(&state).expect("the tool is open").quality;
    let (state, _) = snip_key(state, DIGIT_NINE_EVDEV_CODE);
    assert_eq!(
        snip_state(&state).expect("the tool stays open").quality,
        opened,
        "a picture has no quality for the key to choose"
    );
    assert_eq!(
        owned_persistent_state(&state).recording_quality,
        opened,
        "and nothing was remembered for the next recording"
    );
    let (state, _) = snip_key(state, DIGIT_SIX_EVDEV_CODE);
    let (state, _) = snip_key(state, DIGIT_NINE_EVDEV_CODE);
    assert_eq!(
        snip_state(&state).expect("the tool stays open").quality,
        RecordingQuality::High,
        "the row the key belongs to is standing now"
    );
    assert_eq!(
        owned_persistent_state(&state).recording_quality,
        RecordingQuality::High
    );
}

#[test]
fn a_click_takes_the_snip_the_screen_and_everything_modes_are_showing() {
    let outputs = two_screens();
    for (mode_key, expected) in [
        (DIGIT_THREE_EVDEV_CODE, outputs[1]),
        (
            DIGIT_FOUR_EVDEV_CODE,
            desktop_bounds(&outputs).expect("two screens have bounds"),
        ),
    ] {
        let state = snipping_state(Point { x: 12.0, y: 34.0 }, &outputs);
        let (state, _) = snip_key(state, mode_key);
        let (state, action) = snip_press(state, pt(2500.0, 900.0));
        assert_eq!(captured_region(&action), expected);
        assert_eq!(snip_state(&state), None);
    }
}

#[test]
fn the_snip_is_taken_of_a_desktop_the_tool_has_already_left() {
    // Closing the tool hides the held-frame overlay before the save/clipboard action runs, while
    // keeping the Print-time frame ID retained off-screen until the file is written.
    let pointer = Point { x: 12.0, y: 34.0 };
    let outputs = two_screens();
    let untouched = migrate_state(screen_state(pointer, &outputs));
    let state = snipping_state(pointer, &outputs);
    let frame = snip_state(&state).expect("the tool is open").frame;
    assert_ne!(
        state.scene, untouched.scene,
        "the open tool is drawn, or this test proves nothing"
    );
    let (state, _) = snip_key(state, DIGIT_THREE_EVDEV_CODE);
    let (state, action) = snip_key(state, RETURN_EVDEV_CODE);
    assert_eq!(held_capture(&action).0, frame);
    assert_eq!(captured_region(&action), outputs[0]);
    assert_eq!(
        state.scene, untouched.scene,
        "the live desktop returns without the tool"
    );
    assert_eq!(
        state.appearance.held_desktop_frame,
        Some(HeldDesktopFrame {
            frame,
            presented: false,
        }),
        "only the picture's save keeps the frame, and nothing shows it"
    );
    assert_eq!(
        state.appearance.cursor, untouched.appearance.cursor,
        "cropping old pixels does not hide the live pointer"
    );
    assert!(
        validate_migration(&untouched, &state).is_ok(),
        "and the desktop it leaves behind is still a valid one"
    );
}

#[test]
fn the_open_snipping_tool_claims_every_screen() {
    // Nothing under the veil may be clicked while the tool stands, the
    // brightened selection included: a press there takes the snip, it
    // does not reach the window that was showing through.
    let outputs = two_screens();
    let state = snipping_state(Point { x: 12.0, y: 34.0 }, &outputs);
    let (state, _) = snip_key(state, DIGIT_FOUR_EVDEV_CODE);
    for output in &outputs {
        for corner in [
            pt(f64::from(output.x) + 0.5, f64::from(output.y) + 0.5),
            pt(
                f64::from(output.right()) - 0.5,
                f64::from(output.bottom()) - 0.5,
            ),
        ] {
            assert!(
                state
                    .scene
                    .iter()
                    .any(|element| element.pointer_opaque && element.rectangle.contains(corner)),
                "{corner:?} is claimed by the open snipping tool"
            );
        }
    }
}

#[test]
fn the_snipping_tool_never_opens_over_a_curtain_or_an_empty_desktop() {
    // A curtained desktop is deliberately showing nothing, and a desktop
    // with no screen has nothing to show. Print stays the desktop's key
    // either way rather than falling through to a client.
    let _drafts = no_abandoned_draft();
    let mut curtained = screen_state(Point { x: 12.0, y: 34.0 }, &two_screens());
    update_generation_state(&mut curtained, |generation| {
        generation.lock = Some(Lock::default())
    });
    let (curtained, action, consumed) = press_key(curtained, MOD_NONE, PRINT_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert!(consumed);
    assert_eq!(snip_state(&curtained), None);
    let (empty, action, consumed) = press_key(
        screen_state(Point { x: 0.0, y: 0.0 }, &[]),
        MOD_NONE,
        PRINT_EVDEV_CODE,
    );
    assert_eq!(action, DesktopAction::None);
    assert!(consumed);
    assert_eq!(snip_state(&empty), None);
}

#[test]
fn a_curtain_or_a_departed_screen_takes_the_open_snipping_tool_with_it() {
    let outputs = two_screens();
    let state = snipping_state(pt(2500.0, 900.0), &outputs);
    assert_eq!(
        snip_state(&state).expect("the tool is open").output,
        1,
        "the toolbar stands on the second screen"
    );
    let mut unplugged = state.clone();
    unplugged.outputs = vec![outputs[0]];
    rehome_displays(&mut unplugged);
    unplugged.pointer = Point { x: 10.0, y: 10.0 };
    let unplugged = migrate_state(unplugged);
    assert_eq!(
        snip_state(&unplugged),
        None,
        "the tool does not outlive the screen it stood on"
    );
    assert_eq!(
        unplugged.appearance.held_desktop_frame, None,
        "unplugging a frozen display also releases its pixels"
    );
    let mut curtained = state;
    update_generation_state(&mut curtained, |generation| {
        generation.lock = Some(Lock::default())
    });
    let curtained = migrate_state(curtained);
    assert_eq!(snip_state(&curtained), None);
    assert_eq!(
        curtained.appearance.held_desktop_frame, None,
        "a privacy curtain retains no picture of the revealed desktop"
    );
}

#[test]
fn a_reload_drops_a_selection_the_pointer_may_no_longer_be_holding() {
    // A restore crosses a generation replacement, so nothing is known
    // about the button that was holding the drag. The tool itself stays —
    // an open panel survives a reload — but its selection does not.
    let state = snipping_state(Point { x: 12.0, y: 34.0 }, &two_screens());
    let (state, action) = snip_press(state, Point { x: 400.0, y: 400.0 });
    assert_eq!(action, DesktopAction::None);
    assert!(snip_state(&state).expect("the tool is open").drag.is_some());
    let restored = restore_state(state);
    let snip = snip_state(&restored).expect("the tool itself crosses a reload");
    assert_eq!(snip.drag, None, "its half-made selection does not");
    assert_eq!(
        restored.appearance.held_desktop_frame,
        Some(HeldDesktopFrame {
            frame: snip.frame,
            presented: true,
        }),
        "the replacement generation retains the same Print-time pixels"
    );
}

#[test]
fn print_is_not_the_desktops_key_when_it_is_held_with_a_modifier() {
    // Held with a modifier, Print stays whatever the focused application
    // makes of it, and a released Print opens nothing a second time.
    for modifiers in [MOD_CTRL, MOD_ALT, MOD_SHIFT, MOD_SUPER] {
        let (state, action, consumed) = press_key(
            screen_state(Point { x: 12.0, y: 34.0 }, &two_screens()),
            modifiers,
            PRINT_EVDEV_CODE,
        );
        assert_eq!(
            action,
            DesktopAction::None,
            "Print with {modifiers:?} is not the desktop's key"
        );
        assert!(!consumed, "Print with {modifiers:?} belongs to the client");
        assert_eq!(snip_state(&state), None);
    }
    assert_eq!(
        print_key(Point { x: 12.0, y: 34.0 }, &two_screens(), MOD_NONE),
        DesktopAction::None,
    );
    let (state, released, consumed) = key_event(
        screen_state(Point { x: 12.0, y: 34.0 }, &two_screens()),
        key_press(PRINT_EVDEV_CODE).released(),
    );
    assert_eq!(released, DesktopAction::None);
    assert_eq!(snip_state(&state), None);
    assert!(
        !consumed,
        "letting a key go is never the desktop taking it from a client"
    );
}

fn launch_key(evdev_code: u32) -> (DesktopAction, bool) {
    let (_, action, consumed) = press_key(
        screen_state(Point { x: 960.0, y: 540.0 }, &[rect(0, 0, 1920, 1080)]),
        MOD_SUPER,
        evdev_code,
    );
    (action, consumed)
}

#[test]
fn audio_loss_is_immediate_actionable_excluded_from_capture_and_retained_in_completion() {
    let (mut state, action) = recording_with_audio(true, true);
    let capture = expect_start_capture_id(&action);
    let before = state.capture_scene.clone();
    let microphone = DesktopCaptureAudioLoss {
        source: DesktopCaptureAudioSource::Microphone,
        from_millis: 3_125,
    };
    let system = DesktopCaptureAudioLoss {
        source: DesktopCaptureAudioSource::System,
        from_millis: 9_750,
    };
    let (next, action) = pointer_event(
        state,
        DesktopEvent::DesktopCaptureAudioLost {
            capture,
            loss: microphone,
        },
    );
    state = next;
    assert_eq!(
        action,
        DesktopAction::None,
        "source failure keeps the recording running"
    );
    let generation = generation_state(&state);
    assert_eq!(
        generation.recording.as_ref().unwrap().audio_lost,
        vec![microphone]
    );
    assert_eq!(generation.media_warnings.len(), 1);
    assert!(generation.media_warnings[0]
        .lines
        .contains(&audio_loss_text(&microphone)));
    assert_ne!(
        state.scene, before,
        "the person sees the warning immediately"
    );
    assert_eq!(
        state.capture_scene, before,
        "the warning is omitted from the recording scene"
    );
    let (_, _, keep, stop) = media_warning_layout(&state).unwrap();
    state.pointer = pt(f64::from(keep.x + 2), f64::from(keep.y + 2));
    assert_eq!(
        media_warning_button(&mut state, PRIMARY_POINTER_BUTTON, true),
        Some(DesktopAction::None)
    );
    recording_audio_lost(&mut state, capture, system);
    assert_eq!(
        media_warning_layout(&state).unwrap().2,
        keep,
        "loss details never move a held control"
    );
    state.pointer = pt(f64::from(stop.x + 2), f64::from(stop.y + 2));
    assert_eq!(
        media_warning_button(&mut state, PRIMARY_POINTER_BUTTON, false),
        Some(DesktopAction::None),
        "a release over the other button cancels the press"
    );
    assert!(generation_state(&state).recording.is_some());
    assert!(!generation_state(&state).media_warnings.is_empty());
    assert!(
        !generation_state(&state)
            .recording
            .as_ref()
            .unwrap()
            .finalizing
    );
    state.pointer = center_of(keep);
    media_warning_button(&mut state, PRIMARY_POINTER_BUTTON, true);
    media_warning_button(&mut state, PRIMARY_POINTER_BUTTON, false);
    assert!(generation_state(&state).media_warnings.is_empty());
    recording_completion_file(generation_state(&state).recording.as_ref().unwrap(), 90);
    let action = finish_recording(
        &mut state,
        capture,
        90,
        DesktopCaptureOutcome::Completed,
        Vec::new(),
    );
    assert_eq!(action, DesktopAction::None);
    let action = complete_recording_metadata(&mut state);
    let job = expect_background_job(&action).job;
    assert_eq!(
        generation_state(&state)
            .recording_save
            .first()
            .unwrap()
            .audio_lost,
        vec![microphone, system]
    );
    finish_recording_job(&mut state, job, BackgroundJobOutcome::Completed);
    let generation = generation_state(&state);
    assert_eq!(
        generation.recording_notice.as_ref().unwrap().audio_lost,
        vec![microphone, system]
    );
    assert!(generation.media_warnings[0]
        .lines
        .contains(&audio_loss_text(&microphone)));
    assert!(generation.media_warnings[0]
        .lines
        .contains(&audio_loss_text(&system)));
}

#[test]
fn audio_warning_stop_is_explicit_and_a_replaced_warning_cannot_inherit_a_press() {
    let (mut state, action) = recording_with_audio(true, false);
    let capture = expect_start_capture_id(&action);
    recording_audio_lost(
        &mut state,
        capture + 1,
        DesktopCaptureAudioLoss {
            source: DesktopCaptureAudioSource::Microphone,
            from_millis: 0,
        },
    );
    assert!(
        generation_state(&state).media_warnings.is_empty(),
        "a stale report has no effect"
    );
    recording_audio_lost(
        &mut state,
        capture,
        DesktopCaptureAudioLoss {
            source: DesktopCaptureAudioSource::Microphone,
            from_millis: 125,
        },
    );
    let (_, _, keep, stop) = media_warning_layout(&state).unwrap();
    for (pressed_on, released_on) in [
        (center_of(stop), center_of(keep)),
        (center_of(stop), Point { x: -1.0, y: -1.0 }),
        (center_of(keep), Point { x: -1.0, y: -1.0 }),
    ] {
        state.pointer = pressed_on;
        media_warning_button(&mut state, PRIMARY_POINTER_BUTTON, true);
        state.pointer = released_on;
        assert_eq!(
            media_warning_button(&mut state, PRIMARY_POINTER_BUTTON, false),
            Some(DesktopAction::None)
        );
        let generation = generation_state(&state);
        assert!(!generation.media_warnings.is_empty());
        assert!(!generation.recording.as_ref().unwrap().finalizing);
        assert!(generation.media_warning_press.is_none());
    }
    state.pointer = pt(f64::from(stop.x + 2), f64::from(stop.y + 2));
    media_warning_button(&mut state, PRIMARY_POINTER_BUTTON, true);
    assert_eq!(
        media_warning_button(&mut state, PRIMARY_POINTER_BUTTON, false),
        Some(DesktopAction::StopDesktopCapture { capture })
    );
    update_generation_state(&mut state, |generation| {
        queue_media_warning(generation, 0, None, vec!["First".into()]);
        queue_media_warning(generation, 0, None, vec!["Second".into()]);
    });
    let (_, _, keep, _) = media_warning_layout(&state).unwrap();
    state.pointer = pt(f64::from(keep.x + 2), f64::from(keep.y + 2));
    media_warning_button(&mut state, PRIMARY_POINTER_BUTTON, true);
    update_generation_state(&mut state, |generation| {
        generation.media_warnings.remove(0);
    });
    media_warning_button(&mut state, PRIMARY_POINTER_BUTTON, false);
    assert_eq!(
        generation_state(&state).media_warnings[0].lines,
        vec!["Second"],
        "immutable warning identity prevents release on a replacement"
    );
}

#[test]
fn audio_warning_ignores_a_prearrival_press_and_keeps_controls_fixed() {
    let (mut state, action) = recording_with_audio(true, true);
    let capture = expect_start_capture_id(&action);
    assert!(media_warning_button(&mut state, PRIMARY_POINTER_BUTTON, true).is_none());
    recording_audio_lost(
        &mut state,
        capture,
        DesktopCaptureAudioLoss {
            source: DesktopCaptureAudioSource::Microphone,
            from_millis: 10,
        },
    );
    let (_, panel, keep, stop) = media_warning_layout(&state).unwrap();
    state.pointer = stable_target_point(stop);
    assert_eq!(
        media_warning_button(&mut state, PRIMARY_POINTER_BUTTON, false),
        Some(DesktopAction::None)
    );
    assert!(
        !generation_state(&state)
            .recording
            .as_ref()
            .unwrap()
            .finalizing
    );
    recording_audio_lost(
        &mut state,
        capture,
        DesktopCaptureAudioLoss {
            source: DesktopCaptureAudioSource::System,
            from_millis: 20,
        },
    );
    let (_, updated, updated_keep, updated_stop) = media_warning_layout(&state).unwrap();
    assert_eq!((updated, updated_keep, updated_stop), (panel, keep, stop));
    media_warning_button(&mut state, PRIMARY_POINTER_BUTTON, true);
    assert_eq!(
        media_warning_button(&mut state, PRIMARY_POINTER_BUTTON, false),
        Some(DesktopAction::StopDesktopCapture { capture })
    );
}

#[test]
fn recovery_counts_are_visible_and_unreadable_recordings_stay_named() {
    a_session_home_is_standing();
    let mut state = screen_state(Point { x: 10.0, y: 10.0 }, &two_screens());
    announce_recording_recovery(&mut state, 3, 2, 1);
    let generation = generation_state(&state);
    let lines = &generation.media_warnings.last().unwrap().lines;
    assert_eq!(lines[0], "Recovered 3 recordings; 2 unreadable.");
    assert!(lines.iter().any(|line| line.contains("until you discard")));
    assert!(lines.iter().any(|line| line.contains("1 recordings kept")));
}

#[test]
fn startup_recovery_counts_a_draft_and_sends_it_through_the_recording_saver() {
    a_session_home_is_standing();
    let _drafts = one_abandoned_draft();
    let directory = recording_draft_directory().expect("the session has a draft directory");
    fs::create_dir_all(&directory).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    let initial = screen_state(Point { x: 10.0, y: 10.0 }, &two_screens());
    let draft = recording_path(&initial).unwrap();
    seeddesk_atomic_file::write(
        &draft,
        b"recovered media described by its trusted inode-bound sidecar",
    )
    .unwrap();
    let inode = fs::metadata(&draft).unwrap();
    seeddesk_atomic_file::write(
        Path::new(&draft).with_extension("json"),
        serde_json::to_vec(&completed_sidecar(&inode, 1_250)).unwrap(),
    )
    .unwrap();
    supply_recording_recovery(seeddesk_core::recording_store::Recovery {
        drafts: vec![PathBuf::from(&draft)],
        unreadable: 2,
        kept: 0,
    });
    let (state, action) = pointer_event(
        initial,
        DesktopEvent::Clock {
            time: CLOCK_LAYOUT_SAMPLE,
        },
    );
    // The same clock may dispatch update checks too. Recovery contributes
    // exactly one saver job regardless of those independent actions.
    let saves = flatten_actions(action)
        .into_iter()
        .filter_map(|action| match action {
            DesktopAction::StartBackgroundJob {
                application_id,
                parameters,
                ..
            } if application_id == SAVER_APPLICATION_ID => Some(parameters),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        saves.len(),
        1,
        "startup recovery hands playable media to the existing saver exactly once"
    );
    let parameters = &saves[0];
    assert_eq!(
        parameters.get(MEDIA_INPUT_PARAMETER).map(Vec::as_slice),
        Some(draft.as_bytes())
    );
    let generation = generation_state(&state);
    assert_eq!(generation.recording_save.first().unwrap().draft, draft);
    assert_eq!(
        generation.media_warnings.last().unwrap().lines[0],
        "Recovered 1 recordings; 2 unreadable."
    );
    assert_eq!(
        poll_recording_recovery(&mut state.clone()),
        DesktopAction::None,
        "a second clock never starts another save while the first is running"
    );
    fs::remove_file(&draft).unwrap();
    fs::remove_file(Path::new(&draft).with_extension("json")).unwrap();
}

#[test]
fn a_retained_recording_names_the_finish_failure_and_the_recovery_folder() {
    let (state, action) = recording_state(pt(12.0, 34.0), &two_screens());
    let capture = expect_start_capture_id(&action);
    let (state, action) = recording_completed_event(
        state,
        capture_ended_event(
            capture,
            10,
            DesktopCaptureOutcome::Kept {
                reason: CaptureFinishFailure::Storage,
            },
        ),
    );
    assert_eq!(
        action,
        DesktopAction::None,
        "an unfinished recording stays for recovery rather than being saved as complete"
    );
    let generation = generation_state(&state);
    let warning = &generation.media_warnings.last().unwrap().lines[0];
    assert!(warning.starts_with("Recording kept, could not be finished."));
    assert!(warning.contains("not enough free space"));
    assert!(warning.contains("recordings/unfinished/"));
}

#[test]
fn a_recording_its_video_folder_refused_names_the_reason_and_the_folder() {
    use seeddesk_core::recording_store::{
        video_folder_problem_record, VideoFolderProblem, VideoFolderReason,
    };
    let (state, action) = recording_state(pt(12.0, 34.0), &two_screens());
    let capture = expect_start_capture_id(&action);
    let draft = generation_state(&state)
        .recording
        .as_ref()
        .unwrap()
        .path
        .clone();
    let record = video_folder_problem_record(Path::new(&draft));
    let problem = VideoFolderProblem::new(
        Path::new("/media/second-disk/Videos"),
        VideoFolderReason::BrokenLink,
    );
    fs::create_dir_all(record.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(&record, serde_json::to_vec(&problem).unwrap()).unwrap();
    let (state, action) = recording_completed_event(
        state,
        capture_ended_event(capture, 0, DesktopCaptureOutcome::Failed),
    );
    assert_eq!(action, DesktopAction::None);
    let generation = generation_state(&state);
    let warning = &generation.media_warnings.last().unwrap().lines[0];
    assert_eq!(
        warning,
        "Recording could not start. The video folder /media/second-disk/Videos, or a folder on the way to it, is a link to a place that does not exist."
    );
    assert!(!record.exists(), "the reason is read once");
}

#[test]
fn concurrent_recording_saves_answer_only_their_own_jobs() {
    for reverse in [false, true] {
        for first_ok in [false, true] {
            for second_ok in [false, true] {
                let mut state = finished_recording_state();
                let first = generation_state(&state).recording_save[0].clone();
                let draft = recording_path(&state).unwrap();
                let (second_job, _) =
                    save_recording_draft(&mut state, draft, "SeedDesk-second.mp4".to_owned(), None);
                let second = generation_state(&state).recording_save[1].clone();
                assert_eq!(second_job, Some(second.job));
                assert_ne!(first.job, second.job);
                assert_eq!(
                    migrate_state(state.clone()).generation_state.encode()["recording_save"]
                        .as_array()
                        .unwrap()
                        .len(),
                    2
                );
                assert_eq!(
                    poll_recording_recovery(&mut state),
                    DesktopAction::None,
                    "recovery cannot start a third save while the existing jobs own their drafts"
                );
                let mut completions = [(first.clone(), first_ok), (second.clone(), second_ok)];
                if reverse {
                    completions.reverse();
                }
                finish_recording_job(&mut state, u64::MAX, BackgroundJobOutcome::Completed);
                assert_eq!(generation_state(&state).recording_save.len(), 2);
                for (index, (save, ok)) in completions.into_iter().enumerate() {
                    finish_recording_job(
                        &mut state,
                        save.job,
                        if ok {
                            BackgroundJobOutcome::Completed
                        } else {
                            BackgroundJobOutcome::Failed
                        },
                    );
                    assert_eq!(generation_state(&state).recording_save.len(), 1 - index);
                    assert_eq!(recording_job_running(&state), index == 0);
                    assert_eq!(
                        generation_state(&state)
                            .recording_notice
                            .as_ref()
                            .unwrap()
                            .path,
                        ok.then_some(save.saved)
                    );
                    let before = owned_generation_state(&state);
                    finish_recording_job(&mut state, save.job, BackgroundJobOutcome::Completed);
                    assert_eq!(
                        serde_json::to_value(owned_generation_state(&state)).unwrap(),
                        serde_json::to_value(before).unwrap()
                    );
                }
                assert_eq!(
                    generation_state(&state).media_warnings.len(),
                    usize::from(!first_ok) + usize::from(!second_ok)
                );
            }
        }
    }
    // A saver answering does not retire the next live recording.
    let mut state = finished_recording_state();
    let save = generation_state(&state).recording_save[0].clone();
    let (live, _) = recording_state(Point { x: 12.0, y: 200.0 }, &two_screens());
    let recording = generation_state(&live).recording.clone();
    update_generation_state(&mut state, |generation| {
        generation.recording = recording.clone()
    });
    finish_recording_job(&mut state, save.job, BackgroundJobOutcome::Completed);
    assert_eq!(generation_state(&state).recording, recording);
}

#[test]
fn recording_save_state_reads_legacy_and_concurrent_forms_without_loss() {
    let state = finished_recording_state();
    let save = generation_state(&state).recording_save[0].clone();
    let mut value = state.generation_state.encode();
    for form in [
        serde_json::Value::Null,
        serde_json::to_value(&save).unwrap(),
        serde_json::json!([save.clone()]),
    ] {
        value["recording_save"] = form.clone();
        let decoded: GenerationState = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(decoded.recording_save.len(), usize::from(!form.is_null()));
        let written = serde_json::to_value(decoded).unwrap();
        assert_eq!(
            written["recording_save"],
            if form.is_null() {
                serde_json::Value::Null
            } else {
                serde_json::to_value(&save).unwrap()
            }
        );
    }
    value.as_object_mut().unwrap().remove("recording_save");
    assert!(serde_json::from_value::<GenerationState>(value)
        .unwrap()
        .recording_save
        .is_empty());
    for duplicate_job in [false, true] {
        let mut state = state.clone();
        let mut other = save.clone();
        if duplicate_job {
            other.draft = recording_path(&state).unwrap();
        } else {
            other.job += 1;
        }
        update_generation_state(&mut state, |generation| {
            generation.recording_save.push(other)
        });
        assert!(validate_private_state(&state).is_err());
    }
    let mut state = state;
    update_generation_state(&mut state, |generation| {
        generation.dependency_scan_job = Some(save.job)
    });
    assert!(validate_private_state(&state).is_err());
}

#[test]
fn finishing_a_new_recording_attaches_audio_loss_only_to_its_own_save() {
    let mut state = finished_recording_state();
    let first = generation_state(&state).recording_save[0].clone();
    let (live, _) = recording_with_audio(true, true);
    let recording = generation_state(&live).recording.clone().unwrap();
    update_generation_state(&mut state, |generation| {
        generation.recording = Some(recording.clone())
    });
    let loss = DesktopCaptureAudioLoss {
        source: DesktopCaptureAudioSource::Microphone,
        from_millis: 3125,
    };
    let frames = u64::from(recording.frames_per_second) * 8;
    recording_completion_file(&recording, frames);
    let action = finish_recording(
        &mut state,
        recording.capture,
        frames,
        DesktopCaptureOutcome::Completed,
        vec![loss],
    );
    assert_eq!(
        action,
        DesktopAction::None,
        "the saver starts once the completion metadata is read"
    );
    let job = expect_background_job(&complete_recording_metadata(&mut state)).job;
    let saves = &generation_state(&state).recording_save;
    assert_eq!(saves.len(), 2);
    assert_eq!(saves[0], first);
    assert_eq!(saves[1].job, job);
    assert_eq!(saves[1].audio_lost, [loss]);
}

#[test]
fn recording_worker_completions_keep_new_capture_and_closed_tool_ownership() {
    let (mut state, _) = recording_state(Point { x: 10.0, y: 10.0 }, &two_screens());
    let old = generation_state(&state).recording.clone().unwrap();
    recording_completion_file(&old, 30);
    let sender = hold_recording_metadata(&mut state, 30);
    assert_eq!(poll_recording_metadata(&mut state), DesktopAction::None);
    open_snip(&mut state);
    assert!(
        snip_state(&state).is_some(),
        "Print opens even while the filesystem reply is withheld"
    );
    close_snip(&mut state);
    let mut newer = old.clone();
    newer.capture += 1;
    newer.path.push_str("-new");
    update_generation_state(&mut state, |generation| {
        generation.recording = Some(newer.clone())
    });
    sender
        .send((old.capture, (completed_recording_metadata(&old.path), None)))
        .unwrap();
    let action = poll_recording_metadata(&mut state);
    assert!(matches!(action, DesktopAction::StartBackgroundJob { .. }));
    assert_eq!(
        generation_state(&state).recording.as_ref().unwrap().capture,
        newer.capture
    );
    assert!(snip_state(&state).is_none());
    assert_eq!(
        generation_state(&state)
            .recording_save
            .last()
            .unwrap()
            .draft,
        old.path
    );
    assert_eq!(poll_recording_metadata(&mut state), DesktopAction::None);
    update_generation_state(&mut state, |generation| {
        generation.recording = None;
        generation.recording_save.clear();
    });
    let recovery = hold_recording_recovery();
    open_snip(&mut state);
    close_snip(&mut state);
    assert_eq!(poll_recording_recovery(&mut state), DesktopAction::None);
    recovery
        .send(Err(anyhow::anyhow!("metadata denied")))
        .unwrap();
    assert_eq!(poll_recording_recovery(&mut state), DesktopAction::None);
    assert!(snip_state(&state).is_none());
    assert!(generation_state(&state)
        .media_warnings
        .iter()
        .any(|warning| warning
            .lines
            .iter()
            .any(|line| line.contains("recovery did not finish") && line.contains("kept"))));
    let recovery = hold_recording_recovery();
    drop(recovery);
    assert_eq!(poll_recording_recovery(&mut state), DesktopAction::None);
    assert!(generation_state(&state)
        .media_warnings
        .iter()
        .any(|warning| warning
            .lines
            .iter()
            .any(|line| line.contains("recovery did not finish"))));
    let warnings = generation_state(&state).media_warnings.len();
    assert_eq!(poll_recording_recovery(&mut state), DesktopAction::None);
    assert_eq!(generation_state(&state).media_warnings.len(), warnings);
}

#[test]
fn a_second_recording_completion_for_a_pending_capture_is_refused() {
    let (mut state, _) = recording_state(Point { x: 10.0, y: 10.0 }, &two_screens());
    let recording = generation_state(&state).recording.clone().unwrap();
    recording_completion_file(&recording, 30);
    assert_eq!(
        finish_recording(
            &mut state,
            recording.capture,
            30,
            DesktopCaptureOutcome::Completed,
            Vec::new()
        ),
        DesktopAction::None
    );
    assert!(generation_state(&state).recording_save.is_empty());
    assert_eq!(poll_recording_metadata(&mut state), DesktopAction::None);
    update_generation_state(&mut state, |generation| {
        generation.recording = Some(recording.clone())
    });
    assert_eq!(
        finish_recording(
            &mut state,
            recording.capture,
            30,
            DesktopCaptureOutcome::Completed,
            Vec::new()
        ),
        DesktopAction::None
    );
    assert!(
        generation_state(&state).recording_notice.is_some(),
        "the repeated pending capture takes the refused completion path"
    );
    assert!(generation_state(&state).recording_save.is_empty());
    assert!(matches!(
        complete_recording_metadata(&mut state),
        DesktopAction::StartBackgroundJob { .. }
    ));
    assert_eq!(generation_state(&state).recording_save.len(), 1);
    assert_eq!(complete_recording_metadata(&mut state), DesktopAction::None);
}

#[test]
fn capture_reconciliation_preserves_healthy_consent_and_stops_only_lost_controls() {
    for reload in [false, true] {
        let mut stopping = active_portal_capture_state();
        reset_capture_reconciliation(&mut stopping);
        let capture = stopping.captures[0].capture;
        assert_eq!(
            stop_portal_capture(&mut stopping, capture),
            DesktopAction::StopDesktopCapture { capture }
        );
        assert!(generation_state(&stopping).portal_sessions.is_empty());
        assert!(generation_state(&stopping)
            .stopping_portal_captures
            .contains(&capture));
        if reload {
            stopping = migrate_state(stopping);
        }
        // The writer's completion may follow this Clock. Repeating the exact
        // Stop is harmless; deliberate revocation did not lose its controls.
        assert_eq!(
            reconcile_capture_ownership(&mut stopping),
            DesktopAction::StopDesktopCapture { capture }
        );
        assert_eq!(
            reconcile_capture_ownership(&mut stopping),
            DesktopAction::None
        );
        assert!(generation_state(&stopping).media_warnings.is_empty());
        assert!(generation_state(&stopping).portal_sessions.is_empty());
        stopping.captures.clear();
        if !reload {
            assert_eq!(
                reconcile_capture_ownership(&mut stopping),
                DesktopAction::None,
                "canonical removal can precede its completion event"
            );
        }
        assert_eq!(
            portal_capture_ended(&mut stopping, capture),
            DesktopAction::None
        );
        assert!(generation_state(&stopping)
            .stopping_portal_captures
            .is_empty());
        assert_eq!(
            reconcile_capture_ownership(&mut stopping),
            DesktopAction::None
        );
        assert!(generation_state(&stopping).media_warnings.is_empty());
    }
    let mut state = active_portal_capture_state();
    reset_capture_reconciliation(&mut state);
    assert_eq!(reconcile_capture_ownership(&mut state), DesktopAction::None);
    let approved = state.captures[0].clone();
    update_generation_state(&mut state, |generation| {
        let session = &mut generation.portal_sessions[0];
        session.capture = None;
        generation.portal_pending.push(PortalPending {
            broker_request: 81,
            request_handle: String::new(),
            application_id: session.application_id.clone(),
            application_instance: session.application_instance,
            kind: PortalPendingKind::BeginStream {
                session_handle: session.handle.clone(),
                capture: approved.capture,
            },
        });
    });
    assert_eq!(
        reconcile_capture_ownership(&mut state),
        DesktopAction::None,
        "an exact migrated BeginStream still owns a broker stream whose Started event is queued"
    );
    update_generation_state(&mut state, |generation| {
        generation.portal_sessions[0].capture = Some(approved.capture);
        generation.portal_pending.clear();
    });
    let mut orphan = approved.clone();
    orphan.capture = 192;
    orphan.application_instance = None;
    state.captures.push(orphan);
    assert_eq!(
        reconcile_capture_ownership(&mut state),
        DesktopAction::StopDesktopCapture { capture: 192 }
    );
    assert_eq!(
        reconcile_capture_ownership(&mut state),
        DesktopAction::None,
        "pending Stops are not reissued each Clock"
    );
    assert_eq!(
        generation_state(&state).portal_sessions[0].capture,
        Some(approved.capture)
    );
    // This is the failed-worker restore branch: canonical streams survive,
    // while private consent and controls were lost. They are never recreated.
    state.generation_state = PrivateState::default();
    reset_capture_reconciliation(&mut state);
    let action = reconcile_capture_ownership(&mut state);
    assert_eq!(
        action,
        desktop_actions([
            DesktopAction::StopDesktopCapture {
                capture: approved.capture
            },
            DesktopAction::StopDesktopCapture { capture: 192 },
        ])
    );
    assert!(generation_state(&state).portal_sessions.is_empty());
    assert!(generation_state(&state).recording.is_none());
    assert!(generation_state(&state).next_capture > 192);
    assert_eq!(reconcile_capture_ownership(&mut state), DesktopAction::None);
    finish_recording(
        &mut state,
        192,
        4,
        DesktopCaptureOutcome::Completed,
        Vec::new(),
    );
    assert!(generation_state(&state).recording.is_none());
    assert!(generation_state(&state)
        .media_warnings
        .iter()
        .flat_map(|warning| &warning.lines)
        .any(|line| line.contains("draft is being checked")));
}

#[test]
fn capture_reconciliation_rejects_a_changed_owner_without_stopping_another_share() {
    let mut state = active_portal_capture_state();
    let original = generation_state(&state).portal_sessions[0].clone();
    state.captures[0].application_instance =
        Some(DesktopApplicationInstance::Launch { serial: 999 });
    reset_capture_reconciliation(&mut state);
    assert_eq!(
        reconcile_capture_ownership(&mut state),
        DesktopAction::StopDesktopCapture {
            capture: state.captures[0].capture
        }
    );
    assert_eq!(
        generation_state(&state).portal_sessions[0],
        original,
        "a foreign live resource cannot rewrite the original approval"
    );
}

#[test]
fn restore_and_clock_reconcile_only_captures_whose_controls_were_lost() {
    fn stopped(action: DesktopAction) -> Vec<u64> {
        match action {
            DesktopAction::StopDesktopCapture { capture } => vec![capture],
            DesktopAction::Batch { actions } => actions.into_iter().flat_map(stopped).collect(),
            _ => Vec::new(),
        }
    }

    for controls_survive in [true, false] {
        let mut initial = active_portal_capture_state();
        let capture = initial.captures[0].capture;
        if !controls_survive {
            initial.generation_state = PrivateState::default();
        }
        let state = restore_state(initial);
        let (state, action) = pointer_event(
            state,
            DesktopEvent::Clock {
                time: CLOCK_LAYOUT_SAMPLE,
            },
        );
        assert_eq!(
            stopped(action),
            if controls_survive {
                vec![]
            } else {
                vec![capture]
            },
            "the first Clock keeps exact healthy approval and stops only lost controls"
        );
        if !controls_survive {
            assert!(generation_state(&state).portal_sessions.is_empty());
            assert!(generation_state(&state).next_capture > capture);
        }
        let (_, action) = pointer_event(
            state,
            DesktopEvent::Clock {
                time: CLOCK_LAYOUT_SAMPLE,
            },
        );
        assert!(
            stopped(action).is_empty(),
            "an admitted Stop is not repeated"
        );
    }
}

fn camera_snapshot(coverage: crate::camera::CameraCoverage) -> crate::camera::CameraSnapshot {
    crate::camera::CameraSnapshot {
        coverage,
        ..crate::camera::CameraSnapshot::default()
    }
}

fn camera_unavailable(reason: &str) -> crate::camera::CameraSnapshot {
    camera_snapshot(crate::camera::CameraCoverage::Unavailable {
        reason: reason.to_owned(),
    })
}

fn one_running_camera() -> crate::camera::CameraSnapshot {
    use crate::camera::{
        CameraCoverage, CameraNodeIdentity, CameraOwner, CameraServer, CameraSnapshot,
        RunningCameraNode,
    };
    CameraSnapshot {
        coverage: CameraCoverage::Observed,
        server: Some(CameraServer {
            connection: 1,
            cookie: 42,
        }),
        running: vec![RunningCameraNode {
            identity: CameraNodeIdentity {
                connection: 1,
                global_id: 1,
                incarnation: 1,
                object_serial: Some(1),
            },
            owner: CameraOwner {
                application_name: Some("Camera app".to_owned()),
                ..CameraOwner::default()
            },
            device_id: None,
            name: Some("Camera stream".to_owned()),
            description: None,
        }],
        ..CameraSnapshot::default()
    }
}

#[test]
fn camera_awareness_consumes_fresh_graph_facts_without_restoring_old_owners() {
    use crate::camera::{
        CameraCoverage, CameraNodeIdentity, CameraOwner, CameraServer, CameraSnapshot,
        RunningCameraNode,
    };
    let fixture = crate::camera::stand_in(CameraSnapshot::default());
    reset_camera_awareness();
    assert_eq!(camera_awareness().status, CameraAwarenessStatus::Unknown);
    assert!(
        !refresh_camera_awareness(),
        "the same pending snapshot does not redraw"
    );
    let running = RunningCameraNode {
        identity: CameraNodeIdentity {
            connection: 1,
            global_id: 20,
            incarnation: 1,
            object_serial: Some(91),
        },
        owner: CameraOwner {
            application_name: Some("server-supplied owner".to_owned()),
            ..CameraOwner::default()
        },
        device_id: None,
        name: Some("camera node".to_owned()),
        description: None,
    };
    fixture.publish(CameraSnapshot {
        coverage: CameraCoverage::Syncing,
        server: Some(CameraServer {
            connection: 1,
            cookie: 42,
        }),
        running: vec![running.clone()],
        unreadable_nodes: 1,
        recent: false,
        microphones: crate::camera::MicrophoneUse::default(),
    });
    assert!(refresh_camera_awareness());
    let discovering = camera_awareness();
    assert_eq!(discovering.status, CameraAwarenessStatus::Discovering);
    assert!(!discovering.can_retry);
    assert_eq!(
        discovering.snapshot.running,
        vec![running.clone()],
        "known running nodes survive an incomplete sync with explicit coverage"
    );
    fixture.publish(CameraSnapshot {
        coverage: CameraCoverage::Observed,
        server: discovering.snapshot.server,
        running: vec![running],
        unreadable_nodes: 1,
        recent: false,
        microphones: crate::camera::MicrophoneUse::default(),
    });
    assert!(refresh_camera_awareness());
    assert_eq!(
        camera_awareness().status,
        CameraAwarenessStatus::Observed {
            running_nodes: 1,
            unreadable_nodes: 1
        }
    );
    assert!(!refresh_camera_awareness());
    fixture.publish(camera_unavailable("server disconnected"));
    assert!(refresh_camera_awareness());
    assert!(
        camera_awareness().snapshot.running.is_empty(),
        "disconnection retires old owner attribution"
    );
    assert!(camera_awareness().can_retry);
    assert_eq!(retry_camera_observation(), DesktopAction::None);
    assert!(
        matches!(
            camera_awareness().status,
            CameraAwarenessStatus::Unavailable { .. }
        ),
        "requesting a retry does not manufacture a successful observation"
    );
    fixture.publish(CameraSnapshot::default());
    reset_camera_awareness();
    assert_eq!(camera_awareness().status, CameraAwarenessStatus::Unknown);
    assert!(camera_awareness().snapshot.running.is_empty());
    drop(fixture);
    reset_camera_awareness();
    assert!(
        !camera_awareness().can_retry,
        "a missing observation worker cannot receive a retry"
    );
}

#[test]
fn camera_idle_states_leave_the_desktop_and_capture_alone() {
    use crate::camera::{CameraCoverage, CameraServer, CameraSnapshot};

    reset_camera_awareness_view();
    crate::open_devices::stand_in_cameras(crate::open_devices::OpenCameras::default());
    let fixture = crate::camera::stand_in(CameraSnapshot::default());
    reset_camera_awareness();
    let mut state = desk_state();
    state.inlays.push(DesktopInlay {
        id: 42,
        role: TRAY_ICON_ROLE.to_owned(),
        mapped: true,
        placement: None,
    });
    refresh_scene(&mut state);
    let slot = state.inlays[0]
        .placement
        .expect("the mapped native icon has an actual bar slot");
    let center = pt(
        f64::from(slot.x) + f64::from(slot.width) / 2.0,
        f64::from(slot.y) + f64::from(slot.height) / 2.0,
    );
    assert_eq!(state.appearance.scene_plane, ScenePlane::Chrome);
    assert_eq!(state.capture_scene_plane, ScenePlane::Chrome);
    assert!(
        state
            .capture_scene
            .iter()
            .any(|element| { element.rectangle.contains(center) && element.rgba[3] == 255 }),
        "ordinary capture keeps an opaque bar backing beneath native alpha"
    );
    let capture = |state: &DesktopState| {
        let gpu = &state.appearance.gpu_scene;
        (
            state.capture_scene.clone(),
            state.capture_scene_rasters.clone(),
            gpu.capture.clone(),
            gpu.capture_boxes.clone(),
            gpu.capture_backdrops.clone(),
            gpu.capture_presentations.clone(),
        )
    };
    let before = capture(&state);

    for snapshot in [
        camera_snapshot(CameraCoverage::Syncing),
        CameraSnapshot {
            server: Some(CameraServer {
                connection: 1,
                cookie: 7,
            }),
            ..camera_snapshot(CameraCoverage::Syncing)
        },
        camera_snapshot(CameraCoverage::Observed),
        CameraSnapshot {
            unreadable_nodes: 1,
            ..camera_snapshot(CameraCoverage::Observed)
        },
        camera_unavailable("fixture camera metadata is unavailable"),
        CameraSnapshot::default(),
    ] {
        fixture.publish(snapshot);
        assert!(refresh_camera_awareness());
        refresh_scene(&mut state);
        assert_eq!(
            camera_awareness_layout(&state),
            CameraAwarenessLayout::default()
        );
        assert_eq!(state.inlays[0].placement, Some(slot));
        assert!(state.inlays[0].mapped);
        assert_eq!(state.appearance.scene_plane, ScenePlane::Chrome);
        assert_eq!(state.capture_scene_plane, ScenePlane::Chrome);
        assert_eq!(
            capture(&state),
            before,
            "an idle camera state adds no warning or capture art"
        );
        assert!(
            state
                .scene
                .iter()
                .any(|element| { element.rectangle.contains(center) && element.rgba[3] == 255 }),
            "scanout keeps the same ordinary bar backing as capture"
        );
    }

    drop(fixture);
    reset_camera_awareness();
    reset_camera_awareness_view();
}

#[test]
fn camera_details_are_keyboard_reachable_complete_and_captured() {
    use crate::camera::{
        CameraCoverage, CameraNodeIdentity, CameraOwner, CameraServer, CameraSnapshot,
        RunningCameraNode,
    };
    reset_camera_awareness_view();
    let fixture = crate::camera::stand_in(CameraSnapshot {
        coverage: CameraCoverage::Observed,
        server: Some(CameraServer {
            connection: 1,
            cookie: 42,
        }),
        running: (0..17)
            .map(|index| RunningCameraNode {
                identity: CameraNodeIdentity {
                    connection: 1,
                    global_id: index,
                    incarnation: 1,
                    object_serial: Some(u64::from(index)),
                },
                owner: CameraOwner {
                    application_name: Some(format!("camera owner {index}")),
                    ..CameraOwner::default()
                },
                device_id: None,
                name: Some(format!("stream {index}")),
                description: None,
            })
            .collect(),
        unreadable_nodes: 1,
        recent: false,
        microphones: crate::camera::MicrophoneUse::default(),
    });
    reset_camera_awareness();
    let mut state = desk_state();
    // Mirrored displays share their source's logical scene and control.
    let source = state.outputs[0];
    state.outputs.push(source);
    let mut mirror = state.displays[0].clone();
    mirror.name = "mirror".to_owned();
    mirror.mirror_of = Some(state.displays[0].name.clone());
    state.displays.push(mirror);
    refresh_scene(&mut state);
    let layout = camera_awareness_layout(&state);
    assert_eq!(layout.indicators.len(), 1);
    assert_eq!(layout.indicators[0].label, "Camera in use");
    if std::env::var_os("SEEDDESK_APP_FRAME_DIR").is_some() {
        style_gallery::keep_scene(&state, "camera-awareness-indicator");
    }
    let capture_before = (
        state.capture_scene.clone(),
        state.capture_scene_rasters.clone(),
    );
    let (state, _, consumed) = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE);
    assert!(consumed);
    let state = walk_to(state, |node| node.label == "Camera details");
    let (mut state, action, consumed) = ring_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(action, DesktopAction::None);
    assert!(camera_awareness_layout(&state).panel.is_some());
    let mut names = BTreeSet::new();
    loop {
        let panel = camera_awareness_layout(&state).panel.unwrap();
        if std::env::var_os("SEEDDESK_APP_FRAME_DIR").is_some() {
            style_gallery::keep_scene(&state, &format!("camera-awareness-page-{}", panel.first));
        }
        let read = heard(&state);
        assert!(
            read.iter()
                .any(|node| node.name.contains("Names are what each program")),
            "coverage caveat is readable: {read:#?}"
        );
        for row in &panel.rows {
            assert!(
                read.iter()
                    .any(|node| node.name == format!("{}: {}", row.title, row.detail)),
                "every displayed owner is readable: {read:#?}"
            );
            names.insert(row.title.clone());
        }
        if panel.first + panel.page_size >= panel.total {
            break;
        }
        state = walk_to(state, |node| node.label == "Next");
        state = ring_key(state, MOD_NONE, RETURN_EVDEV_CODE).0;
    }
    assert_eq!(names.len(), 17, "paging reaches every observed stream");
    assert_ne!(
        (
            state.capture_scene.clone(),
            state.capture_scene_rasters.clone()
        ),
        capture_before,
        "camera details are ordinary captured desktop content"
    );
    let labels = |rasters: &[RasterSceneElement]| {
        rasters
            .iter()
            .map(|label| (label.rectangle, label.image.clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(labels(&state.scene_rasters), labels(&state.capture_scene_rasters), "capture includes the same cached camera pixels and positions; focus art can change insertion indices");
    state = walk_to(state, |node| node.label == "Close");
    state = ring_key(state, MOD_NONE, RETURN_EVDEV_CODE).0;
    assert!(camera_awareness_layout(&state).panel.is_none());
    update_generation_state(&mut state, |generation| {
        generation.lock = Some(Lock::default())
    });
    refresh_scene(&mut state);
    let locked_layout = camera_awareness_layout(&state);
    assert_eq!(locked_layout.indicators.len(), 1);
    assert_eq!(locked_layout.indicators[0].label, "Camera in use");
    assert_eq!(locked_layout.indicators[0].details.width, 0);
    assert!(locked_layout.panel.is_none());
    assert!(!heard(&state)
        .iter()
        .any(|node| node.name.contains("camera owner")));
    reset_camera_awareness_view();
    drop(fixture);
    reset_camera_awareness();
}

#[test]
fn camera_activity_keeps_settings_controls_exposed_and_failure_details_complete() {
    use seeddesk_core::widget_inspection::validate_widget_inspection;
    reset_camera_awareness_view();
    let reason = "the media server socket is not available";
    let fixture = crate::camera::stand_in(one_running_camera());
    reset_camera_awareness();
    let mut state = desk_state();
    state.outputs = vec![rect(0, 0, 1280, 800), rect(1280, 0, 1280, 800)];
    rehome_displays(&mut state);
    refresh_scene(&mut state);
    let original = camera_awareness_layout(&state).indicators;
    assert_eq!(original.len(), 2);
    assert!(original.iter().all(|row| row.label == "Camera in use"));
    let mut settings = open_settings_panel(state.clone());
    refresh_scene(&mut settings);
    let layout = settings_layout(shell_outputs(&settings)[0]).unwrap();
    assert!(
        overlaps(original[0].rectangle, layout.apply),
        "exercise the real former Apply occlusion"
    );
    let moved = camera_awareness_layout(&settings).indicators;
    assert!(!overlaps(moved[0].rectangle, layout.panel));
    assert_eq!(
        moved[1], original[1],
        "another output keeps its own indicator"
    );
    settings.pointer = pt(
        f64::from(layout.apply.x + layout.apply.width / 2),
        f64::from(layout.apply.y + layout.apply.height / 2),
    );
    let inspected = shell_widget_inspection(&settings).unwrap();
    validate_widget_inspection(&inspected).unwrap();
    assert_eq!(inspected.nodes.last().unwrap().label, "Apply");
    let (settings, action) = press_in(settings, layout.apply);
    assert!(matches!(action, DesktopAction::ConfigureDisplays { .. }));
    assert!(settings_state(&settings).is_none());
    assert!(
        camera_awareness_layout(&settings).panel.is_none(),
        "Apply does not open Camera details"
    );

    for calendar in [false, true] {
        let mut time = state.clone();
        open_time_settings(&mut time, 0, calendar);
        refresh_scene(&mut time);
        let (_, panel, rows) = time_settings_layout(&time).unwrap();
        assert!(
            overlaps(original[0].rectangle, *rows.last().unwrap()),
            "exercise the real former time Close occlusion"
        );
        assert!(!overlaps(
            camera_awareness_layout(&time).indicators[0].rectangle,
            panel
        ));
        let close = *rows.last().unwrap();
        time.pointer = pt(
            f64::from(close.x + close.width / 2),
            f64::from(close.y + close.height / 2),
        );
        let inspected = shell_widget_inspection(&time).unwrap();
        validate_widget_inspection(&inspected).unwrap();
        assert_eq!(inspected.nodes.last().unwrap().label, "Close");
        let (time, action) = press_in(time, close);
        assert_eq!(action, DesktopAction::None);
        assert!(time_settings_layout(&time).is_none());
        assert!(camera_awareness_layout(&time).panel.is_none());
    }

    // An observation failure updates the details already open, without raising
    // another permanent plate or hiding the diagnostic from a screenshot.
    state = press_in(state, original[0].details).0;
    fixture.publish(camera_unavailable(reason));
    assert!(refresh_camera_awareness());
    refresh_scene(&mut state);
    let panel = camera_awareness_layout(&state).panel.unwrap();
    state.pointer = pt(f64::from(panel.text_x + 1), f64::from(panel.coverage_y + 1));
    let inspected = shell_widget_inspection(&state).unwrap();
    validate_widget_inspection(&inspected).unwrap();
    let text = inspected
        .nodes
        .iter()
        .filter(|node| node.role == "label")
        .map(|node| node.label.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(text, format!("Camera use cannot be checked: {reason} Cameras used through the media server are listed here by name. A program that opens a camera itself is shown only as 'A camera is open'. Names are what each program told the server about itself."));
    assert!(camera_awareness_layout(&state).indicators.is_empty());
    assert_eq!(state.scene_rasters, state.capture_scene_rasters);
    assert!(matches!(
        camera_awareness().status,
        CameraAwarenessStatus::Unavailable { .. }
    ));
    reset_camera_awareness_view();
    drop(fixture);
    reset_camera_awareness();
}

#[test]
fn camera_start_without_running_nodes_shows_plate_for_three_seconds_in_every_coverage() {
    use crate::camera::{CameraCoverage, CameraServer, CameraSnapshot, RECENT_START};

    seeddesk_test_seal::seal_test!();
    let clock_dir = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(clock_dir.path());
    reset_camera_awareness_view();
    let fixture = crate::camera::stand_in(CameraSnapshot::default());
    reset_camera_awareness();
    let mut state = desk_state();
    refresh_scene(&mut state);
    let capture = |state: &DesktopState| {
        (
            state.capture_scene.clone(),
            state.capture_scene_rasters.clone(),
        )
    };
    let idle_capture = capture(&state);

    let coverages = [
        CameraSnapshot::default(),
        camera_snapshot(CameraCoverage::Syncing),
        CameraSnapshot {
            server: Some(CameraServer {
                connection: 1,
                cookie: 11,
            }),
            ..camera_snapshot(CameraCoverage::Syncing)
        },
        CameraSnapshot {
            server: Some(CameraServer {
                connection: 1,
                cookie: 11,
            }),
            ..camera_snapshot(CameraCoverage::Observed)
        },
        camera_unavailable("server disconnected"),
    ];

    for snapshot in coverages {
        fixture.publish_started(snapshot, true, crate::camera::MicrophoneStarts::default());
        assert!(refresh_camera_awareness());
        refresh_scene(&mut state);
        let layout = camera_awareness_layout(&state);
        assert_eq!(layout.indicators.len(), 1);
        assert_eq!(layout.indicators[0].label, "Camera in use");
        assert!(layout.indicators[0].live);
        assert_eq!(state.appearance.scene_plane, ScenePlane::Modal);
        assert_eq!(state.capture_scene_plane, ScenePlane::Modal);
        assert_ne!(capture(&state), idle_capture);

        clock.advance(RECENT_START - Duration::from_micros(1));
        assert!(!refresh_camera_awareness());
        refresh_scene(&mut state);
        assert_eq!(camera_awareness_layout(&state).indicators.len(), 1);

        clock.advance(Duration::from_micros(1));
        assert!(refresh_camera_awareness());
        refresh_scene(&mut state);
        assert!(camera_awareness_layout(&state).indicators.is_empty());
        assert_eq!(state.appearance.scene_plane, ScenePlane::Chrome);
        assert_eq!(state.capture_scene_plane, ScenePlane::Chrome);
        assert_eq!(capture(&state), idle_capture);
    }

    drop(fixture);
    reset_camera_awareness();
    reset_camera_awareness_view();
}

#[test]
fn camera_node_and_stream_running_together_show_one_plain_camera_in_use_plate() {
    use crate::camera::{
        CameraCoverage, CameraNodeIdentity, CameraOwner, CameraServer, CameraSnapshot,
        RunningCameraNode,
    };

    reset_camera_awareness_view();
    let fixture = crate::camera::stand_in(CameraSnapshot {
        coverage: CameraCoverage::Observed,
        server: Some(CameraServer {
            connection: 1,
            cookie: 19,
        }),
        running: vec![
            RunningCameraNode {
                identity: CameraNodeIdentity {
                    connection: 1,
                    global_id: 10,
                    incarnation: 1,
                    object_serial: Some(100),
                },
                owner: CameraOwner::default(),
                device_id: Some(3),
                name: Some("v4l2_input.pci-camera".to_owned()),
                description: Some("Integrated Camera".to_owned()),
            },
            RunningCameraNode {
                identity: CameraNodeIdentity {
                    connection: 1,
                    global_id: 11,
                    incarnation: 2,
                    object_serial: Some(101),
                },
                owner: CameraOwner {
                    application_name: Some("Video Call".to_owned()),
                    ..CameraOwner::default()
                },
                device_id: None,
                name: Some("camera-stream".to_owned()),
                description: None,
            },
        ],
        unreadable_nodes: 0,
        recent: false,
        microphones: crate::camera::MicrophoneUse::default(),
    });
    reset_camera_awareness();
    let mut state = desk_state();
    refresh_scene(&mut state);
    let layout = camera_awareness_layout(&state);
    assert_eq!(layout.indicators.len(), 1);
    assert_eq!(layout.indicators[0].label, "Camera in use");
    assert!(layout.indicators[0].live);
    drop(fixture);
    reset_camera_awareness();
    reset_camera_awareness_view();
}

#[test]
fn uncovered_camera_with_remote_claim_shows_amber_plate_and_opens_check_again_panel() {
    use crate::camera::{CameraCoverage, CameraServer, CameraSnapshot};
    use seeddesk_portal_policy::camera_policy::fixture as policy_fixture;

    reset_camera_awareness_view();
    let fixture = crate::camera::stand_in(camera_unavailable(
        "The media server is not running. SeedDesk keeps trying; Check again tries now.",
    ));
    reset_camera_awareness();
    let mut state = desk_state();
    state.power.session_active = true;
    state.outputs = vec![rect(0, 0, 1280, 800), rect(1280, 0, 1280, 800)];
    rehome_displays(&mut state);
    let caller = policy_fixture::owner(1);
    state
        .service_sockets
        .push(seeddesk_core::desktop_protocol::DesktopServiceSocketLease {
            id: 500,
            request: 100,
            application_instance: caller.instance,
        });
    update_generation_state(&mut state, |generation| {
        let mut policy = policy_fixture::ready();
        let mut prefs = seeddesk_core::camera_portal::CameraPreferences::default();
        policy_fixture::allow(&mut policy, &mut prefs, caller.clone());
        let ticket = policy.authorize_open(50, &prefs, &caller).unwrap();
        policy.commit_remote(&prefs, &caller, ticket, 100).unwrap();
        policy.adopted(100, caller.instance, Some(500));
        generation.camera = policy;
    });

    refresh_scene(&mut state);
    let layout = camera_awareness_layout(&state);
    assert_eq!(layout.indicators.len(), 2);
    assert!(layout
        .indicators
        .iter()
        .all(|row| row.label == "Camera use cannot be checked" && !row.live));
    assert_eq!(state.appearance.scene_plane, ScenePlane::Modal);
    assert_eq!(state.capture_scene_plane, ScenePlane::Modal);
    let amber = {
        let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
        shell_rgba(|palette| palette.status.warning)
    };
    for row in &layout.indicators {
        let dot = pt(
            f64::from(row.rectangle.x + 10),
            f64::from(row.rectangle.y + row.rectangle.height / 2),
        );
        assert!(
            state
                .scene
                .iter()
                .any(|solid| solid.rectangle.contains(dot) && solid.rgba == amber),
            "amber indicator must be drawn on every display"
        );
        assert!(
            state
                .capture_scene
                .iter()
                .any(|solid| solid.rectangle.contains(dot) && solid.rgba == amber),
            "amber indicator must appear in capture on every display"
        );
    }

    let (mut state, action) = press_in(state, layout.indicators[0].details);
    assert_eq!(action, DesktopAction::None);
    refresh_scene(&mut state);
    let panel = camera_awareness_layout(&state)
        .panel
        .expect("pressing amber plate opens camera details panel");
    assert!(panel.can_retry);
    assert!(panel.rows.is_empty());
    state.pointer = pt(
        f64::from(panel.check_again.x + panel.check_again.width / 2),
        f64::from(panel.check_again.y + panel.check_again.height / 2),
    );
    let inspected = shell_widget_inspection(&state).unwrap();
    assert_eq!(inspected.nodes.last().unwrap().label, "Check again");
    assert!(inspected.nodes.last().unwrap().interactive);

    // Syncing with a known server is covered, so it hides the amber plate even
    // while the portal claim remains live.
    reset_camera_awareness_view();
    fixture.publish(CameraSnapshot {
        coverage: CameraCoverage::Syncing,
        server: Some(CameraServer {
            connection: 1,
            cookie: 42,
        }),
        ..CameraSnapshot::default()
    });
    assert!(refresh_camera_awareness());
    refresh_scene(&mut state);
    assert!(camera_awareness_layout(&state).indicators.is_empty());
    assert_eq!(state.appearance.scene_plane, ScenePlane::Chrome);
    assert_eq!(state.capture_scene_plane, ScenePlane::Chrome);

    drop(fixture);
    reset_camera_awareness();
    reset_camera_awareness_view();
}

#[test]
fn kernel_open_camera_draws_amber_plate_holds_opening_and_explains_in_panel() {
    use crate::camera::CameraSnapshot;
    use crate::open_devices::OpenCameras;

    struct Cleanup;
    impl Drop for Cleanup {
        fn drop(&mut self) {
            crate::open_devices::stand_in_cameras(OpenCameras::default());
            reset_camera_awareness();
            reset_camera_awareness_view();
        }
    }

    let _cleanup = Cleanup;
    reset_camera_awareness_view();
    let fixture = crate::camera::stand_in(CameraSnapshot::default());
    crate::open_devices::stand_in_cameras(OpenCameras::default());
    reset_camera_awareness();

    let mut state = desk_state();
    state.outputs = vec![rect(0, 0, 1280, 800), rect(1280, 0, 1280, 800)];
    rehome_displays(&mut state);
    let amber = {
        let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
        shell_rgba(|palette| palette.status.warning)
    };
    let inspect_header = |state: &mut DesktopState| -> String {
        let panel = camera_awareness_layout(state)
            .panel
            .expect("camera panel is open");
        state.pointer = pt(f64::from(panel.text_x + 1), f64::from(panel.coverage_y + 1));
        let inspected = shell_widget_inspection(state).unwrap();
        validate_widget_inspection(&inspected).unwrap();
        inspected
            .nodes
            .iter()
            .filter(|node| node.role == "label")
            .map(|node| node.label.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    };

    crate::open_devices::stand_in_cameras(OpenCameras {
        open: true,
        opened: false,
        unchecked: false,
    });
    assert!(refresh_camera_awareness());
    refresh_scene(&mut state);
    let layout = camera_awareness_layout(&state);
    assert_eq!(layout.indicators.len(), 2);
    assert!(layout
        .indicators
        .iter()
        .all(|row| row.label == "A camera is open" && !row.live));
    assert_eq!(state.appearance.scene_plane, ScenePlane::Modal);
    assert_eq!(state.capture_scene_plane, ScenePlane::Modal);
    for row in &layout.indicators {
        let dot = pt(
            f64::from(row.rectangle.x + 10),
            f64::from(row.rectangle.y + row.rectangle.height / 2),
        );
        assert!(state
            .scene
            .iter()
            .any(|solid| solid.rectangle.contains(dot) && solid.rgba == amber));
        assert!(state
            .capture_scene
            .iter()
            .any(|solid| solid.rectangle.contains(dot) && solid.rgba == amber));
    }
    let (mut state, action) = press_in(state, layout.indicators[0].details);
    assert_eq!(action, DesktopAction::None);
    refresh_scene(&mut state);
    let text = inspect_header(&mut state);
    assert!(
        text.contains(
            "A camera is open, but the media server lists no use of it. SeedDesk cannot tell which program opened it."
        ),
        "{text}"
    );
    reset_camera_awareness_view();

    fixture.publish(one_running_camera());
    assert!(refresh_camera_awareness());
    refresh_scene(&mut state);
    let layout = camera_awareness_layout(&state);
    assert_eq!(layout.indicators.len(), 2);
    assert!(layout
        .indicators
        .iter()
        .all(|row| row.label == "Camera in use" && row.live));
    let (mut state, _) = press_in(state, layout.indicators[0].details);
    refresh_scene(&mut state);
    let text = inspect_header(&mut state);
    assert!(
        !text.contains("the media server lists no use of it"),
        "{text}"
    );
    reset_camera_awareness_view();
    fixture.publish(CameraSnapshot::default());
    crate::open_devices::stand_in_cameras(OpenCameras::default());
    assert!(refresh_camera_awareness());
    refresh_scene(&mut state);
    assert!(camera_awareness_layout(&state).indicators.is_empty());

    // 3. `opened` alone holds "A camera is open" for exactly 3 s on the
    // keyboard clock (still shown at 3 s - 1 us, gone at 3 s).
    let start = fixed_keyboard_clock();
    crate::open_devices::stand_in_cameras(OpenCameras {
        open: false,
        opened: true,
        unchecked: false,
    });
    assert!(refresh_camera_awareness());
    refresh_scene(&mut state);
    let layout = camera_awareness_layout(&state);
    assert_eq!(layout.indicators.len(), 2);
    assert!(layout
        .indicators
        .iter()
        .all(|row| row.label == "A camera is open" && !row.live));

    fix_keyboard_clock(start + Duration::from_secs(3) - Duration::from_micros(1));
    assert!(!refresh_camera_awareness());
    refresh_scene(&mut state);
    assert_eq!(camera_awareness_layout(&state).indicators.len(), 2);

    fix_keyboard_clock(start + Duration::from_secs(3));
    assert!(refresh_camera_awareness());
    refresh_scene(&mut state);
    assert!(camera_awareness_layout(&state).indicators.is_empty());
    assert_eq!(state.appearance.scene_plane, ScenePlane::Chrome);
    assert_eq!(state.capture_scene_plane, ScenePlane::Chrome);

    crate::open_devices::stand_in_cameras(OpenCameras {
        open: false,
        opened: false,
        unchecked: true,
    });
    assert!(refresh_camera_awareness());
    refresh_scene(&mut state);
    let layout = camera_awareness_layout(&state);
    assert_eq!(layout.indicators.len(), 2);
    assert!(layout
        .indicators
        .iter()
        .all(|row| row.label == "Camera use cannot be fully checked" && !row.live));
    let (mut state, _) = press_in(state, layout.indicators[0].details);
    refresh_scene(&mut state);
    let text = inspect_header(&mut state);
    assert!(
        text.contains("SeedDesk cannot fully check camera use."),
        "{text}"
    );

    drop(fixture);
}

#[test]
fn camera_details_use_cached_images_and_freeze_with_the_snipping_tool() {
    reset_camera_awareness_view();
    let fixture = crate::camera::stand_in(one_running_camera());
    reset_camera_awareness();
    let mut state = desk_state();
    activate_camera_awareness(&state, CameraAwarenessTarget::Indicator { output: 0 });
    for scale_percent in [100, 200] {
        state.displays[0].scale_percent = scale_percent;
        let paint = |images| {
            let mut solids = Vec::new();
            let mut rasters = Vec::new();
            push_camera_awareness(
                &mut SceneLayers {
                    solids: &mut solids,
                    rasters: &mut rasters,
                    images,
                },
                &state,
            );
            (solids, rasters)
        };
        let (runs, _) = paint(false);
        let (cached, rasters) = paint(true);
        assert!(rasters.len() >= 10, "panel labels are cached images");
        assert!(
            cached.len() + rasters.len() < runs.len(),
            "camera text must not become per-pixel draw calls"
        );
        let (_, repeated) = paint(true);
        assert_eq!(rasters.len(), repeated.len());
        for (first, next) in rasters.iter().zip(&repeated) {
            assert!(
                std::sync::Arc::ptr_eq(&first.image, &next.image),
                "unchanged camera text reuses its pixels"
            );
        }
        eprintln!("camera details at {scale_percent}%: {} coverage elements -> {} elements + {} cached images", runs.len(), cached.len(), rasters.len());
        refresh_scene(&mut state);
        assert_eq!(state.appearance.scene_plane, ScenePlane::Modal);
        assert_eq!(state.capture_scene_plane, ScenePlane::Modal);
        for label in &rasters {
            assert!(
                state
                    .capture_scene_rasters
                    .iter()
                    .any(|captured| captured.image.id == label.image.id),
                "every camera label enters the captured desktop"
            );
        }
    }
    let rectangle = camera_awareness_layout(&state).panel.unwrap().panel;
    let mut snipping = open_snip_on(state);
    let frame = snip_state(&snipping).unwrap().frame;
    assert_eq!(
        snipping.appearance.held_desktop_frame,
        Some(HeldDesktopFrame {
            frame,
            presented: true
        })
    );
    let snip_layout = camera_awareness_layout(&snipping);
    assert!(
        snip_layout.panel.is_none(),
        "the camera details panel hides while snipping"
    );
    assert_eq!(
        snip_layout.indicators.len(),
        1,
        "the nameless camera sign stays over the snipping tool"
    );
    assert_eq!(snip_layout.indicators[0].label, "Camera in use");
    assert_eq!(snip_layout.indicators[0].details.width, 0);
    let sign_center = centre_of(snip_layout.indicators[0].rectangle);
    assert!(!camera_awareness_claims(&snipping, sign_center));
    assert_eq!(camera_awareness_target_at(&snipping, sign_center), None);
    fixture.publish(camera_unavailable("disconnected"));
    assert!(refresh_camera_awareness());
    refresh_scene(&mut snipping);
    assert!(
        camera_awareness_layout(&snipping).panel.is_none(),
        "camera updates do not reopen the details panel over a held snip"
    );
    let from = pt(f64::from(rectangle.x), f64::from(rectangle.y));
    let to = pt(f64::from(rectangle.right()), f64::from(rectangle.bottom()));
    let (_, action) = snip_drag(snipping, from, to);
    assert_eq!(
        captured_region(&action),
        rectangle,
        "the former camera controls cannot intercept a snip selection"
    );
    reset_camera_awareness_view();
    drop(fixture);
    reset_camera_awareness();
}

fn take_screen_picture() -> (DesktopState, u64, Rect) {
    let state = snipping_state(Point { x: 12.0, y: 34.0 }, &two_screens());
    let (state, _) = snip_key(state, DIGIT_THREE_EVDEV_CODE);
    let (state, action) = snip_key(state, RETURN_EVDEV_CODE);
    let (frame, region) = held_capture(&action);
    (state, frame, region)
}

fn picture_saver_asks(state: &mut DesktopState, request: u64, descriptor: bool) -> DesktopAction {
    handle_desktop_service_request(
        state,
        request,
        DesktopServiceRequestSource::Application,
        PICTURE_SAVER_APPLICATION_ID.to_owned(),
        DesktopApplicationInstance::Launch { serial: 12 },
        asking_program("/opt/seeddesk/seeddesk-session-bus-holder", 5320),
        serde_json::to_vec(&serde_json::json!({
            "service": PICTURE_SAVE_SERVICE,
            "version": PICTURE_SAVE_SERVICE_VERSION,
        }))
        .unwrap(),
        descriptor,
    )
}

#[track_caller]
fn picture_answer(action: &DesktopAction, request: u64) -> bool {
    let (answered, body) = expect_service_reply(action);
    assert_eq!(answered, request);
    serde_json::from_slice::<serde_json::Value>(body).unwrap()["saved"]
        .as_bool()
        .unwrap()
}

fn assert_frame_consistent(state: &DesktopState) {
    validate_snip_state(state, &generation_state(state)).unwrap();
}

#[test]
fn a_taken_picture_is_written_from_the_frame_it_was_copied_from() {
    let (mut state, frame, region) = take_screen_picture();
    let save = generation_state(&state).picture_save.clone().unwrap();
    assert_eq!((save.frame, save.region), (frame, region));
    assert_eq!(save.phase, PictureSavePhase::Starting);
    assert_eq!(
        state.appearance.held_desktop_frame,
        Some(HeldDesktopFrame {
            frame,
            presented: false,
        }),
        "the frame stays held for the saver, and the screen is live again"
    );
    assert_frame_consistent(&state);

    // Print waits while the one held frame is still this picture's.
    let (state_after_print, action, _) = press_key(state.clone(), MOD_NONE, PRINT_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(snip_state(&state_after_print), None);

    let write = picture_saver_asks(&mut state, 81, true);
    assert_eq!(
        write,
        DesktopAction::CaptureHeldRegion {
            capture: save.capture,
            frame,
            region,
            request: 81,
            format: ClipboardImageFormat::Png,
        },
        "the file gets exactly the held region the clipboard got"
    );
    assert_frame_consistent(&state);

    let written = portal_image_captured(
        &mut state,
        save.capture,
        1920,
        1080,
        DesktopCaptureOutcome::Completed,
    );
    assert!(picture_answer(&written, 81));
    assert_eq!(
        state.appearance.held_desktop_frame, None,
        "the frame is let go"
    );
    assert_eq!(
        generation_state(&state)
            .picture_save
            .as_ref()
            .map(|save| save.phase),
        Some(PictureSavePhase::Naming)
    );
    assert_frame_consistent(&state);

    picture_saver_ended(&mut state, PICTURE_SAVER_APPLICATION_ID, true);
    assert_eq!(generation_state(&state).picture_save, None);
    assert!(
        generation_state(&state).media_warnings.is_empty(),
        "a saved picture is its own news"
    );
    let (state, _, _) = press_key(state, MOD_NONE, PRINT_EVDEV_CODE);
    assert!(
        snip_state(&state).is_some(),
        "Print opens again once it is saved"
    );
}

#[test]
fn a_picture_that_could_not_be_saved_says_so_and_lets_the_frame_go() {
    let (mut state, _, _) = take_screen_picture();
    let capture = generation_state(&state)
        .picture_save
        .clone()
        .unwrap()
        .capture;
    picture_saver_asks(&mut state, 82, true);
    let answer = portal_image_captured(&mut state, capture, 0, 0, DesktopCaptureOutcome::Failed);
    assert!(!picture_answer(&answer, 82));
    assert_eq!(state.appearance.held_desktop_frame, None);
    assert_eq!(generation_state(&state).picture_save, None);
    let warnings = &generation_state(&state).media_warnings;
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].lines[0].starts_with("The picture was copied, but it could not be saved"));
    assert_frame_consistent(&state);

    // The saver ended before asking, or after a write it could not name.
    for (asks, written) in [(false, false), (true, true)] {
        let (mut state, _, _) = take_screen_picture();
        let capture = generation_state(&state)
            .picture_save
            .clone()
            .unwrap()
            .capture;
        if asks {
            picture_saver_asks(&mut state, 83, true);
        }
        if written {
            portal_image_captured(&mut state, capture, 1, 1, DesktopCaptureOutcome::Completed);
        }
        picture_saver_ended(&mut state, PICTURE_SAVER_APPLICATION_ID, false);
        assert_eq!(state.appearance.held_desktop_frame, None);
        assert_eq!(generation_state(&state).picture_save, None);
        assert_eq!(generation_state(&state).media_warnings.len(), 1);
        assert_frame_consistent(&state);
    }
}

fn picture_saver_names(
    state: &mut DesktopState,
    request: u64,
    application_id: &str,
    path: &str,
    thumbnail: serde_json::Value,
) -> bool {
    let action = app_service_call(
        state,
        request,
        application_id,
        12,
        asking_program("/opt/seeddesk/seeddesk-session-bus-holder", 5320),
        serde_json::to_vec(&serde_json::json!({
            "service": PICTURE_SAVE_SERVICE,
            "version": PICTURE_SAVE_SERVICE_VERSION,
            "named": path,
            "thumbnail": thumbnail,
        }))
        .unwrap(),
    );
    picture_answer(&action, request)
}

fn written_picture() -> DesktopState {
    let (mut state, _, _) = take_screen_picture();
    let capture = generation_state(&state)
        .picture_save
        .clone()
        .unwrap()
        .capture;
    picture_saver_asks(&mut state, 81, true);
    portal_image_captured(&mut state, capture, 2, 1, DesktopCaptureOutcome::Completed);
    state
}

const SAVED_PICTURE: &str = "/home/someone/Pictures/Screenshots/SeedDesk-shot.png";

fn screenshot_notices(state: &DesktopState) -> Vec<NotificationRecord> {
    generation_state(state)
        .notifications
        .items
        .iter()
        .filter(|record| matches!(record.origin, NotificationOrigin::Screenshot { .. }))
        .cloned()
        .collect()
}

#[test]
fn a_saved_picture_offers_to_edit_it_or_show_its_folder() {
    let mut paint = catalog_app(PAINT_APPLICATION_ID, 1100, 760);
    paint.open_path = true;
    let mut explorer = catalog_app(FILE_EXPLORER_APPLICATION_ID, 1000, 640);
    explorer.open_path = true;
    let mut state = written_picture();
    // Selected after the picture is taken: building the snipping desktop
    // selects that desktop's own, empty catalog.
    let catalog = hold_catalog(vec![paint, explorer]);
    state.repository_catalog_id = catalog.identity.clone();
    let thumbnail = serde_json::json!({
        "width": 2,
        "height": 1,
        "pixels": [[255, 0, 0, 255], [0, 0, 255, 255]],
    });
    assert!(picture_saver_names(
        &mut state,
        90,
        PICTURE_SAVER_APPLICATION_ID,
        SAVED_PICTURE,
        thumbnail
    ));
    assert!(
        screenshot_notices(&state).is_empty(),
        "nothing is announced before the saver has ended well"
    );
    assert!(
        !picture_saver_names(
            &mut state,
            91,
            PICTURE_SAVER_APPLICATION_ID,
            "/home/someone/Pictures/Screenshots/other.png",
            serde_json::Value::Null
        ),
        "a picture is named once"
    );
    picture_saver_ended(&mut state, PICTURE_SAVER_APPLICATION_ID, true);
    assert_eq!(generation_state(&state).picture_save, None);
    assert!(generation_state(&state).media_warnings.is_empty());

    let notices = screenshot_notices(&state);
    assert_eq!(notices.len(), 1);
    let record = &notices[0];
    assert!(
        matches!(&record.origin, NotificationOrigin::Screenshot { path, .. } if path == SAVED_PICTURE.as_bytes())
    );
    assert!(record.origin.valid_for(&record.notification));
    assert_eq!(record.notification.summary, "Screenshot saved");
    assert_eq!(
        record.notification.body,
        "SeedDesk-shot.png is in the Screenshots folder of Pictures and on the clipboard."
    );
    assert_eq!(
        record
            .notification
            .actions
            .iter()
            .map(|action| (action.key.as_str(), action.label.as_str()))
            .collect::<Vec<_>>(),
        [("edit", "Edit"), ("show", "Show in folder")]
    );
    assert_eq!(
        record.notification.icon,
        Some(notifications::NotificationIcon {
            width: 2,
            height: 1,
            pixels: vec![[255, 0, 0, 255], [0, 0, 255, 255]],
        }),
        "the notice shows the picture it is about"
    );

    let key = record.notification.key.clone();
    let launched = |action: DesktopAction| {
        let view = expect_launch(&action);
        (
            view.application_id.to_owned(),
            view.parameters
                .get(REPOSITORY_APP_OPEN_PATH_PARAMETER)
                .cloned()
                .unwrap_or_default(),
        )
    };
    assert_eq!(
        launched(invoke_notification(&mut state, &key, "edit")),
        (
            PAINT_APPLICATION_ID.to_owned(),
            SAVED_PICTURE.as_bytes().to_vec()
        ),
        "Edit opens exactly this picture in Paint"
    );
    assert_eq!(
        launched(invoke_notification(&mut state, &key, "show")),
        (
            FILE_EXPLORER_APPLICATION_ID.to_owned(),
            b"/home/someone/Pictures/Screenshots".to_vec()
        ),
        "Show in folder opens the folder it is in"
    );
    assert_eq!(
        invoke_notification(&mut state, &key, "inspect"),
        DesktopAction::None
    );

    // The notice goes after a few seconds, from the screen and the history
    // alike, so it never stands in the way of what comes next.
    let mut fresh = written_picture();
    assert!(picture_saver_names(
        &mut fresh,
        96,
        PICTURE_SAVER_APPLICATION_ID,
        SAVED_PICTURE,
        serde_json::Value::Null
    ));
    picture_saver_ended(&mut fresh, PICTURE_SAVER_APPLICATION_ID, true);
    let shown = screenshot_notices(&fresh)[0].notification.key.clone();
    assert!(generation_state(&fresh)
        .notifications
        .popups
        .contains(&shown));
    // An open history whose last row is the notice keeps a row selected.
    open_notification_center(&mut fresh, 0);
    let last = generation_state(&fresh).notifications.items.len() - 1;
    update_generation_state(&mut fresh, |generation| {
        if let Some(center) = generation.notification_center.as_mut() {
            center.selected = last;
            center.first = last;
        }
    });
    for _ in 1..SCREENSHOT_POPUP_SECONDS {
        age_screenshot_popup(&mut fresh);
    }
    assert_eq!(
        screenshot_notices(&fresh).len(),
        1,
        "still there in its last second"
    );
    age_screenshot_popup(&mut fresh);
    assert!(!generation_state(&fresh)
        .notifications
        .popups
        .contains(&shown));
    assert_eq!(generation_state(&fresh).screenshot_popup, None);
    assert!(
        screenshot_notices(&fresh).is_empty(),
        "a saved picture leaves no notice behind in the history"
    );

    // Pictures taken in quick succession leave one notice, the newest's,
    // and it goes on its own count.
    let mut burst = written_picture();
    assert!(picture_saver_names(
        &mut burst,
        97,
        PICTURE_SAVER_APPLICATION_ID,
        SAVED_PICTURE,
        serde_json::Value::Null
    ));
    picture_saver_ended(&mut burst, PICTURE_SAVER_APPLICATION_ID, true);
    let first = screenshot_notices(&burst)[0].notification.key.clone();
    let (burst, _, _) = press_key(burst, MOD_NONE, PRINT_EVDEV_CODE);
    let (burst, _) = snip_key(burst, DIGIT_THREE_EVDEV_CODE);
    let (mut burst, _) = snip_key(burst, RETURN_EVDEV_CODE);
    let capture = generation_state(&burst)
        .picture_save
        .clone()
        .expect("a second picture is being saved")
        .capture;
    picture_saver_asks(&mut burst, 98, true);
    portal_image_captured(&mut burst, capture, 2, 1, DesktopCaptureOutcome::Completed);
    assert!(picture_saver_names(
        &mut burst,
        99,
        PICTURE_SAVER_APPLICATION_ID,
        "/home/someone/Pictures/Screenshots/SeedDesk-second.png",
        serde_json::Value::Null
    ));
    picture_saver_ended(&mut burst, PICTURE_SAVER_APPLICATION_ID, true);
    let notices = screenshot_notices(&burst);
    assert_eq!(notices.len(), 1, "the newer notice replaces the older");
    assert_ne!(notices[0].notification.key, first);
    assert!(!generation_state(&burst)
        .notifications
        .popups
        .contains(&first));
    for _ in 0..SCREENSHOT_POPUP_SECONDS {
        age_screenshot_popup(&mut burst);
    }
    assert!(screenshot_notices(&burst).is_empty());
    let count = generation_state(&fresh).notifications.items.len();
    let center = generation_state(&fresh).notification_center.unwrap();
    assert!(center.selected <= count.saturating_sub(1));
    assert!(center.first <= count.saturating_sub(1));

    let serialized = serde_json::to_value(generation_state(&state)).unwrap();
    let restored: GenerationState = serde_json::from_value(serialized).unwrap();
    assert_eq!(
        restored
            .notifications
            .items
            .iter()
            .find(|item| item.notification.key == key)
            .map(|item| &item.origin),
        Some(&record.origin),
        "the notice survives a reload acting on the same file"
    );
}

#[test]
fn only_the_saver_names_a_written_picture_and_only_with_a_plain_png_path() {
    let mut state = written_picture();
    for (application_id, path) in [
        (SETTINGS_APPLICATION_ID, SAVED_PICTURE),
        (PICTURE_SAVER_APPLICATION_ID, "Pictures/relative.png"),
        (
            PICTURE_SAVER_APPLICATION_ID,
            "/home/someone/Pictures/../secret.png",
        ),
        (
            PICTURE_SAVER_APPLICATION_ID,
            "/home/someone/Pictures/.hidden.png",
        ),
        (
            PICTURE_SAVER_APPLICATION_ID,
            "/home/someone/Pictures/run.sh",
        ),
        (PICTURE_SAVER_APPLICATION_ID, "/"),
    ] {
        assert!(
            !picture_saver_names(
                &mut state,
                92,
                application_id,
                path,
                serde_json::Value::Null
            ),
            "{application_id} naming {path}"
        );
    }
    assert_eq!(
        generation_state(&state)
            .picture_save
            .as_ref()
            .and_then(|save| save.saved.clone()),
        None,
        "a refused name changes nothing"
    );

    // A thumbnail the notice could not show is left out, not the notice.
    let oversized = serde_json::json!({
        "width": 64,
        "height": 1,
        "pixels": vec![[0, 0, 0, 255]; 64],
    });
    assert!(picture_saver_names(
        &mut state,
        93,
        PICTURE_SAVER_APPLICATION_ID,
        SAVED_PICTURE,
        oversized
    ));
    picture_saver_ended(&mut state, PICTURE_SAVER_APPLICATION_ID, true);
    let notices = screenshot_notices(&state);
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].notification.icon, None);
}

#[test]
fn a_picture_without_a_name_or_a_good_exit_raises_no_notice() {
    // A saver that never said where the picture went: saved, without a notice.
    let mut state = written_picture();
    picture_saver_ended(&mut state, PICTURE_SAVER_APPLICATION_ID, true);
    assert!(screenshot_notices(&state).is_empty());
    assert!(generation_state(&state).media_warnings.is_empty());

    // A saver that named the picture but then failed says it was not saved.
    let mut state = written_picture();
    assert!(picture_saver_names(
        &mut state,
        94,
        PICTURE_SAVER_APPLICATION_ID,
        SAVED_PICTURE,
        serde_json::Value::Null
    ));
    picture_saver_ended(&mut state, PICTURE_SAVER_APPLICATION_ID, false);
    assert!(screenshot_notices(&state).is_empty());
    assert_eq!(generation_state(&state).media_warnings.len(), 1);

    // Naming is refused before the picture is written.
    let (mut state, _, _) = take_screen_picture();
    assert!(!picture_saver_names(
        &mut state,
        95,
        PICTURE_SAVER_APPLICATION_ID,
        SAVED_PICTURE,
        serde_json::Value::Null
    ));
}

#[test]
fn only_the_waiting_saver_with_a_file_is_given_the_picture() {
    let (mut state, _, _) = take_screen_picture();
    assert!(!picture_answer(
        &picture_saver_asks(&mut state, 84, false),
        84
    ));
    let other = handle_desktop_service_request(
        &mut state,
        85,
        DesktopServiceRequestSource::Application,
        SETTINGS_APPLICATION_ID.to_owned(),
        DesktopApplicationInstance::Launch { serial: 4 },
        asking_program("/opt/seeddesk/settings", 5310),
        serde_json::to_vec(&serde_json::json!({
            "service": PICTURE_SAVE_SERVICE,
            "version": PICTURE_SAVE_SERVICE_VERSION,
        }))
        .unwrap(),
        true,
    );
    assert!(!picture_answer(&other, 85));
    assert_eq!(
        generation_state(&state)
            .picture_save
            .as_ref()
            .map(|save| save.phase),
        Some(PictureSavePhase::Starting),
        "a refused ask changes nothing"
    );
    assert!(matches!(
        picture_saver_asks(&mut state, 86, true),
        DesktopAction::CaptureHeldRegion { request: 86, .. }
    ));
    assert!(
        !picture_answer(&picture_saver_asks(&mut state, 87, true), 87),
        "one picture is written once"
    );
    // Another program's end says nothing about this picture.
    picture_saver_ended(&mut state, SETTINGS_APPLICATION_ID, false);
    assert!(generation_state(&state).picture_save.is_some());
}

fn super_l(state: DesktopState) -> (DesktopState, DesktopAction) {
    let (state, action, consumed) = press_key(state, MOD_SUPER, LOCK_EVDEV_CODE);
    assert!(consumed);
    assert!(generation_state(&state).locked());
    (state, action)
}

fn saver_answers(action: &DesktopAction) -> Vec<(u64, bool)> {
    match action {
        DesktopAction::Batch { actions } => actions.iter().flat_map(saver_answers).collect(),
        DesktopAction::AnswerDesktopServiceRequest { request, .. } => {
            vec![(*request, picture_answer(action, *request))]
        }
        _ => Vec::new(),
    }
}

fn assert_picture_not_saved_behind_the_curtain(state: &DesktopState) {
    assert_eq!(state.appearance.held_desktop_frame, None);
    assert_eq!(generation_state(state).picture_save, None);
    let warnings = &generation_state(state).media_warnings;
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].lines[0].starts_with("The picture was copied, but it could not be saved"));
    assert_frame_consistent(state);
}

#[test]
fn locking_while_the_saver_starts_lets_the_picture_frame_go() {
    let (state, _, _) = take_screen_picture();
    // The baseline holds the modifier the broker installs before it asks.
    let before = physical_key_state(state.clone(), MOD_SUPER);
    let (state, action) = super_l(state);
    assert!(saver_answers(&action).is_empty(), "nothing has asked yet");
    assert_picture_not_saved_behind_the_curtain(&state);
    validate_migration(&before, &state).unwrap();
}

#[test]
fn locking_while_the_picture_is_written_refuses_the_saver_at_once() {
    let (mut state, _, _) = take_screen_picture();
    let capture = generation_state(&state)
        .picture_save
        .clone()
        .unwrap()
        .capture;
    picture_saver_asks(&mut state, 81, true);
    let (mut state, action) = super_l(state);
    assert_eq!(saver_answers(&action), [(81, false)]);
    assert_picture_not_saved_behind_the_curtain(&state);
    assert_eq!(
        picture_image_captured(&mut state, capture, DesktopCaptureOutcome::Completed),
        None,
        "the write finishing later answers nothing more"
    );
}

#[test]
fn a_machine_lock_ends_a_picture_save_as_super_l_does() {
    let (mut state, _, _) = take_screen_picture();
    state.power.lock_required = true;
    let (state, _) = pointer_event(state, DesktopEvent::StateChanged);
    assert!(generation_state(&state).locked());
    assert_picture_not_saved_behind_the_curtain(&state);
}

#[test]
fn locking_while_the_written_picture_is_named_still_saves_it() {
    let state = written_picture();
    let (mut state, action) = super_l(state);
    assert!(saver_answers(&action).is_empty());
    assert_eq!(
        generation_state(&state)
            .picture_save
            .as_ref()
            .map(|save| save.phase),
        Some(PictureSavePhase::Naming)
    );
    assert!(picture_saver_names(
        &mut state,
        90,
        PICTURE_SAVER_APPLICATION_ID,
        SAVED_PICTURE,
        serde_json::Value::Null
    ));
    picture_saver_ended(&mut state, PICTURE_SAVER_APPLICATION_ID, true);
    assert_eq!(generation_state(&state).picture_save, None);
    assert!(generation_state(&state).media_warnings.is_empty());
    assert_eq!(screenshot_notices(&state).len(), 1);
}

fn named_running_camera(owner_name: &str) -> crate::camera::CameraSnapshot {
    use crate::camera::{
        CameraCoverage, CameraNodeIdentity, CameraOwner, CameraServer, CameraSnapshot,
        RunningCameraNode,
    };
    CameraSnapshot {
        coverage: CameraCoverage::Observed,
        server: Some(CameraServer {
            connection: 1,
            cookie: 99,
        }),
        running: vec![RunningCameraNode {
            identity: CameraNodeIdentity {
                connection: 1,
                global_id: 1,
                incarnation: 1,
                object_serial: Some(1),
            },
            owner: CameraOwner {
                application_name: Some(owner_name.to_owned()),
                ..CameraOwner::default()
            },
            device_id: None,
            name: Some("Camera stream".to_owned()),
            description: None,
        }],
        ..CameraSnapshot::default()
    }
}

fn install_microphone_activity(state: &DesktopState, activity: sound::CaptureActivity) {
    crate::open_devices::stand_in_microphones(crate::open_devices::OpenMicrophones::default());
    crate::sound::stand_in_on_pipewire(false);
    let machine = sound::StandInMachine {
        activity: Some(activity),
        ..ordinary_machine()
    };
    status_with_sound(state, &machine);
}

fn sign_dot_rect(plate: Rect) -> Rect {
    Rect {
        x: plate.x + 6,
        y: plate.y + (plate.height - 8) / 2,
        width: 8,
        height: 8,
    }
}

/// Index in front-to-back `state.scene` (meaning last painted) of the
/// indicator plate's dot solid, asserting that the dot was painted once and
/// not duplicated.
fn front_index_of_sign_dot(scene: &[SolidSceneElement], plate: Rect) -> usize {
    let dot = SceneRect::from_logical(sign_dot_rect(plate));
    let mut matches = scene
        .iter()
        .enumerate()
        .filter_map(|(index, element)| (element.rectangle == dot).then_some(index));
    let first = matches
        .next()
        .unwrap_or_else(|| panic!("missing sign dot solid at {dot:?}"));
    assert_eq!(
        matches.next(),
        None,
        "sign dot solid at {dot:?} was painted more than once"
    );
    first
}

fn attach_named_portal_share(state: &mut DesktopState, application_id: &str) {
    attach_portal_monitor_share(
        state,
        "/org/freedesktop/portal/desktop/session/1_7/share",
        1,
        1,
    );
    update_generation_state(state, |g| {
        if let Some(session) = g.portal_sessions.last_mut() {
            session.application_id = application_id.to_owned();
        }
    });
    synchronize_portal_indicators(state);
}

fn add_camera_consent_question(state: &mut DesktopState, request: u64) {
    use seeddesk_core::camera_portal::{
        camera_request_path, CameraBackendStatus, CameraPreferences,
    };
    let mut auth = CameraAuthority::default();
    auth.set_backend(CameraBackendStatus::Ready, 1);
    let owner = CameraOwner {
        instance: DesktopApplicationInstance::Launch { serial: 601 },
        bus_pid: 600,
        bus_start: 60,
        caller_pid: 601,
        caller_start: 61,
        sender: ":1.60".into(),
    };
    let path = camera_request_path(&owner.sender, &format!("q{request}")).unwrap();
    assert!(auth
        .access(
            &CameraPreferences::default(),
            request,
            path,
            owner,
            None,
            "QuestionCameraApp".into(),
        )
        .unwrap()
        .is_none());
    update_generation_state(state, |g| g.camera = auth);
}

fn add_portal_picker_question(state: &mut DesktopState) {
    update_generation_state(state, |g| {
        g.portal_picker = Some(PortalPicker {
            remember: Default::default(),
            additional_selected: Vec::new(),
            broker_request: 410,
            request_handle: "/org/freedesktop/portal/desktop/request/1_2/picker".into(),
            application_id: "picker-asker".into(),
            application_instance: DesktopApplicationInstance::Launch { serial: 71 },
            origin: Some(asking_program("/usr/bin/picker-asker", 4242)),
            purpose: PortalPickerPurpose::Screenshot,
            allowed_types: portal::SOURCE_MONITOR | portal::SOURCE_WINDOW,
            cursor_mode: portal::CURSOR_HIDDEN,
            first_source: 0,
            selected: None,
        });
    });
}

fn add_shortcut_prompt_question(state: &mut DesktopState) {
    let output_bounds = state.outputs[0];
    update_generation_state(state, |g| {
        g.application_shortcuts.prompt = Some(ShortcutPrompt {
            application: "shortcut-asker".into(),
            output: 0,
            output_bounds,
            session: None,
            assignments: vec![crate::global_shortcuts::Assignment {
                application: "shortcut-asker".into(),
                id: "action".into(),
                description: "Action".into(),
                trigger: None,
                enabled: true,
                revoked: false,
            }],
            displaced: Vec::new(),
            selected: 0,
            capture: false,
            message: String::new(),
            candidate: None,
            ready_micros: 0,
            pressed: None,
            desktop: None,
            desktop_displaced: None,
        });
    });
}

fn add_wallpaper_question(state: &mut DesktopState, workers: &portal_wallpaper::CardTestWorkers) {
    update_generation_state(state, |g| {
        g.portal_policy_version = portal::POLICY_WIRE_VERSION;
        g.portal_wallpaper = Some(portal_wallpaper::PortalWallpaper {
            broker_request: 620,
            request_handle: "/org/freedesktop/portal/desktop/request/1_7/wallpaper620".into(),
            application_id: "wallpaper-asker".into(),
            application_instance: DesktopApplicationInstance::Launch { serial: 72 },
            origin: asking_program("/usr/bin/wallpaper-asker", 4243),
            parent: None,
            target: portal::WallpaperTarget::Background,
            prepared_path: b"/proc/900/root/tmp/wallpaper-fixture/image.rgba".to_vec(),
            applying: false,
        });
    });
    let image = std::sync::Arc::new(RasterImage {
        id: "fixture-wallpaper-preview".into(),
        width: 2,
        height: 2,
        pixels: std::sync::Arc::from(vec![120u8; 16]),
    });
    workers.install_ready_preview(state, image);
}

#[test]
fn the_lock_screen_shows_microphone_and_camera_signs_without_names() {
    reset_camera_awareness_view();
    let owner = "SecretCameraOwner";
    let fixture = crate::camera::stand_in(named_running_camera(owner));
    reset_camera_awareness();
    hold_lock_forecast(Some(sample_forecast()));
    let mut cards = Vec::new();
    for i in 0..8 {
        cards.push(PublishedCard {
            id: format!("lock-sign-{i}"),
            document: status_document(),
        });
    }
    hold_lock_cards(cards);

    let recording = sound::CaptureActivity {
        known: true,
        microphone_running: 1,
        ..sound::CaptureActivity::default()
    };

    for (outputs, prompt_pointer) in [
        (
            vec![rect(0, 0, 1920, 1080), rect(1920, 0, 1280, 720)],
            Point { x: 400.0, y: 400.0 },
        ),
        (
            vec![rect(0, 0, 800, 600), rect(800, 0, 1280, 720)],
            Point { x: 200.0, y: 200.0 },
        ),
    ] {
        for keyboard_visible in [false, true] {
            let mut state = screen_state(prompt_pointer, &outputs);
            state.power.switch_user_available = true;
            install_microphone_activity(&state, recording);
            activate_camera_awareness(&state, CameraAwarenessTarget::Indicator { output: 0 });
            let (mut state, _) = super_l(state);
            update_generation_state(&mut state, |g| {
                g.onscreen_keyboard_visible = keyboard_visible;
            });
            refresh_scene(&mut state);

            let layout = camera_awareness_layout(&state);
            assert_eq!(layout.indicators.len(), 2);
            assert_eq!(layout.microphone.len(), 2);
            assert!(layout.panel.is_none());

            let prompt_output = lock_text_output(&state).expect("prompt output");
            let lock = lock_layout(state.outputs[prompt_output]).expect("lock layout");
            let cards_area = lock_cards_area(&state);
            let switch_user = lock_switch_user_button_at(&state);
            let keyboard_pres = scene_keyboard::keyboard_presentation(&state);
            if keyboard_visible {
                assert!(keyboard_pres.panel.is_some());
            }

            for row in &layout.indicators {
                assert_eq!(row.label, "Camera in use");
                assert_eq!(row.details.width, 0);
                let center = centre_of(row.rectangle);
                assert_eq!(camera_awareness_target_at(&state, center), None);
                assert!(!camera_awareness_claims(&state, center));
            }
            for plate in &layout.microphone {
                assert_eq!(plate.dot, MicrophoneDot::Recording);
                let center = centre_of(plate.rectangle);
                assert_eq!(camera_awareness_target_at(&state, center), None);
                assert!(!camera_awareness_claims(&state, center));
            }

            let prompt_signs: Vec<Rect> = layout
                .indicators
                .iter()
                .filter(|r| r.output == prompt_output)
                .map(|r| r.rectangle)
                .chain(
                    layout
                        .microphone
                        .iter()
                        .filter(|p| p.output == prompt_output)
                        .map(|p| p.rectangle),
                )
                .collect();
            assert_eq!(prompt_signs.len(), 2);
            for sign in prompt_signs {
                assert!(
                    !overlaps(sign, lock.field),
                    "sign meets lock field: {sign:?} vs {:?}",
                    lock.field
                );
                if let Some(area) = cards_area {
                    assert!(
                        !overlaps(sign, area),
                        "sign meets lock cards: {sign:?} vs {area:?}"
                    );
                }
                if let Some(button) = switch_user {
                    assert!(
                        !overlaps(sign, button),
                        "sign meets switch user: {sign:?} vs {button:?}"
                    );
                }
                for access in &keyboard_pres.access {
                    if access.output == prompt_output {
                        assert!(
                            !overlaps(sign, access.rectangle),
                            "sign meets lock keyboard button: {sign:?} vs {:?}",
                            access.rectangle
                        );
                    }
                }
                if let Some(panel) = &keyboard_pres.panel {
                    if panel.output == prompt_output {
                        assert!(
                            !overlaps(sign, panel.panel),
                            "sign meets on-screen keyboard: {sign:?} vs {:?}",
                            panel.panel
                        );
                    }
                }
            }

            let composed = compose_scene(&state, None, SceneRungs::TOP.standing);
            let lines: Vec<String> = shown_text::drawn_lines(&composed.drawn)
                .map(|(_, line)| line.text.to_string())
                .collect();
            assert!(
                lines.iter().any(|line| line == "Camera in use"),
                "{lines:?}"
            );
            assert!(
                lines.iter().any(|line| line == "Microphone in use"),
                "{lines:?}"
            );
            assert!(
                lines.iter().all(|line| !line.contains(owner)),
                "owner name leaked on lock screen: {lines:?}"
            );
        }
    }

    hold_lock_cards(Vec::new());
    hold_lock_forecast(None);
    reset_camera_awareness_view();
    drop(fixture);
    reset_camera_awareness();
}

#[test]
fn an_amber_microphone_stays_amber_on_the_lock_screen() {
    reset_camera_awareness_view();
    let fixture = crate::camera::stand_in(crate::camera::CameraSnapshot::default());
    reset_camera_awareness();
    let state = status_state();
    install_microphone_activity(
        &state,
        sound::CaptureActivity {
            known: true,
            unclassified_running: 1,
            ..sound::CaptureActivity::default()
        },
    );
    let (mut state, _) = super_l(state);
    refresh_scene(&mut state);
    let plates = camera_awareness_layout(&state).microphone;
    assert_eq!(plates.len(), 1);
    assert_eq!(plates[0].dot, MicrophoneDot::Unsure);
    drop(fixture);
    reset_camera_awareness();
}

#[test]
fn questions_keep_the_signs_without_names() {
    reset_camera_awareness_view();
    reset_portal_indicators();
    let camera_owner = "SecretCameraOwner";
    let share_app = "secret-share-app";
    let fixture = crate::camera::stand_in(named_running_camera(camera_owner));
    reset_camera_awareness();

    let recording = sound::CaptureActivity {
        known: true,
        microphone_running: 1,
        ..sound::CaptureActivity::default()
    };

    let make_base = |size: Rect, fullscreen: bool| -> DesktopState {
        reset_portal_indicators();
        let mut state = desk_state();
        state.outputs = vec![size, rect(size.width, 0, 1280, 720)];
        rehome_displays(&mut state);
        state.pointer = Point { x: 100.0, y: 100.0 };
        if fullscreen {
            let win = state.windows[0].id;
            fullscreen_window(&mut state, win);
        }
        install_microphone_activity(&state, recording);
        attach_named_portal_share(&mut state, share_app);
        state
    };

    for size in [rect(0, 0, 1920, 1080), rect(0, 0, 1280, 720)] {
        for fullscreen in [true, false] {
            let mut state = make_base(size, fullscreen);
            open_polkit_prompt(&mut state, 901, 1);
            refresh_scene(&mut state);

            let layout = camera_awareness_layout(&state);
            let shares = portal_indicator_rows(&state);
            assert_eq!(layout.indicators.len(), 2);
            assert_eq!(layout.microphone.len(), 2);
            assert!(layout.panel.is_none());
            assert_eq!(shares.len(), 2);

            let prompt = generation_state(&state).authentication.clone().unwrap();
            let panel = polkit_prompt_layout(&state, &prompt).unwrap().panel;
            for row in &layout.indicators {
                assert_eq!(row.label, "Camera in use");
                assert_eq!(row.details.width, 0);
                assert!(!camera_awareness_claims(&state, centre_of(row.rectangle)));
                assert_eq!(
                    camera_awareness_target_at(&state, centre_of(row.rectangle)),
                    None
                );
                if row.output == prompt.output {
                    assert!(!overlaps(row.rectangle, panel));
                }
            }
            for plate in &layout.microphone {
                assert_eq!(plate.dot, MicrophoneDot::Recording);
                if plate.output == prompt.output {
                    assert!(!overlaps(plate.rectangle, panel));
                }
            }
            for row in &shares {
                assert_eq!(row.label, "Screen sharing in use");
                assert_eq!(row.stop.width, 0);
                assert!(!portal_indicator_claims(&state, centre_of(row.rectangle)));
                if row.output.index(&state) == Some(prompt.output) {
                    assert!(!overlaps(row.rectangle, panel));
                }
            }

            // Every sign's dot on every display is drawn once, after (i.e.
            // front-to-back earlier than) that display's opaque polkit sheet.
            for output_index in 0..state.outputs.len() {
                let sheet_index = state
                    .scene
                    .iter()
                    .position(|element| {
                        element.rectangle == SceneRect::from_logical(state.outputs[output_index])
                            && element.rgba[3] == 255
                    })
                    .expect("polkit opaque sheet");
                let share = shares
                    .iter()
                    .find(|row| row.output.index(&state) == Some(output_index))
                    .expect("share sign on display");
                let camera = layout
                    .indicators
                    .iter()
                    .find(|row| row.output == output_index)
                    .expect("camera sign on display");
                let mic = layout
                    .microphone
                    .iter()
                    .find(|plate| plate.output == output_index)
                    .expect("microphone sign on display");
                for plate in [share.rectangle, camera.rectangle, mic.rectangle] {
                    assert!(
                        front_index_of_sign_dot(&state.scene, plate) < sheet_index,
                        "sign {plate:?} on display {output_index} must come in front of polkit sheet"
                    );
                }
            }
            let lines: Vec<String> = shown_text::shown()
                .lines()
                .iter()
                .map(|line| line.text.to_string())
                .collect();
            assert!(lines
                .iter()
                .all(|l| !l.contains(camera_owner) && !l.contains(share_app)));
        }

        {
            let mut state = make_base(size, true);
            state.display_change = DisplayChange::Pending {
                id: 77,
                remaining_millis: 15_000,
            };
            refresh_scene(&mut state);
            let layout = camera_awareness_layout(&state);
            let shares = portal_indicator_rows(&state);
            assert_eq!(layout.indicators.len(), 2);
            assert!(!layout.microphone.is_empty());
            assert!(layout.panel.is_none());
            assert_eq!(shares.len(), 2);

            for output_index in 0..state.outputs.len() {
                let (panel, _, _) = display_confirmation_layout(state.outputs[output_index]);
                let share = shares
                    .iter()
                    .find(|row| row.output.index(&state) == Some(output_index))
                    .expect("share sign on display");
                let camera = layout
                    .indicators
                    .iter()
                    .find(|row| row.output == output_index)
                    .expect("camera sign on display");
                assert_eq!(camera.label, "Camera in use");
                assert_eq!(camera.details.width, 0);
                assert_eq!(share.label, "Screen sharing in use");
                assert_eq!(share.stop.width, 0);
                assert!(!camera_awareness_claims(
                    &state,
                    centre_of(camera.rectangle)
                ));
                assert!(!portal_indicator_claims(&state, centre_of(share.rectangle)));
                assert!(!overlaps(camera.rectangle, panel));
                assert!(!overlaps(share.rectangle, panel));
                let veil_index = state
                    .scene
                    .iter()
                    .position(|e| {
                        e.rectangle == SceneRect::from_logical(state.outputs[output_index])
                            && e.rgba == display_confirmation_veil_rgba()
                    })
                    .expect("display confirmation veil");
                assert!(front_index_of_sign_dot(&state.scene, share.rectangle) < veil_index);
                assert!(front_index_of_sign_dot(&state.scene, camera.rectangle) < veil_index);
                if let Some(mic) = layout.microphone.iter().find(|p| p.output == output_index) {
                    assert!(!overlaps(mic.rectangle, panel));
                    assert!(front_index_of_sign_dot(&state.scene, mic.rectangle) < veil_index);
                }
            }
        }
    }

    {
        let mut base = make_base(rect(0, 0, 1920, 1080), true);
        let mut snipping = open_snip_on(base.clone());
        refresh_scene(&mut snipping);
        let layout = camera_awareness_layout(&snipping);
        let shares = portal_indicator_rows(&snipping);
        assert_eq!(layout.indicators.len(), 2);
        assert_eq!(layout.microphone.len(), 2);
        assert!(layout.panel.is_none());
        assert_eq!(shares.len(), 2);
        assert_eq!(layout.indicators[0].label, "Camera in use");
        assert_eq!(layout.indicators[0].details.width, 0);
        assert_eq!(shares[0].label, "Screen sharing in use");
        assert_eq!(shares[0].stop.width, 0);
        assert!(!camera_awareness_claims(
            &snipping,
            centre_of(layout.indicators[0].rectangle)
        ));
        assert!(!portal_indicator_claims(
            &snipping,
            centre_of(shares[0].rectangle)
        ));

        reset_portal_indicators();
        update_generation_state(&mut base, |g| {
            g.portal_sessions[0].remote = Some(RemotePortalSession {
                devices: Some(1),
                input: Some(9),
                connected: true,
            });
        });
        synchronize_portal_indicators(&base);
        open_polkit_prompt(&mut base, 902, 2);
        refresh_scene(&mut base);
        let remote_shares = portal_indicator_rows(&base);
        assert_eq!(remote_shares.len(), 2);
        assert_eq!(remote_shares[0].label, "Remote control in use");
        assert_eq!(remote_shares[0].stop.width, 0);
    }

    reset_portal_indicators();
    reset_camera_awareness_view();
    drop(fixture);
    reset_camera_awareness();
}

#[test]
fn program_questions_keep_the_signs_in_front_without_names() {
    let _clock = StableTargetClock::new();
    reset_camera_awareness_view();
    reset_portal_indicators();
    let camera_owner = "SecretCameraOwner";
    let share_app = "secret-share-app";
    let fixture = crate::camera::stand_in(named_running_camera(camera_owner));
    reset_camera_awareness();

    let recording = sound::CaptureActivity {
        known: true,
        microphone_running: 1,
        ..sound::CaptureActivity::default()
    };

    enum QuestionKind {
        Picker,
        CameraConsent,
        BackgroundConsent,
        LauncherConsent,
        Wallpaper,
        ModalPrint,
        ShortcutPrompt,
    }
    let all_kinds = [
        QuestionKind::Picker,
        QuestionKind::CameraConsent,
        QuestionKind::BackgroundConsent,
        QuestionKind::LauncherConsent,
        QuestionKind::Wallpaper,
        QuestionKind::ModalPrint,
        QuestionKind::ShortcutPrompt,
    ];

    let panel_rect = |state: &DesktopState, kind: &QuestionKind| -> Rect {
        match kind {
            QuestionKind::Picker => {
                portal_picker_layout(
                    state,
                    generation_state(state).portal_picker.as_ref().unwrap(),
                )
                .unwrap()
                .panel
            }
            QuestionKind::CameraConsent => camera_consent_layout(state).unwrap().panel,
            QuestionKind::BackgroundConsent => background_consent_layout(state).unwrap().panel,
            QuestionKind::LauncherConsent => launcher_consent_layout(state).unwrap().panel,
            QuestionKind::Wallpaper => {
                portal_wallpaper::card_layout(
                    state,
                    generation_state(state).portal_wallpaper.as_ref().unwrap(),
                )
                .unwrap()
                .panel
            }
            QuestionKind::ModalPrint => {
                print_panel(
                    state,
                    generation_state(state).portal_print.as_ref().unwrap(),
                )
                .unwrap()
                .1
            }
            QuestionKind::ShortcutPrompt => shortcut_prompt_layout(state).unwrap().1,
        }
    };

    for size in [
        rect(0, 0, 1920, 1080),
        rect(0, 0, 1280, 720),
        rect(0, 0, 800, 600),
    ] {
        for kind in &all_kinds {
            reset_portal_indicators();
            let workers = portal_wallpaper::CardTestWorkers::new();
            let _launcher_guard = matches!(kind, QuestionKind::LauncherConsent)
                .then(dynamic_launcher_service::TestLauncherConsent::install);
            let mut state = screen_state(
                Point { x: 100.0, y: 100.0 },
                &[size, rect(size.width, 0, 1280, 720)],
            );
            install_microphone_activity(&state, recording);
            attach_named_portal_share(&mut state, share_app);

            match kind {
                QuestionKind::Picker => add_portal_picker_question(&mut state),
                QuestionKind::CameraConsent => add_camera_consent_question(&mut state, 701),
                QuestionKind::BackgroundConsent => raise_background_question(&mut state),
                QuestionKind::LauncherConsent => {}
                QuestionKind::Wallpaper => add_wallpaper_question(&mut state, &workers),
                QuestionKind::ModalPrint => {
                    let mut req = printing_request();
                    req.modal = true;
                    printing_begin(&mut state, req);
                }
                QuestionKind::ShortcutPrompt => add_shortcut_prompt_question(&mut state),
            }
            refresh_scene(&mut state);

            assert!(program_question_veiled(&state));
            let layout = camera_awareness_layout(&state);
            let shares = portal_indicator_rows(&state);
            assert_eq!(layout.indicators.len(), 2);
            assert_eq!(layout.microphone.len(), 2);
            assert!(layout.panel.is_none());
            assert_eq!(shares.len(), 2);

            assert_eq!(layout.indicators[0].label, "Camera in use");
            assert_eq!(layout.indicators[0].details.width, 0);
            assert_eq!(shares[0].label, "Screen sharing in use");
            assert_eq!(shares[0].stop.width, 0);
            assert!(!camera_awareness_claims(
                &state,
                centre_of(layout.indicators[0].rectangle)
            ));
            assert_eq!(
                camera_awareness_target_at(&state, centre_of(layout.indicators[0].rectangle)),
                None
            );
            assert!(!portal_indicator_claims(
                &state,
                centre_of(shares[0].rectangle)
            ));

            // In front-to-back `state.scene`, the first veil element is the
            // last-painted veil element; every sign dot on every screen must
            // appear once and strictly before it.
            let first_veil = state
                .scene
                .iter()
                .position(|element| element.rgba == portal_veil_rgba())
                .expect("portal veil must be drawn");
            let all_sign_plates: Vec<Rect> = shares
                .iter()
                .map(|row| row.rectangle)
                .chain(layout.indicators.iter().map(|row| row.rectangle))
                .chain(layout.microphone.iter().map(|plate| plate.rectangle))
                .collect();
            assert_eq!(all_sign_plates.len(), 6);
            for plate in &all_sign_plates {
                assert!(front_index_of_sign_dot(&state.scene, *plate) < first_veil);
            }
            if matches!(kind, QuestionKind::Wallpaper) {
                let card = portal_wallpaper::card_layout(
                    &state,
                    generation_state(&state).portal_wallpaper.as_ref().unwrap(),
                )
                .unwrap();
                let preview = state
                    .scene_rasters
                    .iter()
                    .find(|raster| raster.rectangle == SceneRect::from_logical(card.preview))
                    .expect("wallpaper preview raster");
                for plate in &all_sign_plates {
                    assert!(
                        front_index_of_sign_dot(&state.scene, *plate)
                            < usize::try_from(preview.solid_elements_before).unwrap(),
                        "sign must stand in front of wallpaper preview raster"
                    );
                }
            }

            let lines: Vec<String> = shown_text::shown()
                .lines()
                .iter()
                .map(|line| line.text.to_string())
                .collect();
            assert!(lines.iter().any(|l| l == "Camera in use"), "{lines:?}");
            assert!(lines.iter().any(|l| l == "Microphone in use"), "{lines:?}");
            assert!(
                lines.iter().any(|l| l == "Screen sharing in use"),
                "{lines:?}"
            );
            assert!(
                lines
                    .iter()
                    .all(|l| !l.contains(camera_owner) && !l.contains(share_app)),
                "names leaked in front of question: {lines:?}"
            );

            let panel = panel_rect(&state, kind);
            if size.width >= 1280 {
                for plate in [
                    shares[0].rectangle,
                    layout.indicators[0].rectangle,
                    layout.microphone[0].rectangle,
                ] {
                    assert!(
                        !overlaps(plate, panel),
                        "sign {plate:?} meets panel {panel:?} at {}x{}",
                        size.width,
                        size.height
                    );
                }
            } else {
                // On 800x600 signs stand in front of the panel, and a press
                // where they overlap still routes to the question.
                let panel_solid = state
                    .scene
                    .iter()
                    .position(|e| e.rectangle == SceneRect::from_logical(panel))
                    .expect("panel ground solid");
                for plate in [
                    shares[0].rectangle,
                    layout.indicators[0].rectangle,
                    layout.microphone[0].rectangle,
                ] {
                    assert!(front_index_of_sign_dot(&state.scene, plate) < panel_solid);
                }
                if matches!(kind, QuestionKind::Picker) {
                    let picker = generation_state(&state).portal_picker.clone().unwrap();
                    let picker_layout = portal_picker_layout(&state, &picker).unwrap();
                    let sign_rect = [
                        shares[0].rectangle,
                        layout.indicators[0].rectangle,
                        layout.microphone[0].rectangle,
                    ]
                    .into_iter()
                    .find(|plate| overlaps(*plate, picker_layout.confirm))
                    .expect("a sign must overlap the picker grant button on 800x600");
                    let overlap_left = sign_rect.x.max(picker_layout.confirm.x);
                    let overlap_right = sign_rect.right().min(picker_layout.confirm.right());
                    let overlap_top = sign_rect.y.max(picker_layout.confirm.y);
                    let overlap_bottom = sign_rect.bottom().min(picker_layout.confirm.bottom());
                    let overlap_point = Point {
                        x: f64::from(overlap_left + (overlap_right - overlap_left) / 2),
                        y: f64::from(overlap_top + (overlap_bottom - overlap_top) / 2),
                    };
                    assert!(sign_rect.contains(overlap_point));
                    assert!(picker_layout.confirm.contains(overlap_point));
                    assert!(!camera_awareness_claims(&state, overlap_point));
                    assert!(!portal_indicator_claims(&state, overlap_point));
                    state.pointer = overlap_point;
                    assert_eq!(
                        InteractionRoute::of(&state).pointer(),
                        InteractionOwner::PortalConsent
                    );
                    let choice = picker_layout.cards[0].choice.clone();
                    update_generation_state(&mut state, |g| {
                        g.portal_picker.as_mut().unwrap().selected = Some(choice);
                    });
                    settle_portal_question_for_test(&state);
                    let action = handle_portal_pointer_button(
                        &mut state,
                        PRIMARY_POINTER_BUTTON,
                        DesktopPointerButtonState::Pressed,
                    );
                    assert!(action.is_some());
                    assert!(
                        generation_state(&state).portal_picker.is_none(),
                        "press inside sign-covered grant button must approve the picker"
                    );
                }
            }
        }
    }

    // A share that ends while the pointer rests on the fitted sign reads
    // "Screen sharing ended"; a point left of the fitted sign (inside the
    // wider unlocked row) does not hold it.
    {
        reset_portal_indicators();
        let mut state = screen_state(Point { x: 100.0, y: 100.0 }, &[rect(0, 0, 1920, 1080)]);
        install_microphone_activity(&state, recording);
        attach_named_portal_share(&mut state, share_app);
        let unlocked_row = portal_indicator_rows(&state)[0].rectangle;
        add_portal_picker_question(&mut state);
        refresh_scene(&mut state);
        let fitted_row = portal_indicator_rows(&state)[0].rectangle;
        assert!(fitted_row.width < unlocked_row.width);
        state.pointer = centre_of(fitted_row);
        synchronize_portal_indicators(&state);
        state.captures.clear();
        synchronize_portal_indicators(&state);
        refresh_scene(&mut state);
        let rows = portal_indicator_rows(&state);
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].available);
        assert_eq!(rows[0].label, "Screen sharing ended");
        assert_eq!(rows[0].stop.width, 0);

        state.pointer = Point {
            x: f64::from(unlocked_row.x + 8),
            y: f64::from(fitted_row.y + fitted_row.height / 2),
        };
        assert!(!fitted_row.contains(state.pointer));
        assert!(unlocked_row.contains(state.pointer));
        synchronize_portal_indicators(&state);
        assert!(portal_indicator_rows(&state).is_empty());
    }

    // A non-modal print dialog does not veil and leaves plates normal.
    {
        reset_portal_indicators();
        let mut state = screen_state(Point { x: 100.0, y: 100.0 }, &[rect(0, 0, 1920, 1080)]);
        install_microphone_activity(&state, recording);
        attach_named_portal_share(&mut state, share_app);
        let mut req = printing_request();
        req.modal = false;
        printing_begin(&mut state, req);
        refresh_scene(&mut state);
        assert!(!program_question_veiled(&state));
        assert!(state.scene.iter().all(|e| e.rgba != portal_veil_rgba()));
        let layout = camera_awareness_layout(&state);
        let shares = portal_indicator_rows(&state);
        assert!(layout.indicators[0].details.width > 0);
        assert!(shares[0].label.contains(share_app));
        assert!(shares[0].stop.width > 0);
    }

    reset_portal_indicators();
    reset_camera_awareness_view();
    drop(fixture);
    reset_camera_awareness();
}

#[test]
fn program_question_veiled_matches_the_veil() {
    let _clock = StableTargetClock::new();
    let base = || screen_state(Point { x: 100.0, y: 100.0 }, &[rect(0, 0, 1920, 1080)]);

    let check = |state: &mut DesktopState, label: &str| {
        refresh_scene(state);
        let veiled = state.scene.iter().any(|e| e.rgba == portal_veil_rgba());
        assert_eq!(
            program_question_veiled(state),
            veiled,
            "{label}: program_question_veiled must match portal_veil_rgba"
        );
    };

    check(&mut base(), "plain desktop");

    let mut picker = base();
    add_portal_picker_question(&mut picker);
    check(&mut picker, "portal picker");

    let mut cam = base();
    add_camera_consent_question(&mut cam, 710);
    check(&mut cam, "camera consent");

    let mut bg = base();
    raise_background_question(&mut bg);
    check(&mut bg, "background consent");

    {
        let _launcher = dynamic_launcher_service::TestLauncherConsent::install();
        let mut launcher = base();
        check(&mut launcher, "launcher consent");
    }

    {
        let workers = portal_wallpaper::CardTestWorkers::new();
        let mut wallpaper = base();
        add_wallpaper_question(&mut wallpaper, &workers);
        check(&mut wallpaper, "wallpaper card");
    }

    let mut modal_print = base();
    let mut req = printing_request();
    req.modal = true;
    printing_begin(&mut modal_print, req);
    check(&mut modal_print, "modal print");

    let mut non_modal_print = base();
    let mut req = printing_request();
    req.modal = false;
    printing_begin(&mut non_modal_print, req);
    check(&mut non_modal_print, "non-modal print");

    let mut shortcut = base();
    add_shortcut_prompt_question(&mut shortcut);
    check(&mut shortcut, "shortcut prompt");
}

#[test]
fn the_shutdown_question_shows_the_microphone_sign() {
    reset_camera_awareness_view();
    let fixture = crate::camera::stand_in(crate::camera::CameraSnapshot::default());
    reset_camera_awareness();
    let mut state = screen_state(
        Point { x: 100.0, y: 100.0 },
        &[output(), rect(output().width, 0, 1280, 720)],
    );
    install_microphone_activity(
        &state,
        sound::CaptureActivity {
            known: true,
            microphone_running: 1,
            ..sound::CaptureActivity::default()
        },
    );
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    refresh_scene(&mut state);
    let mut state = shutdown_confirmation(state);
    refresh_scene(&mut state);
    let plates = camera_awareness_layout(&state).microphone;
    assert_eq!(plates.len(), 2);
    assert!(plates.iter().all(|p| p.dot == MicrophoneDot::Recording));
    drop(fixture);
    reset_camera_awareness();
}

#[test]
fn after_unlock_the_plates_have_names_and_details_again() {
    reset_camera_awareness_view();
    reset_portal_indicators();
    let owner = "SecretCameraOwner";
    let share_app = "secret-share-app";
    let fixture = crate::camera::stand_in(named_running_camera(owner));
    reset_camera_awareness();

    let state = status_state();
    install_microphone_activity(
        &state,
        sound::CaptureActivity {
            known: true,
            microphone_running: 1,
            ..sound::CaptureActivity::default()
        },
    );
    let (mut locked, _) = super_l(state);
    refresh_scene(&mut locked);
    let locked_layout = camera_awareness_layout(&locked);
    assert_eq!(locked_layout.indicators.len(), 1);
    assert_eq!(locked_layout.indicators[0].label, "Camera in use");
    assert_eq!(locked_layout.indicators[0].details.width, 0);
    assert_eq!(
        camera_awareness_target_at(&locked, centre_of(locked_layout.indicators[0].rectangle)),
        None
    );
    assert!(!camera_awareness_claims(
        &locked,
        centre_of(locked_layout.indicators[0].rectangle)
    ));

    let mut unlocked = locked;
    update_generation_state(&mut unlocked, |g| g.lock = None);
    unlocked.power.lock_required = false;
    refresh_scene(&mut unlocked);
    let unlocked_layout = camera_awareness_layout(&unlocked);
    assert_eq!(unlocked_layout.indicators.len(), 1);
    assert!(unlocked_layout.indicators[0].details.width > 0);
    let center = centre_of(unlocked_layout.indicators[0].rectangle);
    assert_eq!(
        camera_awareness_target_at(&unlocked, center),
        Some(CameraAwarenessTarget::Indicator { output: 0 })
    );
    assert!(camera_awareness_claims(&unlocked, center));
    activate_camera_awareness(&unlocked, CameraAwarenessTarget::Indicator { output: 0 });
    refresh_scene(&mut unlocked);
    let opened = camera_awareness_layout(&unlocked);
    let panel = opened.panel.expect("details panel opens after unlock");
    assert!(panel.rows.iter().any(|row| row.title.contains(owner)));

    reset_camera_awareness_view();
    attach_named_portal_share(&mut unlocked, share_app);
    add_portal_picker_question(&mut unlocked);
    refresh_scene(&mut unlocked);
    let veiled_share = portal_indicator_rows(&unlocked).remove(0);
    assert_eq!(veiled_share.label, "Screen sharing in use");
    assert_eq!(veiled_share.stop.width, 0);
    assert!(!portal_indicator_claims(
        &unlocked,
        centre_of(veiled_share.rectangle)
    ));

    update_generation_state(&mut unlocked, |g| g.portal_picker = None);
    refresh_scene(&mut unlocked);
    let restored_share = portal_indicator_rows(&unlocked).remove(0);
    assert!(
        restored_share.label.contains(share_app),
        "{}",
        restored_share.label
    );
    assert!(restored_share.stop.width > 0);
    let stop_center = centre_of(restored_share.stop);
    assert!(portal_indicator_claims(&unlocked, stop_center));
    unlocked.pointer = stop_center;
    let stop_action = handle_portal_pointer_button(
        &mut unlocked,
        PRIMARY_POINTER_BUTTON,
        DesktopPointerButtonState::Pressed,
    );
    assert!(
        matches!(stop_action, Some(DesktopAction::StopDesktopCapture { .. })),
        "{stop_action:?}"
    );

    reset_portal_indicators();
    reset_camera_awareness_view();
    drop(fixture);
    reset_camera_awareness();
}

#[test]
fn lock_screen_without_signs_keeps_card_area_between_thresholds() {
    reset_camera_awareness_view();
    let fixture = crate::camera::stand_in(crate::camera::CameraSnapshot::default());
    reset_camera_awareness();
    hold_lock_forecast(None);
    hold_lock_cards(vec![PublishedCard {
        id: "threshold-card".into(),
        document: status_document(),
    }]);

    let (base_threshold, one_row_height, margin) = {
        let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
        let row = body_font().line_height + detail_font().line_height + 24;
        (
            row + detail_font().line_height * 2,
            row + detail_font().line_height + 24,
            lock_forecast_margin(),
        )
    };
    assert!(
        base_threshold < one_row_height,
        "test expects lower-layout threshold ({base_threshold}) below one_row_height ({one_row_height})"
    );

    // Find a narrow output height whose free space below the lock prompt falls
    // strictly between the existing lower-layout threshold and `one_row_height`.
    let narrow_output = (300..1000)
        .map(|height| rect(0, 0, 800, height))
        .find(|&candidate| {
            let Some(layout) = lock_layout(candidate) else {
                return false;
            };
            let bottom = layout
                .forecast
                .map_or(layout.messages.bottom(), |card| card.bottom());
            let available = candidate.bottom() - margin - (bottom + margin);
            available >= base_threshold && available < one_row_height
        })
        .expect("narrow lock display between old and trimmed card thresholds");

    let quiet = sound::CaptureActivity {
        known: true,
        ..sound::CaptureActivity::default()
    };
    let recording = sound::CaptureActivity {
        known: true,
        microphone_running: 1,
        ..sound::CaptureActivity::default()
    };

    let state = screen_state(Point { x: 100.0, y: 100.0 }, &[narrow_output]);
    install_microphone_activity(&state, quiet);
    let (mut locked, _) = super_l(state);
    refresh_scene(&mut locked);
    assert!(camera_awareness_layout(&locked).indicators.is_empty());
    assert!(camera_awareness_layout(&locked).microphone.is_empty());
    assert!(
        lock_cards_area(&locked).is_some(),
        "without signs, lock cards keep the existing area between thresholds"
    );

    // Once a privacy sign stands on that same display, trimming applies and
    // hides cards because less than one row fits above the sign.
    install_microphone_activity(&locked, recording);
    refresh_scene(&mut locked);
    assert_eq!(camera_awareness_layout(&locked).microphone.len(), 1);
    assert!(
        lock_cards_area(&locked).is_none(),
        "with a privacy sign, cards hide when less than one row fits above it"
    );

    hold_lock_cards(Vec::new());
    reset_camera_awareness_view();
    drop(fixture);
    reset_camera_awareness();
}

#[test]
fn a_region_snip_starts_and_finishes_over_window_title_bar_controls_and_shell_buttons() {
    let _drafts = no_abandoned_draft();
    let mut base = framed_state();
    // Place the window below the snipping toolbar so its title-bar buttons are exposed.
    base.windows[0].rectangle = rect(200, 300, 600, 400);
    let base = migrate_state(base);
    let output = base.outputs[0];

    for control in [
        TitleControl::Minimize,
        TitleControl::Maximize,
        TitleControl::Close,
    ] {
        let origin = center_of(framed_control(&base, control));
        let hovered = move_pointer(base.clone(), origin);
        assert!(
            shell_button_at(&hovered).is_some(),
            "outside snipping, {control:?} is an interactive shell button"
        );

        let (snipping, action, consumed) = press_key(hovered, MOD_NONE, PRINT_EVDEV_CODE);
        assert_eq!(action, DesktopAction::None);
        assert!(consumed);
        assert!(
            shell_button_at(&snipping).is_none(),
            "while snipping owns the pointer, {control:?} beneath it is not a shell button"
        );

        // Dragging out from the title-bar button starts immediately on press and copies the region.
        let target = pt(origin.x + 120.0, origin.y + 80.0);
        let (pressed, action) = snip_press(snipping.clone(), origin);
        assert_eq!(action, DesktopAction::None);
        assert_eq!(
            snip_state(&pressed).and_then(|snip| snip.drag),
            Some(SnipDrag {
                button: RESIZE_BUTTON,
                origin,
            }),
            "pressing over {control:?} starts the region drag instead of arming the button beneath"
        );
        assert!(SHELL_BUTTONS.with(|buttons| buttons.borrow().armed().is_none()));
        let (moved, _) = pointer_event(pressed, DesktopEvent::PointerMotion { position: target });
        let (released, action) = snip_release(moved, target);
        assert_eq!(
            captured_region(&action),
            snip_drag_rectangle(origin, target, &[output]).expect("valid dragged region"),
            "dragging from {control:?} captures the dragged rectangle"
        );
        assert_eq!(snip_state(&released), None);
        assert!(released.windows[0].presentation.shown);
        assert!(!released.windows[0].presentation.maximized);

        // A slipped click-and-release on the same button drops the drag cleanly without sticking.
        let (pressed, action) = snip_press(snipping, origin);
        assert_eq!(action, DesktopAction::None);
        assert!(snip_state(&pressed).is_some_and(|snip| snip.drag.is_some()));
        let (released, action) = snip_release(pressed, origin);
        assert_eq!(action, DesktopAction::None);
        assert!(
            snip_state(&released).is_some_and(|snip| snip.drag.is_none()),
            "releasing on {control:?} clears the slipped drag rather than replaying a stuck press"
        );
        assert!(released.windows[0].presentation.shown);
        assert!(!released.windows[0].presentation.maximized);
    }

    // Shell bar buttons (Menu button and window chip) underneath must not swallow drags either.
    let menu_origin = center_of(menu_button_rect(ShellOutput::sized(output)));
    let chip_origin = center_of(
        displayed_window_buttons(&base, 0)
            .first()
            .expect("the window has a bar button")
            .hitbox(),
    );
    for (label, origin) in [("menu button", menu_origin), ("window chip", chip_origin)] {
        let hovered = move_pointer(base.clone(), origin);
        assert!(
            shell_button_at(&hovered).is_some(),
            "outside snipping, {label} is an interactive shell button"
        );
        let (snipping, action, consumed) = press_key(hovered, MOD_NONE, PRINT_EVDEV_CODE);
        assert_eq!(action, DesktopAction::None);
        assert!(consumed);
        let target_y = if origin.y < f64::from(output.height) / 2.0 {
            origin.y + 90.0
        } else {
            origin.y - 90.0
        };
        let target = pt(origin.x + 140.0, target_y);
        let (pressed, action) = snip_press(snipping, origin);
        assert_eq!(action, DesktopAction::None);
        assert_eq!(
            snip_state(&pressed).and_then(|snip| snip.drag),
            Some(SnipDrag {
                button: RESIZE_BUTTON,
                origin,
            }),
            "pressing over {label} starts the region drag"
        );
        assert!(SHELL_BUTTONS.with(|buttons| buttons.borrow().armed().is_none()));
        assert!(generation_state(&pressed).bar_drag.is_none());
        let (moved, _) = pointer_event(pressed, DesktopEvent::PointerMotion { position: target });
        let (released, action) = snip_release(moved, target);
        assert_eq!(
            captured_region(&action),
            snip_drag_rectangle(origin, target, &[output]).expect("valid dragged region"),
            "dragging from {label} captures the dragged rectangle"
        );
        assert_eq!(snip_state(&released), None);
        assert!(generation_state(&released).menu_output.is_none());
        assert!(released.windows[0].presentation.shown);
    }
}

#[test]
fn opening_the_snipping_tool_retires_an_armed_shell_button_press() {
    let _drafts = no_abandoned_draft();
    let mut base = framed_state();
    base.windows[0].rectangle = rect(200, 300, 600, 400);
    let base = migrate_state(base);
    let close = center_of(framed_control(&base, TitleControl::Close));

    let (armed, action) = pointer_event(
        base.clone(),
        pointer_down_event(PRIMARY_POINTER_BUTTON, close),
    );
    assert_eq!(action, DesktopAction::None);
    assert!(SHELL_BUTTONS.with(|buttons| buttons.borrow().armed().is_some()));

    let (snipping, action, consumed) = press_key(armed, MOD_NONE, PRINT_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert!(consumed);
    assert!(snip_state(&snipping).is_some());
    assert!(
        SHELL_BUTTONS.with(|buttons| buttons.borrow().armed().is_none()),
        "opening the snipping tool retires any armed underlying shell button press"
    );

    let (released, action) = pointer_event(
        snipping.clone(),
        pointer_up_event(PRIMARY_POINTER_BUTTON, close),
    );
    assert_eq!(action, DesktopAction::None);
    assert!(snip_state(&released).is_some_and(|snip| snip.drag.is_none()));

    // Closing the tool with Escape before releasing also cannot complete the retired press.
    let (closed, action) = snip_key(snipping, ESCAPE_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(snip_state(&closed), None);
    let (_, action) = pointer_event(closed, pointer_up_event(PRIMARY_POINTER_BUTTON, close));
    assert_eq!(action, DesktopAction::None);
}

#[test]
fn every_bar_output_reserves_a_pointer_opaque_bottom_strip() {
    let mut state = click_focus_state();
    state.outputs.push(rect(800, 0, 1024, 768));
    rehome_displays(&mut state);
    let migrated = migrate_state(state.clone());
    for output in migrated.outputs.iter().copied() {
        assert!(
            migrated.scene.iter().any(|element| {
                element.rectangle == SceneRect::from_logical(bar_rect(shell(output)))
                    && element.rgba == bar_rgba()
                    && element.pointer_opaque
            }),
            "output {output:?} must carry a pointer-opaque bar"
        );
    }
    validate_migration(&state, &migrated)
        .expect("the bar scene must pass broker migration validation");
}

#[test]
fn bar_text_stays_pointer_transparent_decoration() {
    let migrated = migrate_state(click_focus_state());
    assert!(
        migrated
            .scene
            .iter()
            .any(|element| element.rgba == text_rgba() && !element.pointer_opaque),
        "label runs must exist and must not claim pointer input themselves"
    );
}

fn evening_time() -> WallClockTime {
    WallClockTime {
        year: 2026,
        month: 8,
        day: 4,
        hour: 17,
        minute: 30,
        second: 59,
    }
}

#[track_caller]
fn evening_tick(state: DesktopState) -> (DesktopState, DesktopAction) {
    pointer_event(
        state,
        DesktopEvent::Clock {
            time: evening_time(),
        },
    )
}

#[test]
fn the_clock_label_pads_every_field_and_keeps_the_full_year() {
    assert_eq!(clock_time_label(evening_time()), "17:30:59");
    assert_eq!(clock_date_label(evening_time()), "04.08.2026");
    assert_eq!(
        clock_time_label(WallClockTime {
            year: 2100,
            month: 12,
            day: 31,
            hour: 0,
            minute: 5,
            second: 60,
        }),
        "00:05:60",
        "single digits pad to two and a leap second passes through"
    );
    assert_eq!(
        clock_date_label(WallClockTime {
            year: 2100,
            month: 12,
            day: 31,
            hour: 0,
            minute: 5,
            second: 60,
        }),
        "31.12.2100",
        "single digits pad to two and the year stays four digits"
    );
    assert_eq!(
        lock_date_label(evening_time()),
        clock_date_label(evening_time()),
        "the lock screen date is the same civil reading as the bar clock"
    );
}

#[test]
fn every_bar_reading_character_is_covered_by_the_body_font() {
    let readings = format!(
        "{}{}{}",
        clock_time_label(CLOCK_LAYOUT_SAMPLE),
        clock_date_label(CLOCK_LAYOUT_SAMPLE),
        frame_rate_label(FRAME_RATE_LAYOUT_SAMPLE)
    );
    for character in readings.chars() {
        assert!(
            shell_font().lookup_glyph_index(character) != 0,
            "bar reading character {character:?} needs a real glyph in the required face"
        );
    }
}

#[test]
fn the_paired_tick_renders_the_clock_and_frame_rate_in_one_scene_change() {
    // Exercise the running desktop after its independent initial device query.
    let _ = settle_mouse();
    let before = migrate_state(click_focus_state());
    let (state, _) = send_event(
        before.clone(),
        DesktopEvent::Clock {
            time: evening_time(),
        },
    );
    // A tick may also dispatch scheduled maintenance; it must still leave
    // rendering to the paired frame report.
    assert_eq!(owned_generation_state(&state).clock, Some(evening_time()));
    assert_eq!(
        state.scene_id, before.scene_id,
        "the clock half of the paired tick keeps the scene the broker is already showing"
    );
    assert_eq!(
        state.scene, before.scene,
        "the clock half must not make every output paint before the frame report arrives"
    );
    validate_migration(&before, &state)
        .expect("the deferred clock reading must pass broker migration validation");

    let staged = state;
    let (state, action) = send_event(
        staged.clone(),
        DesktopEvent::Frames {
            interval_micros: 1_000_000,
            displays: vec![DisplayFrameCount {
                display: "card0-DP-1".to_owned(),
                presented: 60,
            }],
        },
    );
    assert_eq!(action, DesktopAction::None);
    assert_eq!(owned_generation_state(&state).clock, Some(evening_time()));
    assert_eq!(
        owned_generation_state(&state).frame_rates,
        BTreeMap::from([("card0-DP-1".to_owned(), 60)])
    );
    assert_ne!(
        state.scene_id, staged.scene_id,
        "the frame half composes both newly delivered bar readings at once"
    );
    let bar = bar_rect(shell(output()));
    let clock_box = bar_status(shell(output()))
        .clock
        .expect("a full width bar reserves a clock box");
    let clock_rasters = state
        .scene_rasters
        .iter()
        .filter(|element| !element.pointer_opaque && element.rectangle.fits(clock_box))
        .collect::<Vec<_>>();
    assert!(
        !clock_rasters.is_empty(),
        "the delivered time must appear in the bar's clock box"
    );
    let label_width = text_width(detail_font(), &clock_time_label(evening_time()))
        .max(text_width(detail_font(), &clock_date_label(evening_time())));
    let mut top = i32::MAX;
    let mut bottom = i32::MIN;
    for element in &clock_rasters {
        assert!(
            element.rectangle.fits(bar),
            "clock raster {:?} must stay inside the bar",
            element.rectangle
        );
        assert!(
            element.rectangle.x >= units(clock_box.right() - label_width),
            "clock raster {:?} must stay inside the right-aligned label box",
            element.rectangle
        );
        top = top.min(element.rectangle.y);
        bottom = bottom.max(element.rectangle.y + element.rectangle.height);
    }
    assert!(
        bottom - top > units(detail_font().line_height),
        "time over date must occupy two lines inside the clock box, not one; spanned {top}..{bottom}"
    );
    {
        assert!(
            detail_font().line_height * 2 + CLOCK_LINE_GAP + CLOCK_VERTICAL_NUDGE <= bar_height(),
            "the two-line clock block must fit the bar's height with its nudge"
        );
    };
    validate_migration(&staged, &state)
        .expect("the combined bar-reading scene must pass broker migration validation");
}

#[test]
fn frame_rates_scale_counts_by_the_measured_interval() {
    let rate = |interval_micros: u64, presented: u32| {
        frame_rates(
            interval_micros,
            &[DisplayFrameCount {
                display: "card0-DP-1".to_owned(),
                presented,
            }],
        )
        .get("card0-DP-1")
        .copied()
    };
    assert_eq!(rate(1_000_000, 60), Some(60));
    assert_eq!(rate(1_000_000, 0), Some(0));
    // A tick the event loop's own work pushed late covers more than a
    // second, and the frames it counted are spread over exactly that much
    // time rather than over the second the tick aimed at.
    assert_eq!(rate(2_000_000, 60), Some(30));
    assert_eq!(
        rate(1_100_000, 60),
        Some(55),
        "a rate must round to the nearest whole frame rather than toward zero"
    );
    assert!(
        frame_rates(
            0,
            &[DisplayFrameCount {
                display: "card0-DP-1".to_owned(),
                presented: 60,
            }]
        )
        .is_empty(),
        "an interval of no length names no rate rather than dividing by it"
    );
}

#[test]
fn a_frames_event_gives_every_display_its_own_bar_reading() {
    let mut before = click_focus_state();
    before.outputs = vec![rect(0, 0, 1280, 720), rect(1280, 0, 1280, 720)];
    rehome_displays(&mut before);
    let (state, action) = send_event(
        before.clone(),
        DesktopEvent::Frames {
            interval_micros: 1_000_000,
            displays: vec![
                DisplayFrameCount {
                    display: "card0-DP-1".to_owned(),
                    presented: 144,
                },
                DisplayFrameCount {
                    display: "card0-DP-2".to_owned(),
                    presented: 7,
                },
            ],
        },
    );
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        owned_generation_state(&state).frame_rates,
        BTreeMap::from([("card0-DP-1".to_owned(), 144), ("card0-DP-2".to_owned(), 7),])
    );
    // Raster pixels scale readout color by glyph coverage; very faint coverage rounds every shell
    // gray to the same near-black, so faint runs belong to no color and are excluded from both
    // counts.
    let is_frame_rate_raster = |raster: &RasterSceneElement| {
        raster.image.pixels.as_chunks::<4>().0.iter().any(|pixel| {
            (1..=255).any(|coverage| {
                premultiplied_rgba(frame_rate_rgba(), coverage) == *pixel
                    && premultiplied_rgba(text_rgba(), coverage) != *pixel
            })
        })
    };
    let mut placed = 0;
    for (index, rate) in [(0usize, 144u32), (1, 7)] {
        let rectangle = state.outputs[index];
        let readout = bar_status(shell(rectangle))
            .frame_rate
            .expect("a full width bar reserves a frame-rate box");
        let label_width = text_width(body_font(), &frame_rate_label(rate));
        let rasters = state
            .scene_rasters
            .iter()
            .filter(|element| is_frame_rate_raster(element))
            .filter(|element| {
                element.rectangle.x >= units(readout.x)
                    && element.rectangle.x < units(readout.right())
            })
            .collect::<Vec<_>>();
        assert!(
            !rasters.is_empty(),
            "display {index} must show its own rate in its own bar's readout box"
        );
        for element in &rasters {
            assert!(
                element.rectangle.fits(bar_rect(shell(rectangle))),
                "frame-rate raster {:?} must stay inside the bar",
                element.rectangle
            );
            assert!(
                element.rectangle.x >= units(readout.right() - label_width),
                "frame-rate raster {:?} must stay inside the right-aligned label box",
                element.rectangle
            );
        }
        placed += rasters.len();
    }
    assert_eq!(
        placed,
        state
            .scene_rasters
            .iter()
            .filter(|element| is_frame_rate_raster(element))
            .count(),
        "the readout's color must appear nowhere but the readout boxes"
    );
    validate_migration(&before, &state)
        .expect("the frame-rate scene must pass broker migration validation");
}

#[test]
fn a_bar_short_of_room_drops_the_frame_rate_readout_before_the_clock() {
    // Width comes from the reservations themselves to fall 1px short of clearing a readout left of
    // the clock, so a smaller clock face cannot make this fixture roomy enough.
    let controls_width = virtual_desktop_controls_end(shell(output())) - output().x;
    let rectangle = rect(
        0,
        0,
        controls_width
            + 2 * clock_margin()
            + clock_box_width()
            + frame_rate_gap()
            + frame_rate_box_width()
            - 1,
        600,
    );
    let status = bar_status(shell(rectangle));
    assert!(
        status.clock.is_some(),
        "this bar must still be wide enough to carry the reading it keeps"
    );
    assert!(
        status.frame_rate.is_none(),
        "a readout that cannot clear the Menu button must be dropped, not overlapped"
    );
}

#[test]
fn the_status_area_lays_its_boxes_out_right_to_left_without_overlapping() {
    let status = bar_status(shell(output()));
    let readout = status.frame_rate.expect("a full width bar shows a readout");
    let group = status
        .status
        .expect("a full width bar shows the machine's own status")
        .rectangle();
    let tray = status.tray.expect("a full width bar shows the tray");
    let clock = status.clock.expect("a full width bar shows the clock");
    assert!(
        readout.right() <= clock.x,
        "the readout stands beside the clock, both of them at the bar's end"
    );
    assert!(
        group.right() <= readout.x,
        "the status group stands left of the readout"
    );
    assert!(
        tray.right() <= group.x,
        "the tray stands left of the status group"
    );
    assert!(
        clock.right() <= bar_rect(shell(output())).right() - clock_margin(),
        "the clock keeps its margin from the bar's right edge"
    );
    let strip = window_strip(shell(output())).expect("a full width bar carries a window strip");
    assert!(
        strip.right() <= tray.x,
        "window buttons must stop clear of the leftmost box the status area added"
    );
}

/// The frame-rate readout is in the shell's own hierarchy (not swallowed by the bar), opens
/// nothing, and accepts no press.
#[test]
fn the_frame_rate_readout_is_pointed_at_as_a_reading() {
    let mut state = desk_state();
    let readout = bar_status(desk_shell())
        .frame_rate
        .expect("a full width bar shows a readout");
    state.pointer = centre_of(readout);
    let inspection =
        shell_widget_inspection(&state).expect("the shell owns every part of its own bar");
    validate_widget_inspection(&inspection)
        .expect("the shell's own hierarchy passes the picker's validation");
    let node = inspection
        .nodes
        .last()
        .expect("the readout is the deepest level under the pointer");
    assert_eq!(node.label, "Frame rate");
    assert_eq!(node.role, "label");
    assert!(!node.interactive);
    assert_eq!(
        node.region,
        WidgetRegion::logical(readout),
        "the level covers the box the pointer was really over"
    );
    assert!(
        shell_button_at(&state).is_none(),
        "a reading is never pressed"
    );
}

#[test]
fn a_bar_too_narrow_for_the_clock_keeps_only_the_menu_button() {
    let mut state = click_focus_state();
    state.outputs = vec![rect(
        0,
        0,
        menu_button_width() + 2 * clock_margin() + clock_box_width() - 1,
        600,
    )];
    rehome_displays(&mut state);
    state.pointer = Point { x: 10.0, y: 10.0 };
    update_generation_state(&mut state, |generation| {
        generation.clock = Some(evening_time());
    });
    for window in &mut state.windows {
        window.rectangle.width = 100;
        window.rectangle.height = 100;
        window.rectangle.x = 0;
        window.rectangle.y = 0;
    }
    let migrated = migrate_state(state);
    let bar = bar_rect(shell(migrated.outputs[0]));
    assert!(
        !migrated.scene.iter().any(|element| element.rectangle.x
            >= units(bar.x + menu_button_width())
            && element.rectangle.fits(bar)),
        "a clock that cannot clear the Menu button must be dropped, not overlapped"
    );
}

#[test]
fn menu_button_press_toggles_the_menu() {
    let state = open_menu(click_focus_state());
    assert!(state.scene.iter().any(|element| {
        element.rectangle == SceneRect::from_logical(menu_panel_rect(shell(output())))
            && element.rgba == menu_rgba()
            && element.pointer_opaque
    }));
    let button = menu_button_rect(shell(output()));
    let (state, action) = press_at(state, f64::from(button.x) + 2.0, f64::from(button.y) + 2.0);
    assert_eq!(action, DesktopAction::None);
    assert!(
        open_menu_output(&state).is_none(),
        "a second button press must close the menu"
    );
    assert!(!state
        .scene
        .iter()
        .any(|element| element.rgba == menu_rgba()));
}

#[test]
fn the_corner_pixel_hits_the_menu_button() {
    let (state, _) = press_at(click_focus_state(), 0.0, 599.0);
    assert!(
        open_menu_output(&state).is_some(),
        "the bottom-left corner pixel must belong to the Menu button"
    );
}

#[test]
fn menu_launch_entries_open_applications_centered_in_the_work_area() {
    for (application, _) in own_menu_applications() {
        let OwnApplication {
            label,
            application_id,
            width,
            height,
            ..
        } = application;
        let state = open_menu(click_focus_state());
        let position = menu_row_center(label);
        let (state, action) = press_at(state, position.x, position.y);
        assert_eq!(
            action,
            DesktopAction::LaunchApplication {
                image_declaration: None,
                required_executable: None,
                service_context: BTreeMap::new(),
                launch_context: launch_context(0, 1),
                application_id: (*application_id).to_owned(),
                rectangle: centered_in_work_area(shell(output()), *width, *height),
                size: LaunchSize::Desktop,
                parameters: expected_launch_parameters(BTreeMap::new()),
                kept_open_paths: Vec::new(),
                activation_target: LaunchActivationTarget::RegisteredApplication,
                activation_source: LaunchActivationSource::Desktop,
                clipboard_without_focus: false,
                desktop_tools: false,
            }
        );
        assert!(
            open_menu_output(&state).is_none(),
            "activating {label:?} must close the menu"
        );
    }
}

/// Screens too small for the full panel must still yield a dismissible menu and no box the broker
/// refuses to draw; parts shed outside-in: category rail, footer and status line, then the layout
/// if even one row cannot fit.
#[test]
fn a_screen_too_small_for_the_whole_panel_still_gets_a_menu() {
    let mut shrinking = Vec::new();
    for height in [600, 260, 200, 150, 120, 90, 80] {
        for width in [800, 520, 360, 260, 200, 120] {
            let output = rect(0, 0, width, height);
            let Some(layout) = menu_layout(shell(output)) else {
                continue;
            };
            shrinking.push((
                width,
                height,
                layout.rail.is_some(),
                layout.footer.is_some(),
            ));
            let panel = menu_panel_rect(shell(output));
            assert!(rectangle_fits(layout.search, panel));
            assert!(rectangle_fits(layout.list, panel));
            assert!(
                layout.shown >= 1 && !layout.rows.is_empty(),
                "a laid out menu always has room for a row, at {width}x{height}"
            );
            let mut boxes = vec![layout.search, layout.list];
            boxes.extend(layout.rail);
            boxes.extend(layout.footer);
            boxes.extend(layout.status);
            boxes.extend(layout.rows.iter().map(|row| row.rectangle));
            boxes.extend(
                layout
                    .scrollbar
                    .into_iter()
                    .flat_map(|(track, thumb)| [track, thumb]),
            );
            for rectangle in boxes {
                assert!(
                    rectangle.width > 0 && rectangle.height > 0,
                    "{rectangle:?} at {width}x{height} is a box the broker refuses"
                );
                assert!(
                    rectangle_fits(rectangle, panel),
                    "{rectangle:?} reaches outside the panel at {width}x{height}"
                );
            }
        }
    }
    assert!(
        shrinking.iter().any(|(_, _, rail, _)| *rail),
        "the fixture must include a screen wide enough for the rail"
    );
    assert!(
        shrinking.iter().any(|(_, _, rail, _)| !*rail),
        "the rail must be given up on a screen too narrow for it: {shrinking:?}"
    );
    assert!(
        shrinking.iter().any(|(_, _, _, footer)| !*footer),
        "the footer must be given up on a screen too short for it: {shrinking:?}"
    );
}

/// A list of programs a test owns, so that what the menu does to a list
/// never depends on what the machine running the tests has installed.
fn sample_items(count: usize) -> Vec<MenuItem> {
    (0..count)
        .map(|index| MenuItem {
            name: Rc::from(format!("Program {index:02}").as_str()),
            key: Rc::from(format!("program {index:02}").as_str()),
            detail: Rc::from(format!("The {index:02}th thing").as_str()),
            repository: None,
            mark: WindowMark::Art(WindowIcon::Plain),
            search: Rc::from(format!("program {index:02} the {index:02}th thing").as_str()),
            filter: if index % 2 == 0 {
                MenuFilter::Category(0)
            } else {
                MenuFilter::Other
            },
            action: MenuAction::LaunchEntry(index),
            keys: None,
        })
        .collect()
}

fn sample_layout(items: &[MenuItem], session: &MenuSession) -> MenuLayout {
    menu_layout_of(shell(output()), items, session).expect("the menu must lay out on this screen")
}

fn searched(query: &str) -> MenuSession {
    MenuSession {
        editor: Editor::with_text(query.to_owned()),
        ..MenuSession::default()
    }
}

fn type_query(state: DesktopState, query: &str) -> DesktopState {
    query.chars().fold(state, |state, character| {
        let (state, action, consumed) = type_character(state, character);
        assert_eq!(action, DesktopAction::None, "typing starts nothing itself");
        assert!(consumed, "a character typed at the menu is the menu's");
        state
    })
}

fn listed_names() -> Vec<String> {
    let items = menu_items();
    let layout = menu_layout(shell(output())).expect("the menu must lay out on this screen");
    layout
        .matched
        .iter()
        .map(|index| items[*index].name.to_string())
        .collect()
}

/// Typing narrows the list to what answers, and the answer a name begins
/// with comes before one it merely contains.
#[test]
fn typing_narrows_the_list_to_the_programs_that_answer() {
    let state = open_menu(click_focus_state());
    let everything = listed_names();
    assert!(
        everything.iter().any(|name| name == "Mutator"),
        "an unsearched menu lists this generation's own programs: {everything:?}"
    );
    let state = type_query(state, "mutat");
    let answered = listed_names();
    assert_eq!(
        answered.first().map(String::as_str),
        Some("Mutator"),
        "a name beginning with what was typed answers first: {answered:?}"
    );
    assert!(
        answered.len() < everything.len(),
        "a query must leave out what it does not answer"
    );
    let (state, _, consumed) = press_key(state, MOD_NONE, BACKSPACE_EVDEV_CODE);
    assert!(consumed, "editing the field is the menu's own key");
    assert_eq!(menu_session().query(), "muta");
    let (_, _, consumed) = press_key(state, MOD_CTRL, CLEAR_LINE_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(menu_session().query(), "");
    assert_eq!(listed_names(), everything);
}

/// The retired terminal and Files identities contribute no SeedDesk-owned rows
/// now that the repository supplies SeedTerm and File Explorer.
#[test]
fn legacy_terminal_and_files_are_not_hard_coded_into_the_start_menu() {
    let application_ids = menu_items()
        .iter()
        .filter_map(|item| match item.action {
            MenuAction::Launch { application_id, .. } => Some(application_id),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(
        application_ids.contains(&MUTATOR_APPLICATION_ID),
        "the generation-owned tool with no repository app remains in the Start menu"
    );
    assert!(
        application_ids.iter().all(|application_id| !matches!(
            *application_id,
            "terminal" | "terminal-at" | "files" | "file-manager"
        )),
        "retired terminal and Files identities must not regain generation-owned Start-menu rows: \
         {application_ids:?}"
    );
}

fn press_ctrl(state: DesktopState, evdev_code: u32) -> (DesktopState, DesktopAction, bool) {
    press_key(state, MOD_CTRL, evdev_code)
}

fn with_shift(modifiers: ShortcutModifiers) -> ShortcutModifiers {
    ShortcutModifiers {
        shift: true,
        ..modifiers
    }
}

fn with_ctrl(modifiers: ShortcutModifiers) -> ShortcutModifiers {
    ShortcutModifiers {
        ctrl: true,
        ..modifiers
    }
}

fn edit_key(state: DesktopState, modifiers: ShortcutModifiers, evdev_code: u32) -> DesktopState {
    let (state, action, consumed) = press_key(state, modifiers, evdev_code);
    assert_eq!(
        action,
        DesktopAction::None,
        "editing the field starts nothing itself"
    );
    assert!(consumed, "a key that works the field is the menu's own");
    state
}

fn edit_keys(
    state: DesktopState,
    modifiers: ShortcutModifiers,
    evdev_code: u32,
    times: usize,
) -> DesktopState {
    (0..times).fold(state, |state, _| edit_key(state, modifiers, evdev_code))
}

fn field() -> (String, usize, Option<String>) {
    let session = menu_session();
    (
        session.query().to_owned(),
        session.editor.caret(),
        session.editor.selected_text().map(str::to_owned),
    )
}

fn menu_search_x(index: usize) -> f64 {
    let layout = menu_layout(shell(output())).expect("the menu must lay out on this screen");
    let session = menu_session();
    let geometry = menu_text_geometry(&layout, &session.editor);
    let mut stops = geometry
        .line
        .carets
        .iter()
        .map(|stop| f64::from(geometry.origin_x) + f64::from(stop.x))
        .filter(|x| *x >= f64::from(geometry.text.x) && *x <= f64::from(geometry.text.right()))
        .collect::<Vec<_>>();
    stops.sort_by(f64::total_cmp);
    stops.dedup();
    *stops
        .get(index)
        .or_else(|| stops.last())
        .expect("the field has a visible caret stop")
}

fn menu_search_y() -> f64 {
    let layout = menu_layout(shell(output())).expect("the menu must lay out on this screen");
    f64::from(layout.search.y) + f64::from(layout.search.height) / 2.0
}

fn press_menu_search_at(state: DesktopState, index: usize) -> DesktopState {
    let (state, action) = pointer_down_at(state, menu_search_x(index), menu_search_y());
    assert_eq!(
        action,
        DesktopAction::None,
        "a press in a field starts nothing"
    );
    state
}

fn drag_menu_search_to(state: DesktopState, index: usize) -> DesktopState {
    let position = pt(menu_search_x(index), menu_search_y());
    drag_event(state, DesktopEvent::PointerMotion { position })
}

fn release_menu_search(state: DesktopState) -> DesktopState {
    let position = state.pointer;
    drag_event(state, pointer_up_event(RESIZE_BUTTON, position))
}

#[test]
fn the_menu_s_field_is_edited_at_its_caret() {
    let plain = MOD_NONE;
    let state = open_menu(click_focus_state());
    let state = type_query(state, "mtator");
    let state = edit_keys(state, plain, LEFT_EVDEV_CODE, 5);
    assert_eq!(field(), ("mtator".to_owned(), 1, None));
    let (state, _, consumed) = type_character(state, 'u');
    assert!(consumed);
    assert_eq!(
        field(),
        ("mutator".to_owned(), 2, None),
        "a letter typed at the caret lands there, and the caret stays after it"
    );
    assert_eq!(
        listed_names().first().map(String::as_str),
        Some("Mutator"),
        "and the list answers the whole query, not the part before the caret"
    );

    let state = edit_keys(state, with_shift(plain), RIGHT_EVDEV_CODE, 2);
    assert_eq!(
        field(),
        ("mutator".to_owned(), 4, Some("ta".to_owned())),
        "Shift+Right selects the characters the caret walks over"
    );
    let state = edit_key(state, plain, LEFT_EVDEV_CODE);
    assert_eq!(
        field(),
        ("mutator".to_owned(), 2, None),
        "and a plain arrow collapses that selection onto its own edge"
    );

    let state = edit_keys(state, with_shift(plain), RIGHT_EVDEV_CODE, 3);
    let (state, _, _) = type_character(state, 'x');
    assert_eq!(field(), ("muxor".to_owned(), 3, None));

    let state = edit_key(state, with_ctrl(plain), CLEAR_LINE_EVDEV_CODE);
    let state = type_query(state, "one two three");
    let state = edit_key(state, with_ctrl(plain), LEFT_EVDEV_CODE);
    assert_eq!(field().1, "one two ".len(), "Ctrl+Left steps a whole word");
    let state = edit_key(state, with_ctrl(with_shift(plain)), LEFT_EVDEV_CODE);
    assert_eq!(field().2, Some("two ".to_owned()));
    let state = edit_key(state, plain, RIGHT_EVDEV_CODE);
    let state = edit_key(state, with_ctrl(plain), BACKSPACE_EVDEV_CODE);
    assert_eq!(
        field(),
        ("one three".to_owned(), "one ".len(), None),
        "Ctrl+Backspace erases the word before the caret and nothing else"
    );
    let state = edit_key(state, with_ctrl(plain), DELETE_EVDEV_CODE);
    assert_eq!(field(), ("one ".to_owned(), "one ".len(), None));

    let state = edit_key(state, with_ctrl(plain), CLEAR_LINE_EVDEV_CODE);
    let state = type_query(state, "term");
    let state = edit_keys(state, plain, LEFT_EVDEV_CODE, 2);
    let state = edit_key(state, plain, DELETE_EVDEV_CODE);
    assert_eq!(field(), ("tem".to_owned(), 2, None));
    let state = edit_key(state, plain, BACKSPACE_EVDEV_CODE);
    assert_eq!(field(), ("tm".to_owned(), 1, None));

    let state = edit_key(state, with_ctrl(plain), SELECT_ALL_EVDEV_CODE);
    assert_eq!(field().2, Some("tm".to_owned()));
    let (_, _, _) = type_character(state, 'q');
    assert_eq!(field(), ("q".to_owned(), 1, None));
    reset_menu_session();
}

/// Home and End belong to whichever of the two things the panel holds can
/// use them: the list while the field is empty, and the caret once
/// something has been typed into it.
#[test]
fn home_and_end_walk_the_list_until_something_is_typed() {
    let plain = MOD_NONE;
    let state = open_menu(click_focus_state());
    let listed = listed_names().len();
    assert!(listed > 1, "the machine must list more than one program");
    let state = edit_key(state, plain, END_EVDEV_CODE);
    assert_eq!(
        menu_session().selected,
        listed - 1,
        "an empty field has nowhere to put a caret, so End walks the list"
    );
    let state = edit_key(state, plain, HOME_EVDEV_CODE);
    assert_eq!(menu_session().selected, 0);

    let state = type_query(state, "term");
    let state = edit_key(state, plain, HOME_EVDEV_CODE);
    assert_eq!(
        field(),
        ("term".to_owned(), 0, None),
        "a field with something in it is a line with two ends, and they are the caret's"
    );
    let state = edit_key(state, with_shift(plain), END_EVDEV_CODE);
    assert_eq!(field().2, Some("term".to_owned()));
    assert_eq!(
        menu_session().selected,
        0,
        "moving the caret says nothing about which answer is standing"
    );

    // In a field of one line, the ends a document reaches with Ctrl are
    // the ends this line already has.
    let state = edit_key(state, with_ctrl(plain), HOME_EVDEV_CODE);
    assert_eq!(field(), ("term".to_owned(), 0, None));
    let state = edit_key(state, with_ctrl(with_shift(plain)), END_EVDEV_CODE);
    assert_eq!(field().2, Some("term".to_owned()));
    let _ = state;
    reset_menu_session();
}

#[test]
fn the_menu_s_field_takes_a_caret_and_a_selection_from_the_pointer() {
    let _clock = MenuSearchTestClock::new();
    let plain = MOD_NONE;
    let state = open_menu(click_focus_state());
    let state = type_query(state, "web browser");
    // Click cadence is fixture input; rendering/scheduling time is not.
    fix_pointer_clock(seeddesk_core::clock::behaviour());
    let state = press_menu_search_at(state, 4);
    assert_eq!(
        field(),
        ("web browser".to_owned(), 4, None),
        "a press puts the caret on the character it landed on"
    );
    let state = drag_menu_search_to(state, 7);
    assert_eq!(field().2, Some("bro".to_owned()));
    let state = release_menu_search(state);
    assert_eq!(field().2, Some("bro".to_owned()));
    let state = drag_menu_search_to(state, 9);
    assert_eq!(
        field().2,
        Some("bro".to_owned()),
        "a pointer nobody is holding a button on sweeps nothing"
    );

    let state = press_menu_search_at(state, 6);
    let state = press_menu_search_at(state, 6);
    assert_eq!(field().2, Some("browser".to_owned()), "the word under it");
    let state = press_menu_search_at(state, 6);
    assert_eq!(field().2, Some("web browser".to_owned()), "the whole line");
    let state = press_menu_search_at(state, 6);
    assert_eq!(field(), ("web browser".to_owned(), 6, None));

    // Pointer events carry no modifiers; the prior key event supplies Shift state.
    let state = press_menu_search_at(state, 4);
    let state = edit_key(state, with_shift(plain), RIGHT_EVDEV_CODE);
    let state = press_menu_search_at(state, 9);
    assert_eq!(field().2, Some("brows".to_owned()));

    assert_eq!(menu_session().first, 0);
    assert_eq!(menu_session().selected, 0);
    let _ = state;
    forget_pointer_motion();
    reset_menu_session();
}

/// Keep gesture time independent of scene composition and host load, without
/// changing the production interval or bypassing the real pointer route.
struct MenuSearchTestClock(Option<Instant>);

impl MenuSearchTestClock {
    fn new() -> Self {
        Self(
            TEST_MENU_SEARCH_TIME
                .with(|time| time.replace(Some(seeddesk_core::clock::behaviour()))),
        )
    }

    fn advance(&self, elapsed: Duration) {
        TEST_MENU_SEARCH_TIME.with(|time| {
            let mut time = time.borrow_mut();
            *time = Some(time.expect("the test clock is installed") + elapsed);
        });
    }
}

impl Drop for MenuSearchTestClock {
    fn drop(&mut self) {
        TEST_MENU_SEARCH_TIME.with(|time| *time.borrow_mut() = self.0);
    }
}

#[test]
fn menu_search_click_expiry_is_measured_by_the_clock() {
    let clock = MenuSearchTestClock::new();
    let state = type_query(open_menu(click_focus_state()), "web browser");
    let state = press_menu_search_at(state, 6);
    clock.advance(START_SEARCH_PRESS_INTERVAL + Duration::from_millis(1));
    let state = press_menu_search_at(state, 6);
    assert_eq!(
        field().2,
        None,
        "an expired first click cannot select a word"
    );
    clock.advance(START_SEARCH_PRESS_INTERVAL);
    let _state = press_menu_search_at(state, 6);
    assert_eq!(
        field().2,
        Some("browser".to_owned()),
        "the interval boundary remains inclusive"
    );
    reset_menu_session();
}

/// Cut and copy carry the selection when there is one. The whole query is
/// what they carry only when nothing in it is selected, which is the field
/// as it stands with a query just typed into it.
#[test]
fn cut_and_copy_carry_what_is_selected() {
    let plain = MOD_NONE;
    let state = open_menu(click_focus_state());
    let state = type_query(state, "one two");
    let state = edit_key(state, with_ctrl(with_shift(plain)), LEFT_EVDEV_CODE);
    let (state, action, consumed) = press_ctrl(state, COPY_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(action, copy_text_action("two".to_owned()));
    assert_eq!(
        field(),
        ("one two".to_owned(), "one ".len(), Some("two".to_owned())),
        "copying leaves the field and its selection exactly as they were"
    );
    let (state, action, _) = press_ctrl(state, CUT_EVDEV_CODE);
    assert_eq!(action, copy_text_action("two".to_owned()));
    assert_eq!(
        field(),
        ("one ".to_owned(), "one ".len(), None),
        "and cutting takes exactly what it copied"
    );

    let state = type_query(state, "two");
    let state = edit_key(state, with_ctrl(plain), SELECT_ALL_EVDEV_CODE);
    let (state, action, _) = press_ctrl(state, PASTE_EVDEV_CODE);
    let request = asked_paste(&action);
    let state = answer_paste(state, request, Some("term"));
    assert_eq!(field(), ("term".to_owned(), 4, None));
    let _ = state;
    reset_menu_session();
}

fn answer_paste(state: DesktopState, request: u64, text: Option<&str>) -> DesktopState {
    let content = text.map(|text| ClipboardText {
        mime_type: PLAIN_TEXT_MIME_TYPES[0].to_owned(),
        text: text.to_owned(),
    });
    send_event(state, DesktopEvent::ClipboardRead { request, content }).0
}

#[track_caller]
fn asked_paste(action: &DesktopAction) -> u64 {
    let (request, mime_types) = expect_read_clipboard(action);
    assert_eq!(
        mime_types,
        PLAIN_TEXT_MIME_TYPES
            .into_iter()
            .chain(std::iter::once(PICTURE_TEXT_MIME_TYPE))
            .map(str::to_owned)
            .collect::<Vec<_>>()
            .as_slice(),
        "a text-only field prefers real text and opts in to reading a picture"
    );
    assert!(validate_clipboard_read(mime_types).is_ok());
    request
}

/// Cut/copy with no selection carry the whole query; paste is an async round trip where Ctrl+V only
/// requests bytes from the selection owner and updates the field and list once the answer arrives.
#[test]
fn the_menu_s_field_cuts_copies_and_pastes() {
    let state = open_menu(click_focus_state());
    let everything = listed_names();
    // An empty field is nothing to copy, and must not throw away the very
    // selection somebody is about to paste into it.
    let (state, action, consumed) = press_ctrl(state, COPY_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None, "an empty field copies nothing");
    assert!(consumed, "the field still answered the key");

    let state = type_query(state, "muta");
    let (state, action, consumed) = press_ctrl(state, COPY_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(action, copy_text_action("muta".to_owned()));
    let (contents, _) = expect_set_clipboard(&action);
    assert!(validate_clipboard_contents(contents).is_ok());
    assert_eq!(
        contents[0].source,
        ClipboardSource::Text {
            text: "muta".to_owned()
        }
    );
    assert_eq!(
        contents[0].mime_types.as_slice(),
        PLAIN_TEXT_MIME_TYPES.map(str::to_owned).as_slice()
    );
    assert_eq!(
        menu_session().query(),
        "muta",
        "copying leaves the field exactly as it was"
    );

    let (state, action, consumed) = press_ctrl(state, CUT_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(action, copy_text_action("muta".to_owned()));
    assert_eq!(menu_session().query(), "");
    assert_eq!(listed_names(), everything, "and the whole list comes back");

    let (state, action, consumed) = press_ctrl(state, PASTE_EVDEV_CODE);
    assert!(consumed, "Ctrl+V is the field's own key");
    let request = asked_paste(&action);
    assert_eq!(
        menu_session().query(),
        "",
        "a field pastes what came back, not what it asked for"
    );
    let state = answer_paste(state, request, Some("muta"));
    assert_eq!(menu_session().query(), "muta");
    let answered = listed_names();
    assert_eq!(
        answered.first().map(String::as_str),
        Some("Mutator"),
        "a pasted query narrows the list exactly as a typed one does: {answered:?}"
    );
    assert!(answered.len() < everything.len());

    let (state, action, _) = press_ctrl(state, PASTE_EVDEV_CODE);
    let request = asked_paste(&action);
    let state = answer_paste(state, request, Some("tor"));
    assert_eq!(menu_session().query(), "mutator");
    let _ = state;
}

/// Guards against stale clipboard replies writing into the search field: superseded paste requests,
/// empty reads, and replies arriving after the menu closed.
#[test]
fn a_paste_takes_only_the_answer_the_field_is_waiting_for() {
    let state = open_menu(click_focus_state());
    let state = type_query(state, "term");
    let (state, action, _) = press_ctrl(state, PASTE_EVDEV_CODE);
    let superseded = asked_paste(&action);
    let (state, action, _) = press_ctrl(state, PASTE_EVDEV_CODE);
    let awaited = asked_paste(&action);
    assert_ne!(
        superseded, awaited,
        "every read is asked for under a name of its own"
    );
    let state = answer_paste(state, superseded, Some("ignored"));
    assert_eq!(
        menu_session().query(),
        "term",
        "an answer to a paste the field gave up on is not the field's"
    );
    let state = answer_paste(state, awaited, Some("inal"));
    assert_eq!(menu_session().query(), "terminal");

    // A read that found nothing leaves the field exactly as it was, and
    // the field stops waiting: the answer to it is not owed twice.
    let (state, action, _) = press_ctrl(state, PASTE_EVDEV_CODE);
    let request = asked_paste(&action);
    let state = answer_paste(state, request, None);
    assert_eq!(menu_session().query(), "terminal");
    let state = answer_paste(state, request, Some("more"));
    assert_eq!(
        menu_session().query(),
        "terminal",
        "an answer already given cannot be given again"
    );

    let (state, action, _) = press_ctrl(state, PASTE_EVDEV_CODE);
    let request = asked_paste(&action);
    let (state, _, _) = press_key(state, MOD_NONE, ESCAPE_EVDEV_CODE);
    assert!(open_menu_output(&state).is_none(), "the menu must be shut");
    let state = answer_paste(state, request, Some("nothing"));
    assert_eq!(menu_session().query(), "terminal");
    let _ = state;
}

/// Guards against untrusted clipboard payloads: unbounded text would be re-measured every frame,
/// and newlines or control bytes would search for characters no program name holds.
#[test]
fn a_paste_is_bounded_and_printable() {
    let state = open_menu(click_focus_state());
    let (state, action, _) = press_ctrl(state, PASTE_EVDEV_CODE);
    let request = asked_paste(&action);
    let state = answer_paste(state, request, Some("term\ninal\t"));
    assert_eq!(
        menu_session().query(),
        "terminal",
        "a line copied out of a terminal is a query, not an unprintable byte"
    );

    let (state, action, _) = press_ctrl(state, PASTE_EVDEV_CODE);
    let request = asked_paste(&action);
    let state = answer_paste(state, request, Some(&"x".repeat(MAX_MENU_QUERY * 4)));
    assert_eq!(
        menu_session().query().chars().count(),
        MAX_MENU_QUERY,
        "a field holds what it holds, however much is pasted into it"
    );
    let _ = state;
}

/// The field says what it is for while nothing has been typed, shows what
/// has been once something is, and carries a caret throughout — because the
/// menu is taking keys the whole time it stands.
#[test]
fn the_field_says_what_it_is_for_and_then_shows_what_was_typed() {
    let empty = open_menu(click_focus_state());
    let layout = menu_layout(shell(output())).expect("the menu must lay out on this screen");
    let caret = |state: &DesktopState| {
        state
            .scene
            .iter()
            .filter(|element| {
                element.rectangle.fits(layout.search)
                    && element.rgba == text_rgba()
                    && element.rectangle.width
                        == SceneRect::from_logical(rect(0, 0, start_caret_width(), 1)).width
            })
            .count()
    };
    let inked = |state: &DesktopState, rgba: [u8; 4]| {
        state.scene.iter().any(|element| {
            element.rectangle.fits(layout.search)
                && (1..=255).any(|coverage| premultiplied_rgba(rgba, coverage) == element.rgba)
        })
    };
    assert!(
        inked(&empty, start_placeholder_rgba()),
        "an empty field says what it is for"
    );
    assert_eq!(caret(&empty), 1, "and stands a caret in it");
    let typed = type_query(empty, "term");
    assert!(
        !inked(&typed, start_placeholder_rgba()),
        "a field with something in it stops saying what it is for"
    );
    assert!(
        inked(&typed, text_rgba()),
        "and shows the letters instead, in the colour a label is written in"
    );
    assert_eq!(caret(&typed), 1, "with the caret still after them");
    reset_menu_session();
}

#[test]
fn the_field_draws_its_caret_where_it_stands_and_marks_what_is_selected() {
    let plain = MOD_NONE;
    let state = open_menu(click_focus_state());
    let layout = menu_layout(shell(output())).expect("the menu must lay out on this screen");
    // The caret is the field's one solid run of text colour as wide as a
    // caret; everything else drawn in that colour is a letter's coverage.
    let caret_x = |state: &DesktopState| {
        let caret = SceneRect::from_logical(rect(0, 0, start_caret_width(), 1)).width;
        state
            .scene
            .iter()
            .find(|element| {
                element.rectangle.fits(layout.search)
                    && element.rgba == text_rgba()
                    && element.rectangle.width == caret
            })
            .map(|element| element.rectangle.x)
            .expect("the field always stands a caret in itself")
    };
    let selected = |state: &DesktopState| {
        state.scene.iter().any(|element| {
            element.rectangle.fits(layout.search) && element.rgba == menu_hover_rgba()
        })
    };
    let state = type_query(state, "terminal");
    let at_end = caret_x(&state);
    assert!(
        !selected(&state),
        "a query just typed has nothing selected in it"
    );
    let state = edit_key(state, plain, HOME_EVDEV_CODE);
    assert!(
        caret_x(&state) < at_end,
        "a caret walked to the front of the query is drawn at its front"
    );
    let state = edit_key(state, with_ctrl(plain), SELECT_ALL_EVDEV_CODE);
    assert!(
        selected(&state),
        "and what is selected is drawn as selected"
    );
    let state = edit_key(state, plain, RIGHT_EVDEV_CODE);
    assert!(
        !selected(&state),
        "a selection nobody holds any more is drawn no longer"
    );
    assert_eq!(
        caret_x(&state),
        at_end,
        "the collapsed caret stands at the end the selection reached"
    );
    reset_menu_session();
}

#[test]
fn a_search_reaches_a_program_by_what_it_is_for() {
    let items = sample_items(6);
    let session = searched("05th");
    let layout = sample_layout(&items, &session);
    assert_eq!(layout.matched, vec![5]);
    let session = searched("nothing here answers this");
    assert!(sample_layout(&items, &session).matched.is_empty());
}

/// A short prefix like `tr` (e.g. towards `terminal`) must match only word beginnings, not
/// substrings inside unrelated keywords like `metronome`.
#[test]
fn a_short_query_does_not_match_the_middle_of_a_keyword() {
    let items = vec![
        MenuItem {
            name: Rc::from("Terminal"),
            key: Rc::from("terminal"),
            detail: Rc::from("A shell prompt"),
            repository: None,
            mark: WindowMark::Art(WindowIcon::Terminal),
            search: Rc::from("terminal a shell prompt"),
            filter: MenuFilter::Own,
            action: MenuAction::LaunchEntry(0),
            keys: None,
        },
        MenuItem {
            name: Rc::from("Tempo"),
            key: Rc::from("tempo"),
            detail: Rc::from("Keep time with a steady click while you practise"),
            repository: None,
            mark: WindowMark::Art(WindowIcon::Plain),
            search: Rc::from(
                "tempo keep time with a steady click while you practise \
                 metronome beat rhythm click practise",
            ),
            filter: MenuFilter::Catalog,
            action: MenuAction::LaunchCatalog(0),
            keys: None,
        },
    ];
    assert!(
        sample_layout(&items, &searched("tr")).matched.is_empty(),
        "tr must not reach Tempo through the middle of metronome, and terminal has no tr"
    );
    assert!(
        sample_layout(&items, &searched("trminal"))
            .matched
            .is_empty(),
        "a misspelling nothing starts with leaves the list empty"
    );
    assert_eq!(
        sample_layout(&items, &searched("term")).matched,
        vec![0],
        "a name prefix still reaches Terminal"
    );
    assert_eq!(
        sample_layout(&items, &searched("metronome")).matched,
        vec![1],
        "a whole keyword still reaches the program it names"
    );
}

fn focus_timer_menu_item() -> MenuItem {
    MenuItem {
        name: Rc::from("Focus Timer"),
        key: Rc::from("focus timer"),
        detail: Rc::from("Count down one work block"),
        repository: None,
        mark: WindowMark::Art(WindowIcon::Plain),
        search: Rc::from("focus timer count down one work block pomodoro"),
        filter: MenuFilter::Catalog,
        action: MenuAction::LaunchCatalog(0),
        keys: None,
    }
}

/// A heading narrows the list to the programs filed under it, and the rail
/// offers a heading only where a program really stands.
#[test]
fn a_heading_narrows_the_list_to_what_stands_under_it() {
    let mut items = sample_items(6);
    items.push(focus_timer_menu_item());
    let filters = menu_rail_filters(&items);
    assert_eq!(
        filters,
        vec![
            MenuFilter::All,
            MenuFilter::Own,
            MenuFilter::Catalog,
            MenuFilter::Category(0),
            MenuFilter::Other,
            MenuFilter::Shortcuts,
            MenuFilter::Clipboard,
            MenuFilter::Emoji,
        ],
        "a heading nothing is listed under is not offered, except the keyboard \
         shortcuts Super+K and clipboard history Super+V open, which explain an \
         empty heading, and the emoji Super+period opens"
    );
    let session = MenuSession {
        filter: MenuFilter::Other,
        ..MenuSession::default()
    };
    assert_eq!(sample_layout(&items, &session).matched, vec![1, 3, 5]);
    let session = MenuSession {
        filter: MenuFilter::Catalog,
        ..MenuSession::default()
    };
    assert_eq!(
        sample_layout(&items, &session).matched,
        vec![6],
        "My Apps reaches exactly the repository catalog"
    );
}

/// The SeedDesk heading must list both generation-declared apps and asset-repository apps together,
/// not just the subset compiled into the generation.
#[test]
fn the_seeddesk_heading_lists_every_app_seeddesk_brings() {
    let mut items = sample_items(2);
    items.push(MenuItem {
        name: Rc::from("Mutator"),
        key: Rc::from("mutator"),
        detail: Rc::from("Change this desktop while it runs"),
        repository: None,
        mark: WindowMark::Art(WindowIcon::Mutator),
        search: Rc::from("mutator change this desktop while it runs"),
        filter: MenuFilter::Own,
        action: MenuAction::Launch {
            application_id: MUTATOR_APPLICATION_ID,
            width: MUTATOR_WIDTH,
            height: MUTATOR_HEIGHT,
        },
        keys: None,
    });
    items.push(focus_timer_menu_item());
    let session = MenuSession {
        filter: MenuFilter::Own,
        ..MenuSession::default()
    };
    assert_eq!(
        sample_layout(&items, &session).matched,
        vec![2, 3],
        "SeedDesk reaches its declared applications and its repository apps alike"
    );
    let session = MenuSession {
        filter: MenuFilter::Own,
        ..searched("program")
    };
    assert!(
        sample_layout(&items, &session).matched.is_empty(),
        "an installed program is not one of SeedDesk's own"
    );
    assert!(
        menu_rail_filters(&items[3..]).contains(&MenuFilter::Own),
        "a repository app alone is enough for SeedDesk to be worth offering"
    );
}

/// Source groups stay together even when the catalog interleaves titles or
/// search ranks differ. Their rules are drawn outside every clickable row.
#[test]
fn the_seeddesk_category_divides_builtins_from_each_asset_repository() {
    let mut items = sample_items(6);
    for item in &mut items {
        item.filter = MenuFilter::Catalog;
    }
    items[1].filter = MenuFilter::Own;
    items[1].key = Rc::from("base program");
    for index in [0, 3] {
        items[index].repository = Some(Rc::from("garden"));
    }
    for index in [2, 5] {
        items[index].repository = Some(Rc::from("tools"));
    }
    let session = MenuSession {
        filter: MenuFilter::Own,
        ..MenuSession::default()
    };
    let layout = sample_layout(&items, &session);
    assert_eq!(layout.matched, [1, 4, 0, 3, 2, 5]);
    assert_eq!(layout.separators.len(), 2);
    for separator in &layout.separators {
        assert!(SceneRect::from_logical(*separator).fits(layout.list));
        assert!(
            !layout.rows.iter().any(|row| row.rectangle.contains(pt(
                f64::from(separator.x + separator.width / 2),
                f64::from(separator.y)
            ))),
            "a divider must not launch an app"
        );
    }
    for row in &layout.rows {
        assert!(SceneRect::from_logical(row.rectangle).fits(layout.list));
        assert!(SceneRect::from_logical(menu_row_icon_square(row.rectangle)).fits(row.rectangle));
    }
    let (mut solids, mut rasters) = (Vec::new(), Vec::new());
    push_menu_rows(
        &mut SceneLayers {
            solids: &mut solids,
            rasters: &mut rasters,
            images: false,
        },
        OutputGrid::of(&click_focus_state(), 0),
        &layout,
        &items,
        SceneDetail::SOLIDS,
    );
    for separator in &layout.separators {
        assert!(
            solids.iter().any(|element| {
                element.rectangle == SceneRect::from_logical(*separator)
                    && element.rgba == menu_separator_rgba()
            }),
            "each source divider must be rendered"
        );
    }
    let search_layout = sample_layout(
        &items,
        &MenuSession {
            filter: MenuFilter::Own,
            ..searched("program")
        },
    );
    assert_eq!(search_layout.matched, [4, 1, 0, 3, 2, 5]);
    assert_eq!(search_layout.separators.len(), 2);
    let single = sample_layout(
        &items,
        &MenuSession {
            filter: MenuFilter::Own,
            ..searched("program 00")
        },
    );
    assert_eq!(single.matched, [0]);
    assert!(single.separators.is_empty());
    assert!(sample_layout(&items, &MenuSession::default())
        .separators
        .is_empty());

    reset_menu_session();
    update_menu_session(|held| *held = session.clone());
    let short_output = Rect {
        height: 300,
        ..output()
    };
    let expected = layout.matched.clone();
    for (selected, original) in expected.iter().copied().enumerate() {
        let current = menu_layout_of(shell(short_output), &items, &menu_session()).unwrap();
        assert!(current.scrollbar.is_some());
        assert_eq!(current.selected_item(), Some(original));
        assert_eq!(items[original].action, MenuAction::LaunchEntry(original));
        assert!(current.rows.iter().any(|row| row.matched == selected));
        for separator in &current.separators {
            assert!(!current
                .rows
                .iter()
                .any(|row| row.rectangle.contains(center_of(*separator))));
        }
        step_menu_selection(&current, 1);
    }
    let current = menu_layout_of(shell(short_output), &items, &menu_session()).unwrap();
    assert_eq!(current.first, items.len() - current.shown);
    step_menu_scroll(&current, -500);
    let current = menu_layout_of(shell(short_output), &items, &menu_session()).unwrap();
    assert_eq!(current.first, 0);
    assert_eq!(current.rows[0].matched, 0);
    assert_eq!(current.matched, expected);
    reset_menu_session();
}

#[test]
fn a_rows_far_edge_names_its_repository_before_its_keys() {
    let mut item = sample_items(1).remove(0);
    assert_eq!(menu_row_edge_text(&item), None);
    item.keys = Some(Rc::from("Super+K"));
    assert_eq!(
        menu_row_edge_text(&item).map(|text| &**text),
        Some("Super+K")
    );
    item.repository = Some(Rc::from("garden"));
    assert_eq!(
        menu_row_edge_text(&item).map(|text| &**text),
        Some("garden")
    );
}

/// Asset Repository rows show their repository name at the far edge to disambiguate similarly named
/// apps; built-ins omit any label.
#[test]
fn a_repository_apps_row_names_its_repository_at_its_far_edge() {
    let mut items = sample_items(2);
    for item in &mut items {
        item.filter = MenuFilter::Catalog;
    }
    items[0].repository = Some(Rc::from("garden"));
    let session = MenuSession {
        filter: MenuFilter::Own,
        ..MenuSession::default()
    };
    let layout = sample_layout(&items, &session);
    let ((), drawn) = shown_text::recording(|| {
        let (mut solids, mut rasters) = (Vec::new(), Vec::new());
        push_menu_rows(
            &mut SceneLayers {
                solids: &mut solids,
                rasters: &mut rasters,
                images: false,
            },
            OutputGrid::of(&click_focus_state(), 0),
            &layout,
            &items,
            SceneDetail::FULL,
        );
    });
    let lines = shown_text::drawn_lines(&drawn)
        .map(|(_, line)| (line.text.to_string(), line.left, line.baseline))
        .collect::<Vec<_>>();
    let find = |text: &str| {
        let found = lines
            .iter()
            .filter(|(shown, _, _)| shown == text)
            .collect::<Vec<_>>();
        assert_eq!(found.len(), 1, "{text} once in {lines:?}");
        found[0].clone()
    };
    let (_, name_left, name_baseline) = find("Program 00");
    let (_, repository_left, repository_baseline) = find("garden");
    assert!(repository_left > name_left, "{lines:?}");
    assert!(
        (repository_baseline - name_baseline).abs() < START_ROW_ICON_SIZE as f32,
        "the repository stands in its app's own row: {lines:?}"
    );
    find("Program 01");
    assert_eq!(
        lines.len(),
        3,
        "the built-in's row shows its name alone: {lines:?}"
    );
}

/// The wheel moves the list by whole rows and stops at both ends, and the
/// scrollbar says how much of the list is on screen and where it stands.
#[test]
fn the_wheel_walks_the_list_and_stops_at_its_ends() {
    let items = sample_items(40);
    let layout = sample_layout(&items, &MenuSession::default());
    assert!(
        layout.rows.len() < items.len(),
        "the fixture must hold more programs than one screen shows"
    );
    assert_eq!(layout.rows.len(), layout.shown);
    let (track, thumb) = layout.scrollbar.expect("a list that scrolls carries a bar");
    assert_eq!(thumb.y, track.y, "an unscrolled list stands at the top");
    assert!(thumb.height < track.height && thumb.height >= START_SCROLLBAR_MIN_THUMB);

    step_menu_scroll(&layout, 3);
    assert_eq!(menu_session().first, 3);
    let layout = sample_layout(&items, &menu_session());
    assert_eq!(layout.rows.first().map(|row| row.matched), Some(3));

    step_menu_scroll(&layout, 500);
    let layout = sample_layout(&items, &menu_session());
    assert_eq!(layout.first, items.len() - layout.shown);
    let (track, thumb) = layout.scrollbar.expect("a list that scrolls carries a bar");
    assert_eq!(
        thumb.bottom(),
        track.bottom(),
        "a list scrolled to its end stands its thumb at the bar's end"
    );
    step_menu_scroll(&layout, -500);
    assert_eq!(menu_session().first, 0);
    reset_menu_session();
}

/// A screen short enough that the menu shows only a few rows, so the
/// programs any test machine has make a list that scrolls.
fn short_screen_state() -> DesktopState {
    let mut state = click_focus_state();
    state.outputs[0].height = 300;
    rehome_displays(&mut state);
    state
}

fn open_scrolling_menu() -> (DesktopState, MenuLayout) {
    let state = short_screen_state();
    let screen = state.outputs[0];
    let button = menu_button_rect(shell(screen));
    let (state, action) = press_at(state, f64::from(button.x) + 2.0, f64::from(button.y) + 2.0);
    assert_eq!(action, DesktopAction::None);
    assert!(open_menu_output(&state).is_some(), "the menu must be open");
    let layout = scrolling_layout(&state);
    assert!(
        layout.scrollbar.is_some(),
        "a viewport of {} rows must scroll {} programs",
        layout.shown,
        layout.matched.len()
    );
    (state, layout)
}

fn scrolling_layout(state: &DesktopState) -> MenuLayout {
    menu_layout(shell(state.outputs[0])).expect("the menu must lay out on the short screen")
}

fn move_to(state: DesktopState, position: Point) -> DesktopState {
    drag_event(state, DesktopEvent::PointerMotion { position })
}

fn release_button(state: DesktopState, button: u32) -> DesktopState {
    let position = state.pointer;
    drag_event(state, pointer_up_event(button, position))
}

fn thumb_rgba(state: &DesktopState, thumb: Rect) -> Option<[u8; 4]> {
    let rectangle = SceneRect::from_logical(thumb);
    state
        .scene
        .iter()
        .find(|element| element.rectangle == rectangle)
        .map(|element| element.rgba)
}

/// The thumb's travel along the track reads back as the rows the list
/// stands on: the layout's own placement inverted, and held inside the list
/// at both ends.
#[test]
fn the_thumb_s_place_on_the_track_names_the_first_row() {
    let items = sample_items(40);
    let layout = sample_layout(&items, &MenuSession::default());
    let (track, thumb) = layout.scrollbar.expect("forty programs scroll");
    let hidden = items.len() - layout.shown;
    let end = f64::from(track.bottom() - thumb.height);
    assert_eq!(menu_row_at_thumb(&layout, f64::from(track.y)), 0);
    assert_eq!(menu_row_at_thumb(&layout, end), hidden);
    assert_eq!(
        menu_row_at_thumb(&layout, f64::from(track.y) - 500.0),
        0,
        "above the track is the top of the list"
    );
    assert_eq!(
        menu_row_at_thumb(&layout, end + 500.0),
        hidden,
        "below the track is the end of it"
    );
    assert_eq!(
        menu_row_at_thumb(&layout, f64::NAN),
        0,
        "a place that is not one reads as the top"
    );
    // Every place the layout draws the thumb reads back as the row it was
    // drawn for, so a thumb dragged to where it stands moves nothing.
    for first in 0..=hidden {
        let session = MenuSession {
            first,
            ..MenuSession::default()
        };
        let scrolled = sample_layout(&items, &session);
        let (_, thumb) = scrolled.scrollbar.expect("forty programs scroll");
        assert_eq!(
            menu_row_at_thumb(&scrolled, f64::from(thumb.y)),
            first,
            "the thumb drawn for row {first} must read back as it"
        );
    }
    let few = sample_items(3);
    let layout = sample_layout(&few, &MenuSession::default());
    assert!(layout.scrollbar.is_none());
    assert_eq!(menu_row_at_thumb(&layout, 1_000.0), 0);
}

/// The thumb is taken hold of by pressing it, the list follows the drag by
/// height alone and stops at both ends, and the button coming up lets go.
#[test]
fn the_thumb_is_dragged_and_the_list_follows_it() {
    let (state, layout) = open_scrolling_menu();
    let (track, thumb) = layout.scrollbar.expect("the list scrolls");
    let hidden = layout.matched.len() - layout.shown;
    let travel = f64::from(track.height - thumb.height);
    assert!(travel > 0.0, "a thumb that scrolls has room to travel");
    let grip = center_of(thumb);
    let (state, action) = pointer_down_at(state, grip.x, grip.y);
    assert_eq!(
        action,
        DesktopAction::None,
        "taking hold of the thumb starts nothing"
    );
    assert_eq!(
        menu_scroll_drag(),
        Some(MenuScrollDrag {
            button: RESIZE_BUTTON,
            grip: grip.y - f64::from(thumb.y),
        })
    );
    assert_eq!(
        menu_session().first,
        0,
        "a press on the thumb moves the list nowhere by itself"
    );
    assert_eq!(
        thumb_rgba(&state, thumb),
        Some(start_thumb_held_rgba()),
        "a held thumb is lit"
    );

    let state = move_to(state, pt(grip.x, grip.y + travel));
    assert_eq!(
        menu_session().first,
        hidden,
        "the thumb at the track's end stands the list at its end"
    );
    let state = move_to(state, pt(grip.x - 200.0, grip.y + travel * 4.0));
    assert_eq!(
        menu_session().first,
        hidden,
        "past the track's end the thumb stays at the end, however far the pointer drifts"
    );
    let state = move_to(state, grip);
    assert_eq!(
        menu_session().first,
        0,
        "dragged back to where it was taken, the thumb stands the list back at its top"
    );

    let state = move_to(state, pt(grip.x, grip.y + travel / 2.0));
    let midway = menu_session().first;
    assert_eq!(midway, (hidden as f64 / 2.0).round() as usize);
    let state = release_button(state, RESIZE_BUTTON);
    assert_eq!(menu_scroll_drag(), None, "the button up lets the thumb go");
    assert!(
        open_menu_output(&state).is_some(),
        "and the menu is still standing"
    );
    let state = move_to(state, pt(grip.x, grip.y + travel));
    assert_eq!(
        menu_session().first,
        midway,
        "with the button up, the pointer moves the list no further"
    );
    let layout = scrolling_layout(&state);
    let (_, thumb) = layout.scrollbar.expect("the list scrolls");
    assert_eq!(
        thumb_rgba(&state, thumb),
        Some(start_thumb_held_rgba()),
        "the pointer is still on the bar, so the thumb stays lit"
    );
    reset_menu_session();
}

/// The thumb is held by the button that pressed it. Another button coming
/// up leaves it held; a fresh press anywhere in the panel lets it go, so one
/// button down holds one thing.
#[test]
fn the_thumb_is_let_go_by_its_own_button_or_by_the_next_press() {
    let (state, layout) = open_scrolling_menu();
    let (_, thumb) = layout.scrollbar.expect("the list scrolls");
    let grip = center_of(thumb);
    let (state, _) = pointer_down_at(state, grip.x, grip.y);
    assert!(menu_scroll_drag().is_some());
    let state = release_button(state, CONTEXT_MENU_BUTTON);
    assert!(
        menu_scroll_drag().is_some(),
        "another button coming up is not the one holding the thumb"
    );
    let search = center_of(layout.search);
    let (state, _) = pointer_down_at(state, search.x, search.y);
    assert_eq!(
        menu_scroll_drag(),
        None,
        "a press elsewhere in the panel lets a held thumb go"
    );
    let _state = release_button(state, RESIZE_BUTTON);
    reset_menu_session();
}

#[test]
fn a_dragged_thumb_keeps_the_pointer_off_the_rows() {
    let (state, layout) = open_scrolling_menu();
    let (_, thumb) = layout.scrollbar.expect("the list scrolls");
    assert!(
        layout.rows.len() >= 2,
        "the short screen must still show a second row"
    );
    let grip = center_of(thumb);
    let (state, _) = pointer_down_at(state, grip.x, grip.y);
    let over_rows = pt(
        center_of(layout.rows[1].rectangle).x,
        grip.y + f64::from(start_row_height()),
    );
    let state = move_to(state, over_rows);
    let session = menu_session();
    let under = scrolling_layout(&state)
        .rows
        .iter()
        .find(|row| row.rectangle.contains(over_rows))
        .map(|row| row.matched)
        .expect("the pointer is over a row");
    assert_ne!(
        under, session.selected,
        "the row under a dragging pointer is not taken"
    );
    assert_eq!(
        session.selected, session.first,
        "the standing row is only ever pulled along by the scroll"
    );
    let state = release_button(state, RESIZE_BUTTON);
    let _state = move_to(state, over_rows);
    assert_eq!(
        menu_session().selected,
        under,
        "let go, the pointer takes the row it rests on again"
    );
    reset_menu_session();
}

/// A press beside the bar is a press on the bar: in the gap before it and in
/// the panel's padding after it, above the thumb pages the list up and below
/// the thumb pages it down, and the menu stands.
#[test]
fn a_press_in_the_bar_s_reach_pages_the_list() {
    let (state, layout) = open_scrolling_menu();
    let (track, _) = layout.scrollbar.expect("the list scrolls");
    let reach = layout.scrollbar_reach().expect("a bar has a reach");
    assert_eq!(
        reach.x,
        layout.rows[0].rectangle.right(),
        "the reach begins where the rows end"
    );
    assert_eq!(
        reach.right(),
        menu_panel_rect(shell(state.outputs[0])).right(),
        "and runs past the bar to the panel's own edge"
    );
    assert!(reach.x < track.x && reach.right() > track.right());
    let hidden = layout.matched.len() - layout.shown;
    let page = usize::try_from(page_step(&layout)).unwrap();

    // In the gap between the rows and the bar, at the track's foot.
    let (state, action) = press_at(
        state,
        f64::from(track.x) - 2.0,
        f64::from(track.bottom()) - 1.0,
    );
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        menu_session().first,
        page.min(hidden),
        "a press below the thumb pages the list down"
    );
    assert!(open_menu_output(&state).is_some(), "and the menu stands");
    assert_eq!(menu_scroll_drag(), None, "paging takes hold of nothing");

    // In the panel's padding beyond the bar, at the track's head.
    let (state, action) = press_at(state, f64::from(track.right()) + 2.0, f64::from(track.y));
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        menu_session().first,
        0,
        "a press above the thumb pages the list up"
    );
    assert!(open_menu_output(&state).is_some(), "and the menu stands");
    reset_menu_session();
}

/// The thumb lights while the pointer is anywhere in the bar's reach, which
/// is what tells a person the bar is wider than it is drawn.
#[test]
fn the_thumb_lights_while_the_pointer_is_in_the_bar_s_reach() {
    let (state, layout) = open_scrolling_menu();
    let (track, thumb) = layout.scrollbar.expect("the list scrolls");
    assert_eq!(
        thumb_rgba(&state, thumb),
        Some(start_thumb_rgba()),
        "a thumb nobody is pointing at is plain"
    );
    let state = move_to(
        state,
        pt(f64::from(track.right()) + 4.0, f64::from(track.y) + 2.0),
    );
    assert_eq!(
        thumb_rgba(&state, thumb),
        Some(start_thumb_held_rgba()),
        "in the padding beside the bar the thumb lights"
    );
    let state = move_to(state, center_of(layout.rows[0].rectangle));
    assert_eq!(
        thumb_rgba(&state, thumb),
        Some(start_thumb_rgba()),
        "and over a row it is plain again"
    );
    reset_menu_session();
}

/// The bar is described to an inspector at its reach, as a scrollbar, and is
/// not a button: a press on it is answered at once rather than by its
/// release.
#[test]
fn the_scrollbar_is_inspected_at_its_reach() {
    let (mut state, layout) = open_scrolling_menu();
    let (track, _) = layout.scrollbar.expect("the list scrolls");
    let reach = layout.scrollbar_reach().expect("a bar has a reach");
    state.pointer = pt(f64::from(track.x) - 3.0, center_of(reach).y);
    let inspection = shell_widget_inspection(&state).expect("the shell describes the menu");
    let node = inspection
        .nodes
        .last()
        .expect("the menu describes something");
    assert_eq!(
        (node.role.as_str(), node.label.as_str()),
        ("scrollbar", "Scroll programs")
    );
    assert_eq!(node.region, WidgetRegion::logical(reach));
    assert!(node.interactive);
    assert!(
        shell_button_at(&state).is_none(),
        "a scrollbar is worked by the press, not by the release"
    );
    reset_menu_session();
}

#[test]
fn the_arrow_keys_walk_the_list_and_carry_it_into_view() {
    let items = sample_items(40);
    let layout = sample_layout(&items, &MenuSession::default());
    let shown = layout.shown;
    step_menu_selection(&layout, 1);
    assert_eq!(menu_session().selected, 1);
    assert_eq!(
        menu_session().first,
        0,
        "a row already on screen scrolls nothing"
    );

    let mut session = menu_session();
    while session.selected + 1 < shown {
        let layout = sample_layout(&items, &session);
        step_menu_selection(&layout, 1);
        session = menu_session();
        assert_eq!(session.first, 0, "a row already on screen scrolls nothing");
    }
    let layout = sample_layout(&items, &session);
    step_menu_selection(&layout, 1);
    let session = menu_session();
    assert_eq!(session.selected, shown);
    assert_eq!(session.first, 1);
    let layout = sample_layout(&items, &session);
    assert!(
        layout
            .rows
            .iter()
            .any(|row| row.matched == session.selected),
        "the standing row must be one of the rows on screen"
    );

    let layout = sample_layout(&items, &menu_session());
    step_menu_selection(&layout, i64::MAX / 2);
    assert_eq!(menu_session().selected, items.len() - 1);
    assert_eq!(menu_session().first, items.len() - shown);
    let layout = sample_layout(&items, &menu_session());
    step_menu_selection(&layout, i64::MIN / 2);
    assert_eq!(menu_session().selected, 0);
    assert_eq!(menu_session().first, 0);
    reset_menu_session();
}

/// The pointer resting on a row makes that row the standing one, so what a
/// click would start, what the highlight marks, and what the line under the
/// list describes are all one row.
#[test]
fn the_pointer_takes_the_row_it_rests_on() {
    let state = open_menu(click_focus_state());
    let layout = menu_layout(shell(output())).expect("the menu must lay out on this screen");
    let row = *layout
        .rows
        .get(2)
        .expect("this screen shows more than two programs");
    let position = center_of(row.rectangle);
    let state = drag_event(state, DesktopEvent::PointerMotion { position });
    assert_eq!(menu_session().selected, row.matched);
    assert!(
        state.scene.iter().any(|element| element.rectangle
            == SceneRect::from_logical(row.rectangle)
            && element.rgba == menu_hover_rgba()),
        "the row the pointer rests on is the one that is lit"
    );
}

#[test]
fn return_starts_the_standing_program_and_escape_starts_nothing() {
    let state = open_menu(click_focus_state());
    let state = type_query(state, "mutator");
    let (state, action, consumed) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(
        action,
        DesktopAction::LaunchApplication {
            image_declaration: None,
            required_executable: None,
            service_context: BTreeMap::new(),
            launch_context: launch_context(0, 1),
            application_id: MUTATOR_APPLICATION_ID.to_owned(),
            rectangle: centered_in_work_area(shell(output()), MUTATOR_WIDTH, MUTATOR_HEIGHT),
            size: LaunchSize::Desktop,
            parameters: expected_launch_parameters(BTreeMap::new()),
            kept_open_paths: Vec::new(),
            activation_target: LaunchActivationTarget::RegisteredApplication,
            activation_source: LaunchActivationSource::Desktop,
            clipboard_without_focus: false,
            desktop_tools: false,
        }
    );
    assert!(open_menu_output(&state).is_none());

    let state = open_menu(click_focus_state());
    let (state, action, consumed) = press_key(state, MOD_NONE, ESCAPE_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert!(consumed);
    assert!(open_menu_output(&state).is_none());
}

#[test]
fn return_on_a_query_nothing_answers_keeps_the_menu_standing() {
    let state = open_menu(click_focus_state());
    let state = type_query(state, "zzqqxx");
    assert!(listed_names().is_empty());
    let (state, action, consumed) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert!(consumed);
    assert!(open_menu_output(&state).is_some());
}

/// Tab steps the rail, and Shift+Tab steps it back, wrapping at both ends
/// so the whole rail is reachable without the pointer.
#[test]
fn tab_steps_the_category_rail_both_ways() {
    let state = open_menu(click_focus_state());
    let filters = menu_rail_filters(&menu_items());
    assert!(
        filters.len() >= 2,
        "the fixture must offer more than one heading"
    );
    let (state, _, consumed) = press_key(state, MOD_NONE, TAB_EVDEV_CODE);
    assert!(
        consumed,
        "the standing menu answers Tab rather than a client"
    );
    assert_eq!(menu_session().filter, filters[1]);
    let (_, _, consumed) = press_key(state, MOD_SHIFT, TAB_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(menu_session().filter, filters[0]);
}

#[test]
fn a_pending_catalog_wakes_only_its_open_start_menu() {
    let catalog = program::hold_test_catalog();
    let directory = tempfile::tempdir().unwrap();
    seeddesk_atomic_file::write(
        directory.path().join("pending.desktop"),
        "[Desktop Entry]\nType=Application\nName=Pending program\nExec=/bin/sh\n",
    )
    .unwrap();
    let publication = catalog.pending(directory.path());
    let mut state = click_focus_state();
    refresh_scene(&mut state);
    assert_eq!(
        state.wake_after_micros, None,
        "a closed menu never polls its pending catalog"
    );
    // Open without hovering the bar button so wake_after_micros reflects only the pending catalog.
    open_start_menu(&mut state, 0);
    refresh_scene(&mut state);
    assert!(open_menu_output(&state).is_some());
    assert_eq!(state.wake_after_micros, Some(100_000));
    let (state, action, consumed) = press_key(state, MOD_NONE, ESCAPE_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        state.wake_after_micros, None,
        "closing the menu ends its catalog wake immediately"
    );
    publication.publish();
    program::poll_catalog_prefetch();
}

/// A key the menu has no meaning for is not the menu's: it travels on to
/// whatever holds the keyboard, and the shortcuts this desktop has still
/// work with a menu standing open.
#[test]
fn keys_the_menu_has_no_meaning_for_travel_on() {
    let state = open_menu(click_focus_state());
    let (state, action, consumed) = press_key(state, MOD_ALT, TAB_EVDEV_CODE);
    assert_eq!(action, DesktopAction::None);
    assert!(consumed, "Alt+Tab is the window switcher's, not the menu's");
    assert!(
        switcher_state(&state).is_some(),
        "the switcher must still walk the windows with a menu open"
    );
    // And a key nothing at all claims stays the focused window's. Ctrl+B
    // is one: the field answers the combinations that edit a line — cut,
    // copy, paste, and the Ctrl+U erasure — and nothing beyond them.
    let state = open_menu(click_focus_state());
    let (_, action, consumed) = key_event(state, key_press(48).mods(MOD_CTRL).with_text('b'));
    assert_eq!(action, DesktopAction::None);
    assert!(
        !consumed,
        "a combination the menu has no meaning for reaches the window that holds the keyboard"
    );
}

/// What is typed at the menu stays in the process that read it. The state
/// the broker carries keeps exactly the shape every other generation can
/// read, so the desktop this one replaces can always take the session back.
#[test]
fn what_is_typed_at_the_menu_never_travels_in_the_broker_s_state() {
    let state = open_menu(click_focus_state());
    let state = type_query(state, "qwertz");
    assert_eq!(menu_session().query(), "qwertz");
    let encoded =
        serde_json::to_string(&state.generation_state).expect("generation state serializes");
    assert!(
        !encoded.contains("qwertz"),
        "the query reached the state the broker carries: {encoded}"
    );
    serde_json::from_str::<GenerationState>(&encoded)
        .expect("the generation state keeps its declared shape");
}

/// Preserve the calling test thread's caches. Icons are already loaded in
/// this fixture so a failure cannot be attributed to filesystem discovery.
struct MenuRasterFixture {
    items: Option<MenuList>,
    pictures: PictureCache,
}

impl Drop for MenuRasterFixture {
    fn drop(&mut self) {
        MENU_ITEMS.with(|cache| *cache.borrow_mut() = self.items.take());
        PROGRAM_PICTURES.with(|cache| *cache.borrow_mut() = std::mem::take(&mut self.pictures));
        reset_menu_session();
    }
}

fn menu_raster_fixture(scale: u32, programs: usize) -> (DesktopState, MenuRasterFixture) {
    let mut state = scaled_desktop(scale);
    state.outputs = vec![
        rect(0, 0, 1920, 1080),
        rect(1920, 0, 1920, 1080),
        rect(3840, 0, 1966, 823),
    ];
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
    state.pointer = Point { x: 900.0, y: 400.0 };
    // Settle first so thread-local cache adoption does not drop the rows inserted below.
    refresh_scene(&mut state);
    // Adopt quick actions before planting the list so opening Start does not rebuild it.
    adopt_start_quick(&state);
    let (catalog, original) = menu_list();
    let fixture = MenuRasterFixture {
        items: MENU_ITEMS.with(|cache| cache.borrow_mut().take()),
        pictures: PROGRAM_PICTURES.with(|cache| std::mem::take(&mut *cache.borrow_mut())),
    };
    let size = (START_ROW_ICON_SIZE as u32 * scale).div_ceil(100);
    let template = original[0].clone();
    let items = Rc::new(
        (0..programs)
            .map(|index| {
                let mut item = template.clone();
                item.name = Rc::from(format!("Application {index:03} with a descriptive name"));
                item.detail = Rc::from(if index % 2 == 0 {
                    "Short description"
                } else {
                    "A longer description for this program and what it does"
                });
                let name: Rc<str> = Rc::from(format!("seeddesk-menu-fixture-{index}"));
                let picture = Rc::new(ProgramPicture {
                    runs: vec![(
                        rect(0, 0, size as i32, size as i32),
                        [(index % 128) as u8, 80, 120, 255],
                    )],
                    size,
                    image: Default::default(),
                });
                PROGRAM_PICTURES.with(|cache| {
                    cache
                        .borrow_mut()
                        .insert((Rc::clone(&name), size), Some(picture))
                });
                item.mark = WindowMark::Picture(name);
                item
            })
            .collect::<Vec<_>>(),
    );
    MENU_ITEMS.with(|cache| *cache.borrow_mut() = Some((catalog, items)));
    reset_menu_session();
    update_generation_state(&mut state, |generation| generation.menu_output = Some(0));
    refresh_scene(&mut state);
    (state, fixture)
}

/// Guards against thread-local cache pollution from an earlier test whose persistent state
/// (touchpad swipes off) triggers a Start change before first composition.
#[test]
fn rows_put_in_place_survive_caches_another_desktop_left_on_the_thread() {
    let mut earlier = click_focus_state();
    update_persistent_state(&mut earlier, |persistent| {
        persistent.touchpad_gestures.enabled = false;
    });
    settle_menu_catalog(&earlier);
    {
        let (state, _fixture) = menu_raster_fixture(100, 16);
        let layout = menu_layout(shell(state.outputs[0])).unwrap();
        for row in &layout.rows {
            let rasters = state
                .scene_rasters
                .iter()
                .filter(|raster| raster.rectangle.fits(row.rectangle))
                .count();
            assert_eq!(rasters, 2, "row {} lost the rows put in place", row.matched);
        }
    }
    settle_menu_catalog(&click_focus_state());
}

#[test]
fn long_menu_names_keep_cached_images_while_scrolling_at_high_display_scales() {
    for scale in [100, 175, 200, 300, 400] {
        let (mut state, _fixture) = menu_raster_fixture(scale, 128);
        for first in [0, 7, 30, 100, 0] {
            update_menu_session(|session| {
                session.first = first;
                session.selected = first;
            });
            refresh_scene(&mut state);
            let layout = menu_layout(shell(state.outputs[0])).unwrap();
            for row in &layout.rows {
                let rasters = state
                    .scene_rasters
                    .iter()
                    .filter(|raster| raster.rectangle.fits(row.rectangle))
                    .count();
                assert_eq!(
                    rasters, 2,
                    "scale {scale}, row {} must retain its name and icon as images",
                    row.matched
                );
            }
            validate_migration(&state, &state)
                .expect("the complete scene must fit the broker contract");
            let before = state.clone();
            let row = layout.rows[1].rectangle;
            let (_, applied) = broker_round_trip(
                &before,
                pointer_motion(
                    f64::from(row.x + row.width / 2),
                    f64::from(row.y + row.height / 2),
                ),
            );
            // First exchange may send a full scene; prime the splice path before testing
            // transitions.
            let row = layout.rows[0].rectangle;
            let (wire, applied_back) = broker_round_trip(
                &applied,
                pointer_motion(
                    f64::from(row.x + row.width / 2),
                    f64::from(row.y + row.height / 2),
                ),
            );
            assert_eq!(wire.scene.len(), 2, "only the highlight travels as solids");
            assert_eq!(
                wire.scene_rasters.len(),
                1,
                "only the description image travels"
            );
            let (old, new) = repainted_span(&before.scene, &applied.scene);
            assert_eq!(
                (old.len(), new.len()),
                (2, 2),
                "hover must change only the two highlight rectangles at scale {scale}"
            );
            let (old, new) = repainted_span(&before.scene_rasters, &applied.scene_rasters);
            assert_eq!(
                (old.len(), new.len()),
                (1, 1),
                "hover must replace only the description image at scale {scale}"
            );
            state = applied_back;
        }
    }
}

#[test]
fn a_live_start_catalog_settles_before_enter_or_pointer_can_use_its_rows() {
    let _clock = StableTargetClock::new();
    let at = keyboard_now();
    let catalog = program::hold_test_catalog();
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    for (directory, name, category) in [
        (first.path(), "Settle First", "Utility"),
        (second.path(), "Settle Second", "Game"),
    ] {
        seeddesk_atomic_file::write(directory.join("settle.desktop"), format!("[Desktop Entry]\nType=Application\nName={name}\nExec=/bin/sh\nCategories={category};\n")).unwrap();
    }
    let mut state = open_menu(click_focus_state());
    state = type_query(state, "settle");
    assert!(menu_layout(shell(state.outputs[0]))
        .unwrap()
        .matched
        .is_empty());
    catalog.publish(first.path());
    // Enter itself discovers the new catalog. No row in it has been drawn.
    let (next, action, consumed) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    state = next;
    assert!(consumed);
    assert_eq!(action, DesktopAction::None);
    assert!(open_menu_output(&state).is_some());
    let layout = menu_layout(shell(state.outputs[0])).unwrap();
    assert_eq!(layout.matched.len(), 1);
    let row = layout.rows[0].rectangle;
    assert!(state.scene.iter().any(|element| element.rectangle
        == SceneRect::from_logical(layout.list)
        && element.rgba == settling_veil_rgba()));
    state.pointer = stable_target_point(row);
    assert!(
        !shell_widget_inspection(&state)
            .unwrap()
            .nodes
            .last()
            .unwrap()
            .interactive
    );
    let (next, action) = press_in(state, row);
    state = next;
    assert_eq!(action, DesktopAction::None);
    assert!(open_menu_output(&state).is_some());
    let filter = menu_session().filter;
    let rail = layout.rail_rows.last().unwrap().0;
    let (next, action) = press_in(state, rail);
    state = next;
    assert_eq!(action, DesktopAction::None);
    assert_eq!(menu_session().filter, filter);
    state = type_query(state, " ");
    assert_eq!(menu_session().query(), "settle ");
    fix_keyboard_clock(at + Duration::from_millis(499));
    let (next, action, consumed) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    state = next;
    assert!(consumed);
    assert_eq!(action, DesktopAction::None);
    // Another completed scan starts a fresh full interval.
    catalog.publish(second.path());
    refresh_scene(&mut state);
    let (_, items) = menu_list();
    assert!(items
        .iter()
        .any(|item| item.name.as_ref() == "Settle Second"));
    fix_keyboard_clock(at + BAR_SETTLE);
    let (next, action, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    state = next;
    assert_eq!(action, DesktopAction::None);
    fix_keyboard_clock(at + Duration::from_millis(999));
    let (state, action, consumed) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert!(consumed);
    assert!(matches!(action, DesktopAction::LaunchApplication { .. }));
    assert!(open_menu_output(&state).is_none());
    reset_menu_session();
}

#[test]
fn fractional_start_menu_scroll_frames_accumulate_their_travel() {
    let _catalog = hold_catalog(
        (0..40)
            .map(|index| catalog_app(&format!("scroll-{index}"), 400, 300))
            .collect(),
    );
    let (mut state, layout) = open_scrolling_menu();
    state.pointer = center_of(layout.list);
    assert_eq!(menu_session().first, 0);
    for _ in 0..20 {
        let (next, action) = pointer_event(state, DesktopEvent::PointerAxis { vertical: 0.1 });
        assert_eq!(action, DesktopAction::None);
        state = next;
    }
    assert_eq!(
        menu_session().first,
        6,
        "two notches move six rows however they are segmented"
    );
    assert!(menu_session().scroll_remainder.abs() < 1e-12);
    let (state, _) = pointer_event(state, DesktopEvent::PointerAxis { vertical: 0.1 });
    assert!(menu_session().scroll_remainder > 0.0);
    let button = center_of(menu_button_rect(shell(state.outputs[0])));
    let (state, _) = press_at(state, button.x, button.y);
    let (state, _) = press_at(state, button.x, button.y);
    assert!(open_menu_output(&state).is_some());
    assert_eq!(
        menu_session().scroll_remainder,
        0.0,
        "a new menu session has no old travel"
    );
}

#[test]
fn enter_during_a_pending_start_catalog_launches_the_fresh_answer_once() {
    let _ = settle_mouse();
    let _clock = StableTargetClock::new();
    let at = keyboard_now();
    let catalog = program::hold_test_catalog();
    let directory = tempfile::tempdir().unwrap();
    seeddesk_atomic_file::write(
        directory.path().join("submitted.desktop"),
        b"[Desktop Entry]\nType=Application\nName=Submitted Search\nExec=/bin/sh\n",
    )
    .unwrap();
    let mut state = open_menu(click_focus_state());
    let publication = catalog.pending(directory.path());
    state = type_query(state, "submitted");
    assert!(program::catalog_refresh_pending());
    let (next, action, consumed) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    state = next;
    assert!(consumed);
    assert_eq!(action, DesktopAction::None);
    assert!(open_menu_output(&state).is_some());
    publication.publish();
    let (next, action) = evening_tick(state);
    state = next;
    assert_eq!(
        action,
        DesktopAction::None,
        "new rows retain their full settling interval"
    );
    fix_keyboard_clock(at + BAR_SETTLE);
    let (next, action) = evening_tick(state);
    state = next;
    assert_eq!(
        expect_launch(&action).activation_target,
        LaunchActivationTarget::ApplicationId {
            app_id: "submitted".to_owned()
        }
    );
    assert!(open_menu_output(&state).is_none());
    let (_, action) = evening_tick(state);
    assert_eq!(
        action,
        DesktopAction::None,
        "the submitted key is used only once"
    );
    reset_menu_session();
}

#[test]
fn editing_or_closing_a_pending_start_query_cancels_its_submitted_enter() {
    let _ = settle_mouse();
    let _clock = StableTargetClock::new();
    let catalog = program::hold_test_catalog();
    let directory = tempfile::tempdir().unwrap();
    seeddesk_atomic_file::write(
        directory.path().join("submitted.desktop"),
        b"[Desktop Entry]\nType=Application\nName=Submitted Search\nExec=/bin/sh\n",
    )
    .unwrap();
    for close in [false, true] {
        let at = keyboard_now();
        let mut state = open_menu(click_focus_state());
        let publication = catalog.pending(directory.path());
        state = type_query(state, "submitted");
        let (next, action, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
        assert_eq!(action, DesktopAction::None);
        state = if close {
            let (closed, action, _) = press_key(next, MOD_NONE, ESCAPE_EVDEV_CODE);
            assert_eq!(action, DesktopAction::None);
            assert!(open_menu_output(&closed).is_none());
            // A reopened menu is a new search even if its text is identical.
            type_query(open_menu(closed), "submitted")
        } else {
            let changed = type_query(next, "x");
            let (restored, action, _) = press_key(changed, MOD_NONE, BACKSPACE_EVDEV_CODE);
            assert_eq!(action, DesktopAction::None);
            restored
        };
        assert_eq!(menu_session().query(), "submitted");
        publication.publish();
        let (next, action) = pointer_event(state, DesktopEvent::Wake { elapsed_micros: 0 });
        state = next;
        assert_eq!(action, DesktopAction::None);
        fix_keyboard_clock(at + BAR_SETTLE);
        let (next, action) = evening_tick(state);
        state = next;
        assert_eq!(
            action,
            DesktopAction::None,
            "the cancelled request cannot revive"
        );
        assert!(open_menu_output(&state).is_some());
        let (_, action, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
        assert!(
            matches!(action, DesktopAction::LaunchApplication { .. }),
            "a new deliberate Enter still works"
        );
    }
    reset_menu_session();
}

#[test]
fn a_submitted_start_row_keeps_its_identity_when_a_better_match_arrives() {
    submitted_start_identity(false);
}

#[test]
fn a_submitted_start_row_that_disappears_does_not_launch_its_replacement() {
    submitted_start_identity(true);
}

fn submitted_start_identity(remove_original: bool) {
    let _ = settle_mouse();
    let _clock = StableTargetClock::new();
    let at = keyboard_now();
    let catalog = program::hold_test_catalog();
    let directory = tempfile::tempdir().unwrap();
    let original = directory.path().join("original.desktop");
    seeddesk_atomic_file::write(
        &original,
        b"[Desktop Entry]\nType=Application\nName=Original Target\nExec=/bin/sh\n",
    )
    .unwrap();
    catalog.publish(directory.path());
    program::poll_catalog_prefetch();
    let mut state = type_query(open_menu(click_focus_state()), "target");
    fix_keyboard_clock(at + BAR_SETTLE);
    let old_layout = menu_layout(shell(state.outputs[0])).unwrap();
    assert_eq!(
        menu_items()[old_layout.selected_item().unwrap()]
            .name
            .as_ref(),
        "Original Target"
    );
    seeddesk_atomic_file::write(
        directory.path().join("better.desktop"),
        b"[Desktop Entry]\nType=Application\nName=Target\nExec=/bin/sh\n",
    )
    .unwrap();
    if remove_original {
        std::fs::remove_file(original).unwrap();
    }
    let publication = catalog.pending_refresh(directory.path());
    let (next, action, consumed) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    state = next;
    assert!(consumed);
    assert_eq!(action, DesktopAction::None);
    publication.publish();
    let (next, action) = evening_tick(state);
    state = next;
    assert_eq!(action, DesktopAction::None);
    let fresh_layout = menu_layout(shell(state.outputs[0])).unwrap();
    assert_eq!(
        menu_items()[fresh_layout.selected_item().unwrap()]
            .name
            .as_ref(),
        "Target"
    );
    fix_keyboard_clock(at + BAR_SETTLE + BAR_SETTLE);
    let (next, action) = evening_tick(state);
    state = next;
    if remove_original {
        assert_eq!(
            action,
            DesktopAction::None,
            "a removed submitted row never grants its key to another program"
        );
        assert!(open_menu_output(&state).is_some());
    } else {
        assert_eq!(
            expect_launch(&action).activation_target,
            LaunchActivationTarget::ApplicationId {
                app_id: "original".to_owned()
            }
        );
        assert!(open_menu_output(&state).is_none());
    }
    let (_, action) = evening_tick(state);
    assert_eq!(action, DesktopAction::None);
}

#[test]
fn a_pending_system_catalog_keeps_tab_and_known_programs_usable() {
    let _clock = StableTargetClock::new();
    let catalog = program::hold_test_catalog();
    let _repository = hold_catalog(vec![catalog_app("pending-repository", 400, 300)]);
    let directory = tempfile::tempdir().unwrap();
    let _publication = catalog.pending(directory.path());
    let mut state = click_focus_state();
    state.repository_catalog_id = _repository.identity.clone();
    let mut state = open_menu(state);
    let filters = menu_rail_filters(&menu_items());
    let (next, action, consumed) = press_key(state, MOD_NONE, TAB_EVDEV_CODE);
    state = next;
    assert!(consumed);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(menu_session().filter, filters[1]);
    update_menu_session(|session| session.filter = MenuFilter::All);
    let items = menu_items();
    let layout = menu_layout(shell(state.outputs[0])).unwrap();
    for row in &layout.rows {
        let action = items[layout.matched[row.matched]].action;
        if matches!(
            action,
            MenuAction::Launch { .. } | MenuAction::LaunchCatalog(_)
        ) {
            state.pointer = center_of(row.rectangle);
            assert!(
                shell_widget_inspection(&state)
                    .unwrap()
                    .nodes
                    .last()
                    .unwrap()
                    .interactive
            );
            assert!(!menu_action_pending(action));
        }
    }
    let own = items
        .iter()
        .position(|item| matches!(item.action, MenuAction::Launch { .. }))
        .unwrap();
    let repository = items
        .iter()
        .position(|item| matches!(item.action, MenuAction::LaunchCatalog(_)))
        .unwrap();
    assert!(!menu_action_pending(items[own].action));
    assert!(!menu_action_pending(items[repository].action));
    state = type_query(state, "pending-repository");
    let (_, action, consumed) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert!(consumed);
    assert!(
        matches!(action, DesktopAction::LaunchApplication { application_id, .. } if application_id == "pending-repository")
    );
}

/// Guards against retained-scene capacity truncation across three high-DPI displays, which would
/// drop the front-most Start menu text coverage runs.
#[test]
fn every_solid_of_an_open_menu_on_three_scaled_displays_reaches_the_retained_scene() {
    use super::retained_scene::{chrome_paint_order, PaintedChrome};
    let mut state = click_focus_state();
    // A 3840x2160 display at 200%, a 3440x1440 one at 175% and a 1920x1080
    // one at 100%, side by side, in logical pixels.
    state.outputs = vec![
        rect(0, 0, 1920, 1080),
        rect(1920, 0, 1966, 823),
        rect(3886, 0, 1920, 1080),
    ];
    rehome_displays(&mut state);
    for (display, scale_percent) in state.displays.iter_mut().zip([200, 175, 100]) {
        display.scale_percent = scale_percent;
    }
    let mut state = migrate_state(state);
    let button = menu_button_rect(shell(state.outputs[0]));
    let (opened, _) = press_at(
        state.clone(),
        f64::from(button.x) + 2.0,
        f64::from(button.y) + 2.0,
    );
    assert!(open_menu_output(&opened).is_some(), "the menu must be open");
    state = opened;
    super::retained_scene::reset_session();
    refresh_scene(&mut state);
    let visible: Vec<_> = state
        .scene
        .iter()
        .filter(|solid| {
            solid.rectangle.width > 0 && solid.rectangle.height > 0 && solid.rgba[3] > 1
        })
        .collect();
    let front = visible.first().expect("the desktop draws solids");
    let painted = chrome_paint_order(
        &state.scene,
        &state.scene_rasters,
        &state.appearance.gpu_scene.scene_boxes,
        &[],
    );
    let last = painted
        .iter()
        .rev()
        .find_map(|node| match node {
            PaintedChrome::Solid(bounds) => Some(*bounds),
            PaintedChrome::Plate(_) | PaintedChrome::Raster(_) | PaintedChrome::Window(..) => None,
        })
        .expect("the chrome paints solids");
    let unit = SCENE_UNITS_PER_PIXEL as f32;
    let front = (
        front.rectangle.x as f32 / unit,
        front.rectangle.y as f32 / unit,
        front.rectangle.width as f32 / unit,
        front.rectangle.height as f32 / unit,
    );
    assert!(
        last.x <= front.0 + 0.01
            && last.y <= front.1 + 0.01
            && last.x + last.width >= front.0 + front.2 - 0.01
            && last.y + last.height >= front.1 + front.3 - 0.01,
        "the front-most solid {front:?} is not what the retained scene paints last ({last:?}); \
         {} solids, {} visible, {} painted chrome nodes",
        state.scene.len(),
        visible.len(),
        painted.len()
    );

    // What the render daemon decodes carries every one of those runs, and
    // its text runs name no glyph a renderer would have to find.
    let payload = state
        .appearance
        .gpu_scene
        .retained_scene
        .as_ref()
        .expect("the visible retained scene was emitted");
    assert!(payload.is_full_reset);
    let batch = seeddesk_scene::decode_batch(
        &payload.delta_bytes,
        &seeddesk_scene::SceneBudget::default(),
    )
    .expect("the retained scene decodes");
    let mut tree =
        seeddesk_scene::SceneTree::new(seeddesk_scene::SceneId(u64::from(payload.scene_id)));
    tree.apply_batch(batch).expect("the retained scene applies");
    let chrome_runs: usize = tree
        .nodes()
        .values()
        .filter_map(|node| match &node.kind {
            seeddesk_scene::NodeKind::SolidRuns { runs, .. } => Some(runs.len()),
            _ => None,
        })
        .sum();
    let painted_solids = painted
        .iter()
        .filter(|node| matches!(node, PaintedChrome::Solid(_)))
        .count();
    assert!(
        chrome_runs >= painted_solids,
        "{chrome_runs} runs reach the daemon of the {painted_solids} the chrome paints"
    );
    assert!(tree.nodes().values().all(|node| !matches!(
        &node.kind,
        seeddesk_scene::NodeKind::GlyphRun { glyphs, .. } if !glyphs.is_empty()
    )));
}

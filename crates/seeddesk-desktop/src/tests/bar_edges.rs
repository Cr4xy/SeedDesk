fn desk_with_bar(edge: BarEdge) -> DesktopState {
    let mut state = two_desk_state();
    let name = state.displays[0].name.clone();
    update_persistent_state(&mut state, |persistent| {
        persistent.bar_edges.insert(name, edge);
    });
    migrate_state(state)
}

const MOVED_EDGES: [BarEdge; 3] = [BarEdge::Left, BarEdge::Top, BarEdge::Right];

fn bar_boxes(output: ShellOutput) -> Vec<Rect> {
    let status = bar_status(output);
    let mut boxes = vec![menu_button_rect(output)];
    boxes.extend(virtual_desktop_selector(output, output.desktops));
    boxes.extend(window_strip(output));
    boxes.extend(status.recording);
    boxes.extend(status.tray);
    boxes.extend(status.status.map(StatusArea::rectangle));
    boxes.extend(status.frame_rate);
    boxes.extend(status.clock);
    boxes
}

#[test]
fn a_bar_stands_on_the_edge_chosen_for_its_own_display_alone() {
    for edge in MOVED_EDGES {
        let state = desk_with_bar(edge);
        let outputs = shell_outputs(&state);
        assert_eq!(outputs[0].edge, edge);
        assert_eq!(outputs[1].edge, BarEdge::Bottom);
        let bar = bar_rect(outputs[0]);
        let screen = outputs[0].rectangle;
        let area = work_area(outputs[0]);
        let expected = match edge {
            BarEdge::Left => (screen.x, screen.y, bar.right(), screen.y),
            BarEdge::Top => (screen.x, screen.y, screen.x, bar.bottom()),
            BarEdge::Right => (bar.x, screen.y, screen.x, screen.y),
            BarEdge::Bottom => unreachable!(),
        };
        assert_eq!((bar.x, bar.y, area.x, area.y), expected, "{edge:?}");
        assert!(rectangle_intersection(bar, area).is_none());
        assert_eq!(
            area.width * area.height + bar.width * bar.height,
            screen.width * screen.height,
            "a bar takes its strip and nothing else"
        );
        assert!(
            bar.width.min(bar.height) <= bar_height() + window_button_margin() * 3,
            "a column is hardly deeper than a row is tall"
        );
    }
}

#[test]
fn everything_on_a_moved_bar_stands_on_it_once_and_in_the_same_order() {
    for edge in MOVED_EDGES {
        for desktops in [1, 3, 4, VIRTUAL_DESKTOP_COUNT] {
            let mut output = shell_outputs(&desk_with_bar(edge))[0];
            output.desktops = desktops;
            output.recording = true;
            let bar = bar_rect(output);
            let boxes = bar_boxes(output);
            assert_eq!(boxes.len(), 8, "{edge:?} has room for everything");
            for pair in boxes.windows(2) {
                assert!(
                    edge.end(pair[0]) <= edge.start(pair[1]),
                    "{edge:?}, {desktops} desktops: {pair:?} overlap"
                );
            }
            for placed in &boxes {
                assert!(rectangle_fits(*placed, bar), "{edge:?}: {placed:?}");
            }
            let buttons = virtual_desktop_buttons(output, desktops);
            assert_eq!(buttons.len(), desktops);
            for (index, (_, button)) in buttons.iter().enumerate() {
                assert!(rectangle_fits(*button, boxes[1]));
                for (_, other) in &buttons[index + 1..] {
                    assert!(rectangle_intersection(*button, *other).is_none());
                }
            }
        }
    }
}

#[test]
fn a_column_keeps_its_readings_inside_itself_at_every_text_size_and_clock() {
    use seeddesk_ui::appearance::{self as visual, Snapshot, TextSize};
    let _restore = AppearanceGuard::capture();
    for size in TextSize::CHECKED {
        let mut snapshot = Snapshot::default();
        snapshot.preferences.text_size = size;
        visual::adopt(snapshot);
        let output = ShellOutput::sized_on(desk_output(), BarEdge::Left);
        let bar = bar_rect(output);
        for label in [
            "23:59:59",
            "11:59:59 PM",
            "28.12.2000",
            "Wed 28.12.2000",
            "12/28/2000",
            "2000年12月28日",
            "888 fps",
        ] {
            let lines = column_lines(bar_clock_font(), label, side_bar_text_width());
            assert!(!lines.is_empty());
            for line in lines {
                assert!(text_width(bar_clock_font(), &line) <= bar.width, "{line}");
            }
        }
        for button in SystemButton::ALL {
            assert!(button.length(BarEdge::Left) > 0);
        }
        assert!(text_width(detail_font(), "100%") <= bar.width);
        assert!(text_width(detail_font(), "WW") <= bar.width);
    }
}

#[test]
fn a_column_breaks_a_clock_where_a_number_begins() {
    let lines = |label| column_lines(bar_clock_font(), label, side_bar_text_width());
    assert_eq!(lines("23:59:59"), ["23:59", "59"]);
    assert_eq!(lines("23:59"), ["23:59"]);
    assert_eq!(lines("28.12.2000"), ["28.12", "2000"]);
    assert_eq!(lines(""), Vec::<String>::new());
}

#[test]
fn a_column_keeps_its_time_whole_and_fills_a_line_with_the_seconds() {
    use seeddesk_locale::{HourCycle, Preferences, Region};
    use seeddesk_ui::appearance::{self as visual, Snapshot, TextSize};
    let _restore = AppearanceGuard::capture().with_cleanup(forget_locale_cache);
    let regions = std::iter::once(None).chain(Region::ALL.map(Some));
    for (size, region) in TextSize::CHECKED
        .into_iter()
        .flat_map(|size| regions.clone().map(move |region| (size, region)))
    {
        let mut snapshot = Snapshot::default();
        snapshot.preferences.text_size = size;
        visual::adopt(snapshot);
        for cycle in [HourCycle::Twelve, HourCycle::TwentyFour] {
            for (shown, date) in [(true, true), (true, false), (false, true), (false, false)] {
                let mut state = desk_with_bar(BarEdge::Left);
                update_persistent_state(&mut state, |persistent| {
                    persistent.locale = Preferences {
                        region,
                        hour_cycle: Some(cycle),
                        show_seconds: Some(shown),
                        show_date: Some(date),
                        show_weekday: Some(false),
                        ..Preferences::default()
                    };
                });
                let mut tracks = Vec::new();
                let mut boxes = Vec::new();
                for (hour, second) in [(9, 0), (13, 30), (23, 59), (23, 60)] {
                    let time = WallClockTime {
                        hour,
                        second,
                        ..CLOCK_LAYOUT_SAMPLE
                    };
                    update_generation_state(&mut state, |g| g.clock = Some(time));
                    refresh_locale(&state);
                    let output = shell_outputs(&state)[0];
                    let column = bar_status(output).clock.unwrap();
                    let clock = side_clock(time, column);
                    let what = format!("{size:?} {region:?} {cycle:?} {clock:?}");
                    assert!(clock.times[0].ends_with(":59"), "{what}");
                    assert_eq!(
                        clock.times.len(),
                        if cycle == HourCycle::Twelve { 2 } else { 1 },
                        "{what}"
                    );
                    assert_eq!(clock.dates.is_empty(), !date, "{what}");
                    let line = bar_clock_font().line_height;
                    let rows = |lines: &[String]| line * i32::try_from(lines.len()).unwrap();
                    let times_end = clock.times_y + rows(&clock.times);
                    assert_eq!(clock.seconds.is_some(), shown, "{what}");
                    if let Some(seconds) = clock.seconds {
                        assert!(rectangle_fits(seconds.track, column), "{what}");
                        assert!(seconds.track.y > times_end, "{what}");
                        assert!(seconds.track.bottom() < clock.dates_y, "{what}");
                        let expected = match second {
                            0 => 0,
                            30 => seconds.track.width * 30 / 59,
                            _ => seconds.track.width,
                        };
                        assert_eq!(seconds.filled, expected, "{what}");
                        tracks.push(seconds.track);
                    }
                    if date {
                        assert!(clock.dates_y > times_end, "{what}");
                        assert!(
                            clock.dates_y + rows(&clock.dates) <= column.bottom(),
                            "{what}"
                        );
                    }
                    boxes.push(column);
                }
                tracks.dedup();
                boxes.dedup();
                assert_eq!(tracks.len(), usize::from(shown), "no tick moves the line");
                assert_eq!(boxes.len(), 1, "no tick moves the clock");
            }
        }
    }
}

#[test]
fn hiding_the_seconds_takes_their_line_out_of_a_column_s_clock() {
    let mut state = desk_with_bar(BarEdge::Left);
    let drawn = |state: &DesktopState| {
        let mut drawn = state.clone();
        update_generation_state(&mut drawn, |g| g.clock = Some(CLOCK_LAYOUT_SAMPLE));
        refresh_locale(&drawn);
        refresh_scene(&mut drawn);
        let output = shell_outputs(&drawn)[0];
        let column = bar_status(output).clock.unwrap();
        let track = side_clock(CLOCK_LAYOUT_SAMPLE, column)
            .seconds
            .map(|seconds| SceneRect::from_logical(seconds.track));
        let filled = drawn.scene.iter().any(|element| {
            element.rgba == status_level_fill_rgba() && Some(element.rectangle) == track
        });
        (column.height, filled)
    };
    let (shown, line) = drawn(&state);
    assert!(line, "a minute in its last second fills the line");
    update_persistent_state(&mut state, |p| p.locale.show_seconds = Some(false));
    let (hidden, line) = drawn(&state);
    assert!(!line);
    assert!(hidden < shown, "the line's room goes with it");
    assert!(
        locale_bar_wait().is_some(),
        "what stands above the clock moved"
    );
    forget_locale_cache();
}

#[test]
fn every_control_on_a_moved_bar_answers_the_press_it_is_drawn_for() {
    for edge in MOVED_EDGES {
        let mut state = desk_with_bar(edge);
        update_generation_state(&mut state, |generation| {
            generation.clock = Some(CLOCK_LAYOUT_SAMPLE);
        });
        let output = shell_outputs(&state)[0];
        let (menu, _) = press_in(state.clone(), menu_button_rect(output));
        let (_, shown) = open_menu_output(&menu).expect("the Menu button opens the menu");
        let panel = menu_panel_rect(shown);
        assert!(rectangle_fits(panel, clear_of_bar(output)), "{edge:?}");
        assert!(menu_layout(shown).is_some());

        let (_, second) = virtual_desktop_buttons(output, output.desktops)[1];
        let (switched, _) = press_in(state.clone(), second);
        assert_eq!(active_virtual_desktop(&switched), 1, "{edge:?}");

        let StatusArea::Group(group) = bar_status(output).status.expect("a status area") else {
            panic!("a full column carries the whole group");
        };
        let displays = status_button_rects(edge, group, output.status)
            .into_iter()
            .find(|(button, _)| *button == SystemButton::Displays)
            .unwrap()
            .1;
        let (settings, _) = press_in(state.clone(), displays);
        let (_, shown) = settings_output(&settings).expect("the display button opens Settings");
        let layout = settings_layout(shown).unwrap();
        assert!(
            rectangle_fits(layout.panel, clear_of_bar(output)),
            "{edge:?}"
        );
        assert!(
            edge != BarEdge::Left || layout.panel.x == bar_rect(output).right(),
            "the panel stands against the bar it was opened from"
        );

        let clock = bar_status(output).clock.expect("a clock");
        let (calendar, _) = press_in(state.clone(), clock);
        assert!(calendar_output(&calendar).is_some(), "{edge:?}");
        let panel = calendar_layout(output).unwrap().panel;
        assert!(rectangle_fits(panel, clear_of_bar(output)), "{edge:?}");
    }
}

#[test]
fn chips_on_a_column_are_marks_and_are_reached_from_the_edge_of_the_screen() {
    for edge in MOVED_EDGES {
        let mut state = desk_with_bar(edge);
        update_persistent_state(&mut state, |persistent| {
            persistent.full_window_buttons = true
        });
        let output = shell_outputs(&state)[0];
        let buttons = displayed_window_buttons(&state, 0);
        assert!(!buttons.is_empty());
        let screen = output.rectangle;
        for button in &buttons {
            assert!(rectangle_fits(button.rectangle, bar_rect(output)));
            if edge.is_side() {
                assert_eq!(button.rectangle.width, window_button_mark_width());
                assert_eq!(button.rectangle.height, window_button_resting_length(edge));
            }
            let hit = button.hitbox();
            let reaches = match edge {
                BarEdge::Left => hit.x == screen.x,
                BarEdge::Right => hit.right() == screen.right(),
                BarEdge::Top => hit.y == screen.y,
                BarEdge::Bottom => hit.bottom() == screen.bottom(),
            };
            assert!(reaches, "{edge:?}: {hit:?}");
        }
    }
}

#[test]
fn a_column_names_the_program_under_the_pointer_beside_itself() {
    for edge in [BarEdge::Left, BarEdge::Right] {
        let state = desk_with_bar(edge);
        let output = shell_outputs(&state)[0];
        let chip = displayed_window_buttons(&state, 0).remove(0);
        let state = move_to(state, centre_of(chip.rectangle));
        let (index, tip) = status_tip_layout(&state).expect("a chip in a column is named");
        assert_eq!(index, 0);
        assert_eq!(tip.text, chip.entry.label.as_ref());
        assert!(rectangle_fits(tip.panel, clear_of_bar(output)));
    }
    let state = desk_with_bar(BarEdge::Top);
    let chip = displayed_window_buttons(&state, 0).remove(0);
    let state = move_to(state, centre_of(chip.rectangle));
    assert!(
        status_tip_layout(&state).is_none(),
        "a chip in a row carries its own name"
    );
}

#[test]
fn a_window_list_opens_away_from_the_edge_and_is_reached_without_closing() {
    for edge in MOVED_EDGES {
        let mut state = grouped_desk();
        let name = state.displays[0].name.clone();
        update_persistent_state(&mut state, |persistent| {
            persistent.bar_edges.insert(name, edge);
        });
        let state = migrate_state(state);
        let output = shell_outputs(&state)[0];
        let chip = displayed_window_buttons(&state, 0)
            .into_iter()
            .find(|button| button.entry.windows.len() > 1)
            .unwrap()
            .rectangle;
        let state = move_to(state, centre_of(chip));
        let (_, list) = open_window_list(&state).expect("the chip opens its list");
        assert!(rectangle_fits(list.panel, clear_of_bar(output)), "{edge:?}");
        assert!(list.bridge.width > 0 && list.bridge.height > 0);
        let state = move_to(state, centre_of(list.bridge));
        assert!(
            open_window_list(&state).is_some(),
            "{edge:?}: crossing the bar"
        );
        let state = move_to(state, centre_of(list.rows[0].rectangle));
        assert!(open_window_list(&state).is_some(), "{edge:?}: on the list");
    }
}

#[test]
fn a_packed_column_scrolls_along_itself() {
    for edge in MOVED_EDGES {
        let mut state = desk_with_bar(edge);
        state.windows = (1..=80)
            .map(|id| window_at(id, &format!("program-{id}")))
            .collect();
        let state = migrate_state(state);
        let view = displayed_bar_projection(&state, 0).unwrap();
        let (track, thumb) = view.scrollbar.expect("eighty programs do not fit");
        assert!(rectangle_fits(thumb, track));
        assert!(rectangle_fits(track, bar_rect(shell_outputs(&state)[0])));
        assert!(edge.length(thumb) < edge.length(track));
        let mut scrolled = move_to(state, centre_of(view.strip));
        assert!(scroll_window_bar(&mut scrolled, 2.0));
        assert!(displayed_bar_projection(&scrolled, 0).unwrap().first > 0);
    }
}

#[test]
fn settings_moves_one_displays_bar_and_keeps_it_when_the_trial_is_kept() {
    let state = select_display(open_settings_panel(two_desk_state()), 1);
    let layout = settings_layout(desk_shell()).unwrap();
    let (back, _, forward) = stepper_boxes(layout.bar_edge);
    let mut state = state;
    for (arrow, edge) in [
        (back, BarEdge::Right),
        (back, BarEdge::Top),
        (back, BarEdge::Left),
        (back, BarEdge::Bottom),
        (forward, BarEdge::Left),
        (forward, BarEdge::Top),
        (forward, BarEdge::Right),
        (forward, BarEdge::Bottom),
        (back, BarEdge::Right),
    ] {
        state = press_in(state, arrow).0;
        assert_eq!(
            pending(&state)[1].bar_edge,
            edge,
            "the arrows go around the display"
        );
    }
    assert_eq!(pending(&state)[0].bar_edge, BarEdge::Bottom);
    assert_eq!(
        shell_outputs(&state)[1].edge,
        BarEdge::Bottom,
        "not applied yet"
    );
    let before = state.persistent_state.clone();
    let name = state.displays[1].name.clone();
    let (mut state, action) = press_in(state, layout.apply);
    let DesktopAction::ConfigureDisplays {
        persistent_state, ..
    } = action
    else {
        panic!("Apply must begin a trial");
    };
    assert_eq!(
        state.persistent_state, before,
        "nothing is saved until it is kept"
    );
    state.display_change = DisplayChange::Pending {
        id: 7,
        remaining_millis: 15_000,
    };
    assert_eq!(shell_outputs(&state)[0].edge, BarEdge::Bottom);
    assert_eq!(
        shell_outputs(&state)[1].edge,
        BarEdge::Right,
        "the trial shows it"
    );
    state.display_change = DisplayChange::Idle;
    assert_eq!(
        shell_outputs(&state)[1].edge,
        BarEdge::Bottom,
        "reverting restores it"
    );
    state.persistent_state = persistent_state.into();
    assert_eq!(shell_outputs(&state)[1].edge, BarEdge::Right);
    assert_eq!(
        owned_persistent_state(&state).bar_edges,
        BTreeMap::from([(name, BarEdge::Right)])
    );
}

#[test]
fn a_bar_back_at_the_foot_of_its_display_is_not_stored() {
    let state = desk_with_bar(BarEdge::Top);
    let mut settings = open_settings(&state, 0).unwrap();
    assert_eq!(settings.displays[0].bar_edge, BarEdge::Top);
    settings.displays[0].bar_edge = BarEdge::Bottom;
    assert!(pending_bar_edges(&state, &settings).is_empty());
    let mut away = state;
    update_persistent_state(&mut away, |persistent| {
        persistent
            .bar_edges
            .insert("card9-DP-9".to_owned(), BarEdge::Left);
    });
    assert_eq!(
        pending_bar_edges(&away, &settings),
        BTreeMap::from([("card9-DP-9".to_owned(), BarEdge::Left)]),
        "an unplugged display keeps its own choice"
    );
}

#[test]
fn a_display_too_narrow_for_settings_beside_a_column_keeps_its_bar_at_the_foot() {
    let narrow = rect(0, 0, 480, 640);
    for edge in [BarEdge::Left, BarEdge::Right] {
        let output = ShellOutput::sized_on(narrow, edge);
        assert_eq!(output.edge, BarEdge::Bottom);
        assert!(settings_layout(output).is_some());
    }
    let mut state = two_desk_state();
    state.outputs[1] = narrow;
    state.outputs[1].x = 1920;
    rehome_displays(&mut state);
    let state = migrate_state(state);
    let settings = open_settings(&state, 1).unwrap();
    assert_eq!(
        settings.displays[1].bar_edge_choices(),
        [BarEdge::Bottom, BarEdge::Top]
    );
    for forward in [false, true] {
        assert_eq!(
            stepped_bar_edge(settings.displays[1], forward),
            Some(BarEdge::Top),
            "both arrows reach the one other edge"
        );
    }
}

#[test]
fn settings_stays_in_reach_wherever_a_supported_displays_bar_stands() {
    for (width, height) in [
        (640, 480),
        (480, 640),
        (800, 600),
        (1080, 1920),
        (1920, 1080),
    ] {
        for edge in BarEdge::ALL {
            let output = ShellOutput::sized_on(rect(0, 0, width, height), edge);
            let layout = settings_layout(output)
                .unwrap_or_else(|| panic!("{width}x{height} {edge:?} loses Settings"));
            assert!(rectangle_fits(layout.panel, clear_of_bar(output)));
            assert!(rectangle_fits(layout.bar_edge, layout.panel));
            assert!(bar_status(output).clock.is_some());
            assert!(
                bar_status(output).tray.is_some(),
                "{width}x{height} {edge:?}"
            );
            assert!(
                bar_status(output).status.is_some(),
                "{width}x{height} {edge:?}"
            );
        }
    }
}

#[test]
fn windows_step_clear_of_a_bar_that_moved_and_go_back_when_it_does() {
    let mut state = two_desk_state();
    let area = work_area(shell_outputs(&state)[0]);
    state.windows[0].rectangle = rect(0, 0, 400, 300);
    let half = DividedArea::even(area)
        .slot(WindowSlot {
            column: SlotBand::First,
            row: SlotBand::Whole,
        })
        .unwrap();
    let mut tall = state.windows[0].clone();
    tall.id = 91;
    tall.rectangle = half;
    let mut filled = state.windows[0].clone();
    filled.id = 92;
    filled.rectangle = area;
    filled.presentation.maximized = true;
    let mut elsewhere = state.windows[0].clone();
    elsewhere.id = 93;
    elsewhere.rectangle.x = 2000;
    state.windows.extend([tall, filled, elsewhere]);
    let state = migrate_state(state);
    let name = state.displays[0].name.clone();
    for edge in MOVED_EDGES {
        let mut moved = state.clone();
        update_persistent_state(&mut moved, |persistent| {
            persistent.bar_edges.insert(name.clone(), edge);
        });
        let moved = migrate_state(moved);
        let output = shell_outputs(&moved)[0];
        let (bar, new) = (bar_rect(output), work_area(output));
        let place = |state: &DesktopState, id: u64| {
            state
                .windows
                .iter()
                .find(|window| window.id == id)
                .unwrap()
                .rectangle
        };
        let free = place(&moved, state.windows[0].id);
        assert!(
            rectangle_intersection(free, bar).is_none(),
            "{edge:?}: {free:?}"
        );
        assert_eq!((free.width, free.height), (400, 300));
        assert_eq!(
            Some(place(&moved, 91)),
            DividedArea::even(new).slot(WindowSlot {
                column: SlotBand::First,
                row: SlotBand::Whole,
            }),
            "a half stays a half"
        );
        assert_eq!(
            place(&moved, 92),
            new,
            "a maximized window fills the new area"
        );
        assert_eq!(
            place(&moved, 93),
            place(&state, 93),
            "the other display's stays"
        );

        let mut back = moved;
        update_persistent_state(&mut back, |persistent| persistent.bar_edges.clear());
        let back = migrate_state(back);
        assert_eq!(place(&back, 91), half);
        assert_eq!(place(&back, 92), area);
        assert!(owned_generation_state(&back).settled_bar_edges.is_empty());
    }
}

#[test]
fn a_dragged_window_keeps_its_title_bar_below_a_bar_at_the_top() {
    let mut state = desk_with_bar(BarEdge::Top);
    let bar = bar_rect(shell_outputs(&state)[0]);
    state.windows[0].rectangle = rect(300, 300, 400, 300);
    let window = state.windows[0].id;
    update_generation_state(&mut state, |generation| {
        generation.drag = Some(WindowDrag {
            drag_id: None,
            window,
            button: PRIMARY_POINTER_BUTTON,
            offset_x: 100.0,
            offset_y: 0.0,
        });
    });
    state.pointer = Point { x: 500.0, y: 10.0 };
    continue_window_drag(&mut state);
    assert_eq!(state.windows[0].rectangle.y, bar.bottom());
    assert_eq!(state.windows[0].rectangle.x, 400);
    state.pointer = Point { x: 500.0, y: 200.0 };
    continue_window_drag(&mut state);
    assert_eq!(state.windows[0].rectangle.y, 200);
}

#[test]
fn a_new_window_opens_clear_of_a_bar_at_the_top() {
    let state = desk_with_bar(BarEdge::Top);
    let placed = application_placement(
        Point { x: 500.0, y: 500.0 },
        &sized_outputs(&state),
        4000,
        4000,
    )
    .unwrap();
    assert_eq!(placed, work_area(shell_outputs(&state)[0]));
}

#[test]
fn a_column_says_what_became_of_a_recording_beside_itself() {
    let mut state = desk_with_bar(BarEdge::Left);
    update_generation_state(&mut state, |generation| {
        generation.recording_notice = Some(RecordingNotice {
            path: None,
            audio_lost: Vec::new(),
            reason: None,
            seconds: RECORDING_NOTICE_SECONDS,
        });
    });
    let output = shell_outputs(&state)[0];
    assert!(bar_status(output).recording.is_some());
    let notes = side_recording_notes(&state);
    assert_eq!(
        notes.len(),
        1,
        "the row on the other display says it itself"
    );
    let (index, note) = &notes[0];
    assert_eq!(*index, 0);
    assert_eq!(note.text, RecordingReadout::Failed.label());
    assert!(rectangle_fits(note.panel, clear_of_bar(output)));
}

#[test]
fn every_edge_draws_its_bar_and_its_panels() {
    let _clock = StableTargetClock::new();
    for edge in BarEdge::ALL {
        let name = format!("{edge:?}").to_lowercase();
        let mut state = grouped_desk();
        let display = state.displays[0].name.clone();
        update_persistent_state(&mut state, |persistent| {
            persistent.bar_edges.insert(display, edge);
        });
        update_generation_state(&mut state, |generation| {
            generation.clock = Some(CLOCK_LAYOUT_SAMPLE);
        });
        let mut state = migrate_state(state);
        let _ = refresh_status(&state);
        let output = shell_outputs(&state)[0];
        assert_eq!(output.edge, edge);
        let keep = |state: &DesktopState, what: &str| {
            let mut state = state.clone();
            let _ = advance_motion(&mut state, SETTLED_TRANSITIONS_MICROS);
            refresh_scene(&mut state);
            style_gallery::keep_scene(&state, &format!("bar-{name}-{what}"));
        };
        keep(&state, "still");
        let bar = bar_rect(output);
        let inner = match edge {
            BarEdge::Bottom => BarEdge::Top,
            BarEdge::Left => BarEdge::Right,
            BarEdge::Top => BarEdge::Bottom,
            BarEdge::Right => BarEdge::Left,
        };
        let line = SceneRect::from_logical(inner.strip(bar, edge_width()));
        let mut drawn = state.clone();
        refresh_scene(&mut drawn);
        assert!(
            drawn
                .scene
                .iter()
                .any(|element| element.rgba == bar_edge_rgba() && element.rectangle == line),
            "{edge:?} outlines the side that meets the windows"
        );
        let chip = displayed_window_buttons(&state, 0).remove(0);
        state = move_to(state, centre_of(chip.rectangle));
        keep(&state, "window-list");
        let (menu, _) = press_in(state.clone(), menu_button_rect(output));
        keep(&menu, "menu");
        let clock = bar_status(output).clock.unwrap();
        let (calendar, _) = press_in(state.clone(), clock);
        keep(&calendar, "calendar");
        let mut settings = state.clone();
        update_generation_state(&mut settings, |generation| {
            generation.bar_open = None;
        });
        let opened = open_settings(&settings, 0);
        update_generation_state(&mut settings, |generation| generation.settings = opened);
        settings.pointer = Point { x: 900.0, y: 300.0 };
        keep(&settings, "settings");
    }
}

#[test]
fn a_bar_carrying_everything_is_drawn_on_every_edge() {
    use seeddesk_ui::appearance::{self as visual, Snapshot, TextSize};
    let _restore = AppearanceGuard::capture();
    let _clock = StableTargetClock::new();
    for size in TextSize::CHECKED {
        let mut snapshot = Snapshot::default();
        snapshot.preferences.text_size = size;
        visual::adopt(snapshot);
        for edge in BarEdge::ALL {
            let mut state = status_state();
            state.power.battery_percent = Some(84);
            state.power.on_battery = Some(true);
            let display = state.displays[0].name.clone();
            let frame_rates = BTreeMap::from([(display.clone(), 144)]);
            update_persistent_state(&mut state, |persistent| {
                persistent.bar_edges.insert(display, edge);
                persistent.desktop_count = Some(VIRTUAL_DESKTOP_COUNT as u8);
            });
            update_generation_state(&mut state, |generation| {
                generation.clock = Some(CLOCK_LAYOUT_SAMPLE);
                generation.frame_rates = frame_rates;
                generation.recording = Some(Recording {
                    audio_lost: Vec::new(),
                    capture: 7,
                    output: 0,
                    path: "recording".into(),
                    region: Some(desk_output()),
                    source: DesktopCaptureSource::DesktopRegion {
                        region: desk_output(),
                    },
                    quality: RecordingQuality::Balanced,
                    scale_percent: 100,
                    width: 100,
                    height: 100,
                    frames_per_second: 30,
                    microphone: Some("microphone".into()),
                    system: None,
                    finalizing: false,
                    stop_reason: None,
                });
            });
            let mut state = migrate_state(state);
            with_bluetooth(&state);
            let _ = advance_motion(&mut state, SETTLED_TRANSITIONS_MICROS);
            fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
            refresh_scene(&mut state);
            let output = shell_outputs(&state)[0];
            assert_eq!(output.edge, edge);
            assert!(output.status.battery && output.status.bluetooth);
            let status = bar_status(output);
            assert!(status.recording.is_some(), "{edge:?} at {size:?}");
            assert!(matches!(status.status, Some(StatusArea::Group(_))));
            assert!(status.frame_rate.is_some() && status.clock.is_some());
            style_gallery::keep_scene(
                &state,
                &format!("bar-{edge:?}-everything-text-{}", size.percent()).to_lowercase(),
            );
        }
    }
}

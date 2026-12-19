fn tray_overflow_state(width: i32, height: i32, count: usize) -> DesktopState {
    close_tray_overflow();
    close_notification_detail();
    let mut state = desk_state();
    state.outputs[0] = rect(0, 0, width, height);
    rehome_displays(&mut state);
    let names = (0..count)
        .map(|index| format!("Tray publisher {index}"))
        .collect::<Vec<_>>();
    let icons = names
        .iter()
        .map(|name| (name.as_str(), None))
        .collect::<Vec<_>>();
    let mut state = publishing(state, &icons);
    refresh_scene(&mut state);
    state
}

#[test]
fn tray_overflow_reserves_room_before_arrival_at_the_supported_panel_floor() {
    let _clock = StableTargetClock::new();
    for (width, height) in [
        (
            seeddesk_ui::appearance::metric(420) + clock_margin() * 2,
            640,
        ),
        (480, 640),
        (640, 480),
    ] {
        let state = tray_overflow_state(width, height, 0);
        let output = shell_outputs(&state)[0];
        assert!(
            settings_layout(output).is_some(),
            "the existing panel floor is supported"
        );
        let before = bar_status(output);
        let before_builtin = tray_item_rect(BarEdge::Bottom, before.tray.unwrap(), 0);
        let mut state = publishing(state, &vec![("Publisher", None); 40]);
        refresh_scene(&mut state);
        let output = shell_outputs(&state)[0];
        let after = bar_status(output);
        assert_eq!(
            before.status, after.status,
            "a publisher moved system controls"
        );
        assert_eq!(before.clock, after.clock);
        assert_eq!(
            before_builtin,
            tray_item_rect(BarEdge::Bottom, after.tray.unwrap(), 0)
        );
        assert!(
            after.status.is_some(),
            "collapsed hardware controls remain reachable"
        );
        assert!(after.clock.is_some());
        let (_, overflow) =
            tray_overflow_button(&state).expect("every supported narrow bar reaches overflow");
        assert!(rectangle_fits(overflow, after.tray.unwrap()));
        assert!(overflow.x >= virtual_desktop_controls_end(output) + clock_margin());
        assert!(menu_button_rect(output).right() <= overflow.x);
        assert!(!overflow.contains(centre_of(before_builtin)));
        let at = centre_of(overflow);
        let (state, action) = press_button_at(state, at.x, at.y, PRIMARY_POINTER_BUTTON);
        assert_eq!(action, DesktopAction::None);
        let (_, layout) = open_tray_overflow(&state).unwrap();
        assert!(rectangle_fits(layout.panel, output.rectangle));
        assert_eq!(layout.total, 40);
        close_tray_overflow();
    }
}

#[test]
fn a_bar_that_previously_had_only_builtin_tray_boxes_keeps_overflow_reachable() {
    let _clock = StableTargetClock::new();
    let _state = desk_state();
    let screen = desk_output();
    let left = virtual_desktop_controls_end(shell(screen)) + clock_margin();
    let status = StatusPresence::default();
    let width = left
        + clock_margin()
        + locale_clock_width()
        + frame_rate_gap()
        + frame_rate_box_width()
        + tray_gap()
        + status.group_length(BarEdge::Bottom).unwrap()
        + tray_strip_width(built_in_tray_items().len());
    let output = ShellOutput {
        rectangle: Rect {
            width,
            height: 640,
            ..screen
        },
        tray_items: 40,
        status,
        ..shell(screen)
    };
    assert!(settings_layout(output).is_some());
    // Without a reserved overflow slot the full group leaves exactly the
    // built-in boxes, the concrete trigger that previously hid every program.
    let full_group_left = output.rectangle.right()
        - clock_margin()
        - locale_clock_width()
        - frame_rate_gap()
        - frame_rate_box_width()
        - tray_gap()
        - status.group_length(BarEdge::Bottom).unwrap();
    assert_eq!(
        (full_group_left - left) / tray_item_width(),
        built_in_tray_items().len() as i32
    );
    let geometry = bar_status(output);
    assert!(geometry.status.is_some());
    assert!(geometry.clock.is_some());
    assert!(tray_overflow_box_of(output).is_some());
    assert!(tray_item_count(BarEdge::Bottom, geometry.tray.unwrap()) > built_in_tray_items().len());
}

#[test]
fn keyboard_opens_tray_overflow_and_reaches_every_identity_through_finite_rows() {
    let _clock = StableTargetClock::new();
    // A synthesized Enter press/release must not publish a splice against
    // either nested response, even if its prefix/suffix happen to fit.
    let broker_compositions = |state: &DesktopState| {
        for (name, advertised, actual) in [
            (
                "scene",
                state.scene_id,
                composition_identity(&state.scene, &state.scene_rasters),
            ),
            (
                "background",
                state.background_id,
                composition_identity(&state.background, &state.background_rasters),
            ),
            (
                "capture",
                state.capture_scene_id,
                composition_identity(&state.capture_scene, &state.capture_scene_rasters),
            ),
        ] {
            assert_eq!(
                advertised, actual,
                "the broker reconstructed the complete final {name}"
            );
        }
    };
    let state = tray_overflow_state(640, 480, 35);
    let expected = tray_items()
        .iter()
        .map(|item| item.key.clone())
        .collect::<Vec<_>>();
    let state = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE).0;
    let state = walk_to(state, |node| node.label == "More tray icons");
    let held = state.clone();
    let (mut state, action, consumed) = expect_key(super::answer_with_reader(
        BrokerRequest::Key {
            source: seeddesk_core::desktop_protocol::KeyInputSource::Physical,
            state,
            key: key_press(RETURN_EVDEV_CODE),
        },
        &desktop_policy(),
    ));
    // Resolve against the original broker input before any fixture repaint
    // could replace a malformed answer with a fresh correct composition.
    state.resolve_composition_splices_from(&held).unwrap();
    state.resolve_held_raster_images_from(&held).unwrap();
    state.adopt_unchanged_scene_from(&held);
    broker_compositions(&state);
    refresh_scene(&mut state);
    assert!(consumed);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(shell_focus::front(&state), Some((TRAY_OVERFLOW_DRAW, true)));
    assert!(
        generation_state(&state).shell_focus.is_none(),
        "the view takes its ordinary navigation keys"
    );
    for key in expected {
        let (next, action, consumed) = ring_key(state, MOD_NONE, DOWN_EVDEV_CODE);
        state = next;
        broker_compositions(&state);
        assert!(consumed);
        assert_eq!(action, DesktopAction::None);
        let (_, layout) = open_tray_overflow(&state).unwrap();
        assert_eq!(layout.focus.as_deref(), Some(key.as_str()));
        assert!(layout.rows.iter().any(|row| row.item.key == key));
        assert!(layout.rows.len() <= 10);
        let inventory = shell_ui_inventory(&state);
        validate_widget_inventory_payload(&inventory).unwrap();
        assert!(inventory.nodes_complete);
        let stops = ring_stops(&state);
        assert_eq!(stops.len(), layout.rows.len());
        assert!(stops
            .iter()
            .all(|node| node.sources.first() == Some(&TRAY_OVERFLOW_DRAW.source())));
    }
    let state = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE).0;
    let count = ring_stops(&state).len();
    let mut state = state;
    for expected in 1..=count {
        state = ring_key(state, MOD_NONE, TAB_EVDEV_CODE).0;
        broker_compositions(&state);
        assert_eq!(ring_index(&state), Some(expected % count));
    }
    close_tray_overflow();
}

#[test]
fn held_tray_overflow_rows_keep_the_exact_action_through_reorder_and_withdrawal() {
    let _clock = StableTargetClock::new();
    for change in 0..4 {
        let mut state = tray_overflow_state(640, 480, 30);
        TRAY.with(|tray| {
            let mut items = tray.borrow().as_ref().clone();
            for item in &mut items {
                item.menu = true;
                item.entries = vec![published_menu_row(1, "Publisher action", Vec::new())];
            }
            *tray.borrow_mut() = Rc::new(items);
        });
        open_tray_overflow_on(&mut state, 0);
        let (_, layout) = open_tray_overflow(&state).unwrap();
        let row = &layout.rows[0];
        let chosen = row.item.key.clone();
        let at = centre_of(row.rectangle);
        let (mut state, action) = pointer_down_button_at(state, at.x, at.y, PRIMARY_POINTER_BUTTON);
        assert_eq!(action, DesktopAction::None);
        TRAY.with(|tray| {
            let mut items = tray.borrow().as_ref().clone();
            match change {
                0 => items.reverse(),
                1 => {
                    items.remove(0);
                }
                2 => items[0].menu = false,
                _ => {}
            }
            *tray.borrow_mut() = Rc::new(items);
        });
        let (_, held) = open_tray_overflow(&state).unwrap();
        assert_eq!(held.rows[0].item.key, chosen);
        assert_eq!(held.rows[0].available, change == 0 || change == 3);
        refresh_scene(&mut state);
        let release_at = if change == 3 {
            centre_of(held.rows[1].rectangle)
        } else {
            at
        };
        let (state, action) = prompt_release_at(state, release_at);
        assert_eq!(action, DesktopAction::None);
        if change == 0 {
            assert_eq!(tray_menu_state().unwrap().key, chosen);
            assert!(open_tray_overflow(&state).is_none());
        } else {
            assert!(
                tray_menu_state().is_none(),
                "a removed or changed action was invoked"
            );
        }
        close_tray_overflow();
        set_tray_menu(None);
    }
}

/// Previously, the overflow panel's scrollbar turned a page under a press
/// beside its thumb, but a press on the thumb took hold of nothing.
#[test]
fn tray_overflow_thumb_is_dragged_and_the_list_follows_it() {
    let _clock = StableTargetClock::new();
    let mut state = tray_overflow_state(640, 480, 30);
    open_tray_overflow_on(&mut state, 0);
    let (_, layout) = open_tray_overflow(&state).unwrap();
    let (track, thumb) = layout.scrollbar.expect("thirty items scroll");
    let hidden = layout.total - layout.shown;
    assert!(hidden > 0);
    assert_eq!(layout.first, 0);
    let travel = f64::from(track.height - thumb.height);
    let grip = centre_of(thumb);
    let (state, action) = pointer_down_button_at(state, grip.x, grip.y, PRIMARY_POINTER_BUTTON);
    assert_eq!(
        action,
        DesktopAction::None,
        "taking hold of the thumb starts nothing"
    );
    assert_eq!(
        row_scroll_drag().map(|drag| drag.view),
        Some(RowScrollView::TrayOverflow)
    );
    let state = move_to(state, pt(grip.x - 120.0, grip.y + travel * 3.0));
    assert_eq!(
        open_tray_overflow(&state).unwrap().1.first,
        hidden,
        "the thumb carried past its track's end shows the list's last items"
    );
    let state = move_to(state, grip);
    assert_eq!(
        open_tray_overflow(&state).unwrap().1.first,
        0,
        "and carried back, its first"
    );
    let state = release_button(state, PRIMARY_POINTER_BUTTON);
    assert_eq!(row_scroll_drag(), None, "the button up lets the thumb go");
    assert!(
        open_tray_overflow(&state).is_some(),
        "and the panel is still standing"
    );
    close_tray_overflow();
}

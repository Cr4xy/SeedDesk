fn window_order(state: &DesktopState) -> Vec<u64> {
    state.windows.iter().map(|window| window.id).collect()
}

fn updated_state(response: DesktopResponse) -> DesktopState {
    let (state, action) = expect_updated(response);
    assert_eq!(apply_test_text_input(&state, action), DesktopAction::None);
    state
}

/// One event answered as the broker delivers it, stepping the test keyboard
/// clock on `DesktopEvent::Wake`.
fn answered_event(state: DesktopState, event: DesktopEvent) -> DesktopResponse {
    if let DesktopEvent::PointerButton {
        source_time,
        press_sequence,
        position,
        button,
        state: DesktopPointerButtonState::Pressed,
        ..
    } = &event
    {
        TEST_LAST_POINTER_PRESS.with(|press| {
            press.set(Some(seeddesk_core::desktop_protocol::PointerPress {
                sequence: *press_sequence,
                time: *source_time,
                position: *position,
                button: *button,
            }))
        });
    }
    if let DesktopEvent::Wake { elapsed_micros } = event {
        fix_keyboard_clock(fixed_keyboard_clock() + Duration::from_micros(elapsed_micros));
    }
    handle_request(
        BrokerRequest::Event { state, event },
        &DesktopPolicy::default(),
    )
}

fn drag_event(state: DesktopState, event: DesktopEvent) -> DesktopState {
    updated_state(answered_event(state, event))
}

fn dragging_state() -> DesktopState {
    let mut state = click_focus_state();
    state.pointer = pt(150.0, 120.0);
    drag_event(press_for_client_move(state, 272, 2), window_move_request(2))
}

fn motion_to(state: DesktopState, x: f64, y: f64) -> DesktopState {
    drag_event(state, pointer_motion(x, y))
}

fn window_rectangle(state: &DesktopState, id: u64) -> Rect {
    state
        .windows
        .iter()
        .find(|window| window.id == id)
        .unwrap_or_else(|| panic!("window {id} must exist"))
        .rectangle
}

fn zone_at(x: f64, y: f64) -> Option<(u64, ResizeEdges)> {
    let mut state = click_focus_state();
    state.pointer = pt(x, y);
    resize_zone_at(&state)
}

const fn edges(
    horizontal: Option<HorizontalResizeEdge>,
    vertical: Option<VerticalResizeEdge>,
) -> ResizeEdges {
    ResizeEdges {
        horizontal,
        vertical,
    }
}

fn resize_hover_state() -> DesktopState {
    motion_to(click_focus_state(), 398.0, 250.0)
}

fn move_request_with_offset(window: u64, grab_offset: Option<Point>) -> DesktopEvent {
    DesktopEvent::WindowMoveRequested {
        drag_id: None,
        move_origin: None,
        window,
        button: 272,
        grab_offset,
    }
}

fn release_on(button: u32, x: f64, y: f64) -> DesktopEvent {
    pointer_button_on(
        button,
        pt(x, y),
        DesktopPointerButtonState::Released,
        Some(2),
    )
}

fn has_rgba(state: &DesktopState, rgba: [u8; 4]) -> bool {
    state.scene.iter().any(|e| e.rgba == rgba)
}

fn assert_default_cursor(state: &DesktopState) {
    let grid = OutputGrid::under(state, state.pointer);
    let expected = cursor_spans(grid, cursor_growth(state), state.pointer_cursor);
    assert_eq!(state.appearance.cursor, expected);
}

#[test]
fn pointer_button_focus_and_raise_policy() {
    use DesktopPointerButtonState::{Pressed, Released};
    type Case = (
        &'static str,
        u64,
        DesktopPointerButtonState,
        Option<u64>,
        u64,
        [u64; 3],
    );
    const CASES: &[Case] = &[
        ("overlap", 2, Pressed, Some(1), 1, [2, 3, 1]),
        ("raise", 1, Pressed, Some(2), 2, [1, 3, 2]),
        ("none", 1, Pressed, None, 1, [1, 2, 3]),
        ("unmapped", 1, Pressed, Some(3), 1, [1, 2, 3]),
        ("unknown", 1, Pressed, Some(999), 1, [1, 2, 3]),
        ("release", 1, Released, Some(2), 1, [1, 2, 3]),
    ];
    for &(name, initial_focus, btn_state, target, expected_focus, expected_order) in CASES {
        let mut state = click_focus_state();
        state.focused_window = Some(initial_focus);
        let ev = pointer_button_on(272, pt(150.0, 150.0), btn_state, target);
        let (state, action) = send_event(state, ev);
        assert_eq!(action, DesktopAction::None, "case {name}");
        assert_eq!(state.pointer, pt(150.0, 150.0), "case {name}");
        assert_eq!(state.focused_window, Some(expected_focus), "case {name}");
        assert_eq!(window_order(&state), expected_order, "case {name}");
    }
}

#[test]
fn window_move_start_guards_and_grab_offsets() {
    let state = dragging_state();
    assert_eq!(drag_state(&state), Some(window_drag(2, 272, 50.0, 20.0)));
    assert_eq!(window_rectangle(&state, 2), rect(100, 100, 300, 300));

    let mut tear_off = click_focus_state();
    tear_off.pointer = pt(400.0, 250.0);
    let tear_off = drag_event(tear_off, move_request_with_offset(2, Some(pt(40.0, 15.0))));
    assert_eq!(drag_state(&tear_off), Some(window_drag(2, 272, 40.0, 15.0)));
    assert_eq!(window_rectangle(&tear_off, 2), rect(360, 235, 300, 300));

    for window in [3, 999] {
        let state = drag_event(click_focus_state(), window_move_request(window));
        assert_eq!(drag_state(&state), None, "window {window}");
        assert!(
            owned_generation_state(&state).desktops.initialized,
            "w={window}"
        );
    }

    let mut scoped = click_focus_state();
    scoped.pointer = pt(150.0, 120.0);
    let remote = remote_input_for(2, false, Some(pt(25.0, 25.0)), Vec::new(), "", 0);
    scoped.remote_input.push(remote);
    let rectangle = window_rectangle(&scoped, 2);
    for offset in [None, Some(pt(20.0, 20.0))] {
        let held = drag_event(scoped.clone(), move_request_with_offset(2, offset));
        let gen = owned_generation_state(&held);
        assert!(drag_state(&held).is_none() && gen.pending_drag.is_none());
        assert_eq!(window_rectangle(&held, 2), rectangle);
    }
    let mut physical = scoped.clone();
    carry_window_by_its_title_bar(&mut physical, 2, 272);
    assert!(drag_state(&physical).is_some());
    scoped.remote_input[0].paused = true;
    assert!(drag_state(&drag_event(scoped, window_move_request(2))).is_some());
}

#[test]
fn window_drag_motion_across_edges_and_outputs() {
    let before = dragging_state();
    let carried = motion_to(before.clone(), 400.0, 300.0);
    assert_eq!(window_rectangle(&carried, 2), rect(350, 280, 300, 300));
    assert!(validate_migration(&before, &carried).is_ok());

    let area = work_area(shell(output()));
    let top_left = motion_to(dragging_state(), 5.0, 5.0);
    let tl = window_rectangle(&top_left, 2);
    assert_eq!((tl.x, tl.y), (-45, -15));
    let corner = motion_to(top_left, 799.0, 599.0);
    let cr = window_rectangle(&corner, 2);
    let keep = WINDOW_KEPT_ON_SCREEN;
    assert_eq!(
        cr,
        rect(area.right() - keep, area.bottom() - keep, 300, 300)
    );
    assert!(window_is_reachable(cr, &work_areas(&corner)));

    let mut two = dragging_state();
    two.outputs.push(rect(800, 0, 800, 600));
    rehome_displays(&mut two);
    let moved = motion_to(two.clone(), 900.0, 200.0);
    assert_eq!(window_rectangle(&moved, 2), rect(850, 180, 300, 300));

    let straddle = motion_to(two.clone(), 800.0, 200.0);
    let sr = window_rectangle(&straddle, 2);
    assert_eq!(sr, rect(750, 180, 300, 300));
    for (idx, standing) in [(0, 50), (1, 250)] {
        let out = straddle.outputs[idx];
        assert_eq!(span_overlap(sr.x, sr.width, out.x, out.width), standing);
    }
    assert!(validate_migration(&two, &straddle).is_ok());

    let mut narrow = click_focus_state();
    window_mut(&mut narrow, 2).rectangle.width = 500;
    narrow.outputs.push(rect(800, 0, 400, 600));
    rehome_displays(&mut narrow);
    narrow.pointer = pt(150.0, 120.0);
    let narrow = motion_to(drag_event(narrow, window_move_request(2)), 900.0, 100.0);
    assert_eq!(window_rectangle(&narrow, 2), rect(850, 80, 500, 300));
}

#[test]
fn window_drag_button_end_disappearance_and_restore() {
    let released = drag_event(dragging_state(), release_on(272, 400.0, 300.0));
    assert_eq!(drag_state(&released), None);
    let r = window_rectangle(&released, 2);
    assert_eq!((r.x, r.y), (350, 280));
    let after = window_rectangle(&motion_to(released, 600.0, 400.0), 2);
    assert_eq!((after.x, after.y), (350, 280));

    let mut carried = dragging_state();
    carried.pointer = pt(250.0, 250.0);
    let pressed = drag_event(carried, pointer_down_event(273, pt(250.0, 250.0)));
    assert!(owned_generation_state(&pressed).desktop_menu.is_none());
    assert!(drag_state(&pressed).is_some());

    let other_rel = drag_event(dragging_state(), release_on(273, 200.0, 150.0));
    assert!(drag_state(&other_rel).is_some());

    let mut pending = click_focus_state();
    pending.windows[1].presentation.maximized = true;
    pending.pointer = pt(250.0, 250.0);
    let pending = drag_event(pending, window_move_request(2));
    assert!(owned_generation_state(&pending).pending_drag.is_some());
    let pending = drag_event(pending, pointer_down_event(273, pt(250.0, 250.0)));
    let gen = owned_generation_state(&pending);
    assert!(gen.desktop_menu.is_none() && gen.pending_drag.is_none());

    let mut gone = dragging_state();
    gone.windows.retain(|window| window.id != 2);
    assert_eq!(drag_state(&motion_to(gone, 400.0, 300.0)), None);

    let mut stale = click_focus_state();
    update_generation_state(&mut stale, |g| {
        g.drag = Some(window_drag(2, 272, 50.0, 20.0));
        g.pending_drag = Some(PendingWindowDrag {
            window: 1,
            button: 273,
            start_pointer: pt(40.0, 30.0),
        });
    });
    let restored = restore_state(stale);
    let gen = owned_generation_state(&restored);
    assert!(drag_state(&restored).is_none() && gen.pending_drag.is_none());
}

#[test]
fn pointer_starts_centered_on_primary_and_survives_reload() {
    let mut two = click_focus_state();
    let second = rect(800, 0, 1920, 1080);
    two.outputs.push(second);
    rehome_displays(&mut two);
    two.displays[0].primary = false;
    two.displays[1].primary = true;
    two.pointer = pt(0.0, 0.0);
    assert!(two.generation_state.is_null());
    assert_eq!(restore_state(two).pointer, center_of(second));

    let mut single = click_focus_state();
    single.pointer = pt(0.0, 0.0);
    let mut started = restore_state(single.clone());
    assert_eq!(started.pointer, center_of(single.outputs[0]));
    started.pointer = pt(123.0, 45.0);
    assert_eq!(restore_state(started).pointer, pt(123.0, 45.0));
}

#[test]
fn window_edge_snap_slots_preview_drop_and_unsnap() {
    use SlotBand::{First, Second};
    const fn quarter(column: SlotBand, row: SlotBand) -> WindowSlot {
        WindowSlot { column, row }
    }

    let screen = output();
    for (x, y, expected) in [
        (400.0, 1.0, Some(WindowSlot::MAXIMIZED)),
        (1.0, 300.0, Some(WindowSlot::half(First))),
        (799.0, 300.0, Some(WindowSlot::half(Second))),
        (1.0, 1.0, Some(quarter(First, First))),
        (799.0, 1.0, Some(quarter(Second, First))),
        (1.0, 599.0, Some(quarter(First, Second))),
        (799.0, 599.0, Some(quarter(Second, Second))),
        (400.0, 599.0, None),
        (400.0, 300.0, None),
        (-1.0, 1.0, None),
    ] {
        assert_eq!(window_snap_slot(screen, pt(x, y)), expected, "({x}, {y})");
    }

    let carried = dragging_state();
    let previewing = motion_to(carried.clone(), 2.0, 300.0);
    let area = work_area(shell(screen));
    let t = WindowSlot::half(First).rectangle(area).unwrap();
    let fill = previewing
        .scene
        .iter()
        .find(|e| e.rgba == window_snap_preview_rgba())
        .unwrap();
    assert_eq!(fill.rectangle, SceneRect::from_logical(t));
    assert!(!fill.pointer_opaque);
    let edge_rgba = window_snap_preview_edge_rgba();
    for edge in [
        rect(t.x, t.y, t.width, 1),
        rect(t.x, t.bottom() - 1, t.width, 1),
        rect(t.x, t.y, 1, t.height),
        rect(t.right() - 1, t.y, 1, t.height),
    ] {
        let sr = SceneRect::from_logical(edge);
        assert!(previewing
            .scene
            .iter()
            .any(|e| e.rgba == edge_rgba && e.rectangle == sr));
    }
    assert_eq!(window_rectangle(&previewing, 2).width, 300);
    validate_migration(&carried, &previewing).expect("preview validates");
    assert!(!has_rgba(
        &motion_to(previewing, 400.0, 300.0),
        window_snap_preview_rgba()
    ));

    for (x, y, slot) in [
        (400.0, 1.0, WindowSlot::MAXIMIZED),
        (1.0, 300.0, WindowSlot::half(First)),
        (799.0, 300.0, WindowSlot::half(Second)),
        (1.0, 1.0, quarter(First, First)),
        (799.0, 599.0, quarter(Second, Second)),
    ] {
        let dropped = drag_event(dragging_state(), release_on(272, x, y));
        assert_eq!(
            window_rectangle(&dropped, 2),
            slot.rectangle(area).unwrap(),
            "{slot:?}"
        );
        assert_eq!(
            presentation(&dropped, 2).maximized,
            slot == WindowSlot::MAXIMIZED,
            "{slot:?}"
        );
        assert_eq!(drag_state(&dropped), None, "{slot:?}");
        assert!(!has_rgba(&dropped, window_snap_preview_rgba()), "{slot:?}");
    }

    let mut multi = dragging_state();
    multi.outputs.push(rect(800, 100, 600, 400));
    rehome_displays(&mut multi);
    let snapped = drag_event(multi, release_on(272, 1399.0, 300.0));
    let area1 = work_area(shell_outputs(&snapped)[1]);
    assert_eq!(
        window_rectangle(&snapped, 2),
        WindowSlot::half(Second).rectangle(area1).unwrap()
    );

    let mut arranged = click_focus_state();
    let floating = window_rectangle(&arranged, 2);
    place_window_in_slot(&mut arranged, 2, area, WindowSlot::half(First));
    let saved = |s: &DesktopState| owned_generation_state(s).restored.get(&2).copied();
    assert_eq!(saved(&arranged), Some(floating));
    arranged.pointer = pt(100.0, 10.0);
    let held = drag_event(arranged, window_move_request(2));
    assert_eq!(window_rectangle(&held, 2), t);
    assert!(drag_state(&held).is_none() && owned_generation_state(&held).pending_drag.is_some());
    assert_eq!(saved(&held), Some(floating));
    let pulled = motion_to(held, 110.0, 20.0);
    let r = window_rectangle(&pulled, 2);
    assert_eq!((r.width, r.height), (floating.width, floating.height));
    assert_eq!(drag_state(&pulled), Some(window_drag(2, 272, 75.0, 10.0)));
    assert_eq!(saved(&pulled), None);
}

#[test]
fn resize_zone_detection_shadowing_and_shell_precedence() {
    use HorizontalResizeEdge::{Left, Right};
    use VerticalResizeEdge::{Bottom, Top};
    for (x, y, expected) in [
        (102.0, 250.0, Some((2, edges(Some(Left), None)))),
        (398.0, 250.0, Some((2, edges(Some(Right), None)))),
        (250.0, 101.0, Some((2, edges(None, Some(Top))))),
        (250.0, 398.0, Some((2, edges(None, Some(Bottom))))),
        (101.0, 102.0, Some((2, edges(Some(Left), Some(Top))))),
        (403.0, 250.0, Some((2, edges(Some(Right), None)))),
        (399.0, 390.0, Some((2, edges(Some(Right), Some(Bottom))))),
        (115.0, 398.0, Some((2, edges(Some(Left), Some(Bottom))))),
        (250.0, 250.0, None),
        (500.0, 500.0, None),
        (299.0, 250.0, None),
        (50.0, 298.0, Some((1, edges(None, Some(Bottom))))),
    ] {
        assert_eq!(zone_at(x, y), expected, "({x}, {y})");
    }

    let mut bar_touch = click_focus_state();
    window_mut(&mut bar_touch, 2).rectangle.y = 266;
    bar_touch.pointer = pt(250.0, 567.0);
    assert_eq!(resize_zone_at(&bar_touch), None);
    bar_touch.pointer = pt(250.0, 564.0);
    assert_eq!(
        resize_zone_at(&bar_touch),
        Some((2, edges(None, Some(Bottom))))
    );

    let mut menu_open = open_menu(click_focus_state());
    menu_open.pointer = pt(101.0, 380.0);
    assert_eq!(resize_zone_at(&menu_open), None);
    update_generation_state(&mut menu_open, |g| g.menu_output = None);
    assert_eq!(
        resize_zone_at(&menu_open),
        Some((2, edges(Some(Left), None)))
    );
}

#[test]
fn resize_affordance_hover_leave_and_screen_edge_clipping() {
    let before = click_focus_state();
    let state = resize_hover_state();
    let dot = |s: &DesktopState| resize_dot_cursor(OutputGrid::under(s, s.pointer));
    assert_eq!(state.appearance.cursor, dot(&state));
    assert!(state.scene.iter().any(|e| {
        e.pointer_opaque && e.rgba == POINTER_CLAIM_RGBA && e.rectangle.contains(state.pointer)
    }));
    let icon = resize_icon_rgba();
    assert!(state
        .scene
        .iter()
        .any(|e| e.rgba == icon && e.rectangle.contains(state.pointer)));
    validate_migration(&before, &state).expect("resize affordance validates");

    let left = motion_to(state, 250.0, 250.0);
    assert_default_cursor(&left);
    assert!(!has_rgba(&left, POINTER_CLAIM_RGBA) && !has_rgba(&left, icon));

    let mut clipped = click_focus_state();
    window_mut(&mut clipped, 2).rectangle.width = 696;
    let hovered = motion_to(clipped, 797.0, 250.0);
    assert!(resize_state(&hovered).is_none() && hovered.appearance.cursor == dot(&hovered));
    validate_migration(&before, &hovered).expect("clipped affordance validates");
}

fn edge_scale_steps() -> Vec<u32> {
    let mut steps = scale_steps();
    steps.push(170);
    steps
}

fn edge_window_desktop(scale_percent: u32) -> DesktopState {
    let mut state = scaled_desktop(scale_percent);
    let output_rect = state.outputs[0];
    window_mut(&mut state, 2).rectangle = output_rect;
    state
}

#[test]
fn fractional_scale_resize_arrows_and_bar_art_stay_inside_output() {
    for scale in edge_scale_steps() {
        let before = edge_window_desktop(scale);
        let screen = before.outputs[0];
        let (w, h, r, b) = (
            f64::from(screen.width),
            f64::from(screen.height),
            f64::from(screen.right()),
            f64::from(screen.bottom()),
        );
        let right = motion_to(before.clone(), r - 2.0, h / 2.0);
        assert!(has_rgba(&right, resize_icon_rgba()), "right {scale}%");
        validate_migration(&before, &right).unwrap_or_else(|e| panic!("right {scale}%: {e:#}"));

        let mut bottom_base = before.clone();
        bottom_base
            .outputs
            .push(rect(0, screen.bottom(), 1920, 1080));
        let mut second = DesktopDisplay {
            physical: None,
            output_color: None,
            primary: true,
            ..bottom_base.displays[0].clone()
        };
        second.name = "card0-DP-2".to_owned();
        bottom_base.displays.push(second);
        bottom_base.displays[0].primary = false;
        bottom_base = with_hidden_bar(bottom_base, 0);
        let bottom = motion_to(bottom_base.clone(), w / 2.0, b - 1.0);
        assert!(has_rgba(&bottom, resize_icon_rgba()), "bottom {scale}%");
        validate_migration(&bottom_base, &bottom)
            .unwrap_or_else(|e| panic!("bottom {scale}%: {e:#}"));

        let opened = press_at(before, 20.0, b - 10.0).0;
        assert!(open_menu_output(&opened).is_some(), "menu {scale}%");
        for x in [0.0, 1.0, w / 2.0, r - 2.0, r - 1.0] {
            let moved = motion_to(opened.clone(), x, b - 1.0);
            validate_migration(&opened, &moved)
                .unwrap_or_else(|e| panic!("bar {scale}% x={x}: {e:#}"));
        }
    }
}

#[test]
fn window_resize_gestures_clamping_and_guards() {
    let right_edge = edges(Some(HorizontalResizeEdge::Right), None);
    let expected_resize = WindowResize {
        window: 2,
        button: 272,
        edges: right_edge,
        start_rectangle: rect(100, 100, 300, 300),
        start_pointer: pt(398.0, 250.0),
    };
    let (state, action) = pointer_down_at(resize_hover_state(), 398.0, 250.0);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(resize_state(&state), Some(expected_resize));
    assert_eq!(state.focused_window, Some(2));
    assert_eq!(window_order(&state), vec![1, 3, 2]);
    let right_click = send_event(
        resize_hover_state(),
        pointer_down_event(273, pt(398.0, 250.0)),
    )
    .0;
    assert_eq!(resize_state(&right_click), None);

    let mid = motion_to(state.clone(), 500.0, 300.0);
    assert_eq!(window_rectangle(&mid, 2), rect(100, 100, 402, 300));
    let s = motion_to(mid, 790.0, 300.0);
    assert_eq!(window_rectangle(&s, 2).width, 692);
    let s = drag_event(s, pointer_up_event(272, pt(790.0, 300.0)));
    assert_eq!(resize_state(&s), None);
    assert_eq!(
        window_rectangle(&motion_to(s, 600.0, 300.0), 2),
        rect(100, 100, 692, 300)
    );

    let other_up = drag_event(state.clone(), pointer_up_event(273, pt(420.0, 250.0)));
    assert!(resize_state(&other_up).is_some());
    let deferred = drag_event(state.clone(), window_move_request(2));
    assert!(drag_state(&deferred).is_none() && resize_state(&deferred).is_some());

    let mut gone = state;
    gone.windows.retain(|window| window.id != 2);
    assert_eq!(resize_state(&motion_to(gone, 500.0, 250.0)), None);

    #[derive(Clone, Copy)]
    struct Gesture(&'static str, f64, f64, &'static [(f64, f64, Rect)]);
    const LEFT_STEPS: &[(f64, f64, Rect)] = &[
        (50.0, 250.0, rect(48, 100, 352, 300)),
        (2.0, 250.0, rect(0, 100, 400, 300)),
    ];
    const GESTURES: &[Gesture] = &[
        Gesture("left", 102.0, 250.0, LEFT_STEPS),
        Gesture(
            "min_w",
            398.0,
            250.0,
            &[(150.0, 250.0, rect(100, 100, RESIZE_MIN_WIDTH, 300))],
        ),
        Gesture(
            "min_h",
            250.0,
            101.0,
            &[(250.0, 380.0, rect(100, 280, 300, RESIZE_MIN_HEIGHT))],
        ),
        Gesture("tl", 101.0, 102.0, &[(61.0, 82.0, rect(60, 80, 340, 320))]),
        Gesture(
            "under_bar",
            250.0,
            398.0,
            &[(250.0, 599.0, rect(100, 100, 300, 501))],
        ),
    ];
    for &Gesture(name, gx, gy, steps) in GESTURES {
        let before = click_focus_state();
        let (mut cur, _) = pointer_down_at(motion_to(before.clone(), gx, gy), gx, gy);
        for &(x, y, expected) in steps {
            cur = motion_to(cur, x, y);
            assert_eq!(window_rectangle(&cur, 2), expected, "case {name}");
        }
        if name == "under_bar" {
            let resized = window_rectangle(&cur, 2);
            assert!(resized.bottom() > work_area(shell(output())).bottom());
            assert!(window_is_reachable(resized, &work_areas(&cur)));
            validate_migration(&before, &cur).expect("window sized under bar validates");
        }
    }

    let mut stale = click_focus_state();
    update_generation_state(&mut stale, |g| g.resize = Some(expected_resize));
    let restored = restore_state(stale);
    assert!(resize_state(&restored).is_none() && !has_rgba(&restored, POINTER_CLAIM_RGBA));

    let locked = motion_to(with_lock(click_focus_state()), 398.0, 250.0);
    assert_eq!(resize_zone_at(&locked), None);
    assert_default_cursor(&locked);

    let mut dragged = click_focus_state();
    dragged.pointer = pt(398.0, 250.0);
    assert!(resize_zone_at(&dragged).is_some());
    update_generation_state(&mut dragged, |g| {
        g.drag = Some(window_drag(1, 272, 50.0, 20.0))
    });
    assert_eq!(active_resize_zone(&dragged), None);
}

#[test]
fn resize_icons_are_hotspot_centered_and_symmetric() {
    use HorizontalResizeEdge::{Left, Right};
    use VerticalResizeEdge::{Bottom, Top};
    for combo in [
        edges(Some(Left), None),
        edges(Some(Right), None),
        edges(None, Some(Top)),
        edges(None, Some(Bottom)),
        edges(Some(Left), Some(Top)),
        edges(Some(Right), Some(Bottom)),
        edges(Some(Left), Some(Bottom)),
        edges(Some(Right), Some(Top)),
    ] {
        for scale_percent in scale_steps() {
            let runs = resize_icon_runs(combo, scale_percent);
            assert!(!runs.is_empty(), "{combo:?}");
            let pixels: std::collections::HashMap<_, _> = runs
                .iter()
                .flat_map(|r| {
                    (0..r.height).flat_map(move |dy| {
                        (0..r.width).map(move |dx| ((r.x + dx, r.y + dy), r.sample))
                    })
                })
                .collect();
            assert_eq!(pixels.get(&(0, 0)), Some(&255), "{combo:?} {scale_percent}");
            let reach = (10.5 * scale_percent as f32 / 100.0).ceil() as i32;
            for (&(x, y), &coverage) in &pixels {
                assert!(
                    x.abs() <= reach && y.abs() <= reach,
                    "{combo:?} {scale_percent}"
                );
                assert_eq!(pixels.get(&(-x, -y)), Some(&coverage));
            }
        }
    }
}

#[test]
fn window_resize_client_size_limits_and_frame_bounds() {
    let mut state = resize_hover_state();
    window_mut(&mut state, 2).size_limits = window_size_limits(Some((220, 180)), Some((360, 280)));
    let frame = window_mut(&mut state, 2).presentation.frame;
    let framed = |w, h| (w + frame.left + frame.right, h + frame.top + frame.bottom);
    let (state, _) = pointer_down_at(state, 398.0, 398.0);

    let (min_w, min_h) = framed(220, 180);
    let small = window_rectangle(&motion_to(state.clone(), 50.0, 50.0), 2);
    assert_eq!(small, rect(100, 100, min_w, min_h));

    let grown = motion_to(state, 800.0, 700.0);
    let (max_w, max_h) = framed(360, 280);
    assert_eq!(window_rectangle(&grown, 2), rect(100, 100, max_w, max_h));

    let mut fixed = grown;
    window_mut(&mut fixed, 2).size_limits = window_size_limits(Some((240, 200)), Some((240, 200)));
    let fixed = window_rectangle(&motion_to(fixed, 900.0, 750.0), 2);
    assert_eq!((fixed.width, fixed.height), framed(240, 200));

    let start = rect(100, 100, 300, 300);
    let custom_frame = WindowFrame {
        left: 4,
        right: 6,
        top: 30,
        bottom: 2,
    };
    let tl = edges(
        Some(HorizontalResizeEdge::Left),
        Some(VerticalResizeEdge::Top),
    );
    let resize = WindowResize {
        window: 2,
        button: 272,
        start_rectangle: start,
        start_pointer: pt(100.0, 100.0),
        edges: tl,
    };
    let swapped = window_size_limits(Some((230, 190)), Some((220, 180)));
    let fixed = resized_rectangle(
        pt(300.0, 300.0),
        resize,
        &[desk_shell()],
        swapped,
        custom_frame,
    )
    .unwrap();
    assert_eq!(fixed, rect(160, 178, 240, 222));
    assert_eq!(
        (fixed.right(), fixed.bottom()),
        (start.right(), start.bottom())
    );

    let left_only = WindowResize {
        edges: edges(Some(HorizontalResizeEdge::Left), None),
        ..resize
    };
    let cap = window_size_limits(None, Some((90, 70)));
    let narrow =
        resized_rectangle(pt(1.0, 1.0), left_only, &[desk_shell()], cap, custom_frame).unwrap();
    assert_eq!(
        (narrow.width, narrow.y, narrow.height),
        (100, start.y, start.height)
    );
}

#[test]
fn client_fullscreen_keeps_unrelated_focus_and_user_fullscreen_activates() {
    let mut state = desk_state();
    state.focused_window = Some(2);
    let order = window_order(&state);
    let mut state = window_request(state, 1, WindowStateRequest::Fullscreen);
    assert!(presentation(&state, 1).fullscreen);
    assert_eq!(state.focused_window, Some(2));
    assert_eq!(window_order(&state), order);
    fullscreen_window(&mut state, 1);
    assert_eq!(state.focused_window, Some(1));
}

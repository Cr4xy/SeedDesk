fn framed_state() -> DesktopState {
    take_armed_title_bar_press();
    let mut state = desk_state();
    state.windows.retain(|window| window.id == 1);
    state.windows[0].decoration = WindowDecoration::Server;
    state.windows[0].title = "Report".to_owned();
    state.windows[0].rectangle = rect(200, 150, 600, 400);
    state.focused_window = Some(1);
    migrate_state(state)
}

fn framed_bar(state: &DesktopState) -> Rect {
    window_title_bar(&state.windows[0]).expect("this window's client drew no title bar")
}

fn framed_control(state: &DesktopState, control: TitleControl) -> Rect {
    title_controls(framed_bar(state))
        .into_iter()
        .find(|(candidate, _)| *candidate == control)
        .map(|(_, rectangle)| rectangle)
        .expect("a bar this wide carries every control")
}

fn strip_point(bar: Rect) -> (f64, f64) {
    (
        f64::from(bar.x + title_bar_padding() + 4),
        f64::from(bar.y + bar.height / 2),
    )
}

fn release_at(state: DesktopState, x: f64, y: f64) -> DesktopState {
    drag_event(state, pointer_up_event(RESIZE_BUTTON, pt(x, y)))
}

fn press_twice_at(state: DesktopState, x: f64, y: f64) -> DesktopState {
    let (state, first) = pointer_down_at(state, x, y);
    assert_eq!(first, DesktopAction::None);
    let state = release_at(state, x, y);
    let (state, second) = pointer_down_at(state, x, y);
    assert!(second == DesktopAction::None && drag_state(&state).is_none());
    release_at(state, x, y)
}

fn framed_maximized_state() -> DesktopState {
    let state = framed_state();
    let (state, _) = press_in(
        state.clone(),
        framed_control(&state, TitleControl::Maximize),
    );
    assert!(presentation(&state, 1).maximized);
    state
}

fn push_cover_window(
    state: &mut DesktopState,
    id: u64,
    app: &str,
    rectangle: Rect,
    decoration: WindowDecoration,
) {
    let mut cover = state.windows[0].clone();
    cover.id = id;
    cover.application_id = Some(app.to_owned());
    cover.decoration = decoration;
    cover.presentation.maximized = false;
    cover.presentation.frame = WindowFrame::default();
    cover.rectangle = rectangle;
    state.windows.push(cover);
}

#[track_caller]
fn assert_stays_maximized(state: &DesktopState, filled: Rect, expect_pending: bool) {
    assert!(presentation(state, 1).maximized);
    assert_eq!(window_rectangle(state, 1), filled);
    assert_eq!(drag_state(state), None);
    assert_eq!(
        owned_generation_state(state).pending_drag.is_some(),
        expect_pending
    );
}

#[test]
fn server_title_bar_framing_layout_and_hairline() {
    let state = framed_state();
    let w = &state.windows[0];
    assert_eq!(w.presentation.frame, WindowFrame::top(title_bar_height()));
    let bar = framed_bar(&state);
    assert_eq!(bar, rect(200, 150, 600, title_bar_height()));
    let client = w.presentation.frame.inset(w.rectangle);
    assert_eq!(
        (client.y, client.height),
        (150 + title_bar_height(), 400 - title_bar_height())
    );

    let mut client_drawn = framed_state();
    client_drawn.windows[0].decoration = WindowDecoration::Client;
    let cd = &migrate_state(client_drawn).windows[0];
    assert_eq!(
        (cd.presentation.frame, window_title_bar(cd)),
        (WindowFrame::NONE, None)
    );
    assert_eq!(cd.presentation.frame.inset(cd.rectangle), cd.rectangle);

    let min_h = title_bar_height() + title_bar_min_client_height();
    for (h, framed) in [(min_h - 1, false), (min_h, true)] {
        let mut s = framed_state();
        s.windows[0].rectangle.height = h;
        assert_eq!(
            window_title_bar(&migrate_state(s).windows[0]).is_some(),
            framed,
            "h={h}"
        );
    }

    let controls = title_controls(bar);
    let kinds: Vec<_> = controls.iter().map(|(c, _)| *c).collect();
    assert_eq!(
        kinds,
        vec![
            TitleControl::Minimize,
            TitleControl::Maximize,
            TitleControl::Close
        ]
    );
    for (_, b) in &controls {
        assert!(b.x >= bar.x && b.right() <= bar.right() && b.y == bar.y && b.height == bar.height);
    }
    assert_eq!(controls.last().unwrap().1.right(), bar.right());
    let label = title_bar_label(bar, &controls).unwrap();
    assert!(label.x > bar.x && label.right() <= controls[0].1.x);

    let narrow = rect(0, 0, title_button_width() * 3, title_bar_height());
    assert!(title_controls(narrow).is_empty());
    assert_eq!(
        title_bar_label(narrow, &[]).map(|l| l.width),
        Some(narrow.width - title_bar_padding() * 2)
    );

    let mut hovered = framed_state();
    let close = framed_control(&hovered, TitleControl::Close);
    hovered.pointer = center_of(close);
    let hovered = migrate_state(hovered);
    assert_eq!(title_bar_at(&hovered), Some((1, Some(TitleControl::Close))));
    for x in [
        bar.x,
        close.x - 1,
        close.x,
        close.x + close.width / 2,
        bar.right() - 1,
    ] {
        let probe = pt(f64::from(x) + 0.5, f64::from(bar.bottom()) - 0.5);
        let top = hovered
            .scene
            .iter()
            .find(|e| e.rectangle.contains(probe))
            .unwrap();
        assert_eq!(top.rgba, title_bar_edge_rgba(), "probe {probe:?}");
    }
}

#[test]
fn server_title_bar_controls_and_drag_policy() {
    let state = framed_state();
    let (closed, action) = press_in(state.clone(), framed_control(&state, TitleControl::Close));
    assert_eq!(
        action,
        DesktopAction::RequestWindow {
            window: 1,
            request: WindowRequest::Close
        }
    );
    assert!(closed.windows.iter().any(|w| w.id == 1));

    let (min, action) = press_in(
        state.clone(),
        framed_control(&state, TitleControl::Minimize),
    );
    assert!(action == DesktopAction::None && !presentation(&min, 1).shown);

    let free = window_rectangle(&state, 1);
    let (maxed, _) = press_in(
        state.clone(),
        framed_control(&state, TitleControl::Maximize),
    );
    assert_eq!(
        (
            presentation(&maxed, 1).maximized,
            window_rectangle(&maxed, 1)
        ),
        (true, desk_area())
    );
    assert_eq!(TitleControl::Maximize.mark(true), TitleMark::Restore);
    let (restored, _) = press_in(
        maxed.clone(),
        framed_control(&maxed, TitleControl::Maximize),
    );
    assert_eq!(
        (
            presentation(&restored, 1).maximized,
            window_rectangle(&restored, 1)
        ),
        (false, free)
    );

    let (x, y) = strip_point(framed_bar(&state));
    let (held, action) = pointer_down_at(state, x, y);
    assert!(action == DesktopAction::None && drag_state(&held).unwrap().window == 1);
    assert_ne!(
        window_rectangle(&motion_to(held, 500.0, 400.0), 1),
        rect(200, 150, 600, 400)
    );

    let mut behind = framed_maximized_state();
    let filled = window_rectangle(&behind, 1);
    push_cover_window(
        &mut behind,
        2,
        "foreground",
        rect(900, 150, 400, 300),
        WindowDecoration::Server,
    );
    behind.focused_window = Some(2);
    let behind = migrate_state(behind);
    let (bx, by) =
        strip_point(window_title_bar(behind.windows.iter().find(|w| w.id == 1).unwrap()).unwrap());
    let (focused, action) = press_at(behind, bx, by);
    assert_eq!(
        (action, focused.focused_window, top_window_id(&focused)),
        (DesktopAction::None, Some(1), Some(1))
    );
    assert_stays_maximized(&focused, filled, false);

    let maxed = framed_maximized_state();
    let (mx, my) = strip_point(framed_bar(&maxed));
    let (held, _) = pointer_down_at(maxed, mx, my);
    assert_stays_maximized(&held, filled, true);
    let (nx, ny) = (mx + TITLE_BAR_DRAG_REACH, my + TITLE_BAR_DRAG_REACH);
    let nudged = motion_to(held, nx, ny);
    assert_stays_maximized(&nudged, filled, true);
    assert_stays_maximized(&release_at(nudged, nx, ny), filled, false);
}

#[test]
fn server_title_bar_double_press_toggle_and_invalidation() {
    let state = framed_state();
    let (x, y) = strip_point(framed_bar(&state));
    let maxed = press_twice_at(state, x, y);
    assert_eq!(
        (
            presentation(&maxed, 1).maximized,
            window_rectangle(&maxed, 1)
        ),
        (true, desk_area())
    );

    let state = framed_maximized_state();
    let bar = framed_bar(&state);
    let restored = press_twice_at(
        state,
        f64::from(bar.x + bar.width / 2),
        f64::from(bar.y) + WINDOW_SNAP_EDGE / 2.0,
    );
    assert!(!presentation(&restored, 1).maximized && window_rectangle(&restored, 1) != desk_area());

    let state = framed_maximized_state();
    let bar = framed_bar(&state);
    let fx = f64::from(bar.right() - title_button_width() * 3 - title_bar_padding() - 2);
    let fy = f64::from(bar.y + bar.height - 10);
    let filled = window_rectangle(&state, 1);
    let (held, _) = pointer_down_at(state, fx, fy);
    assert_stays_maximized(&held, filled, true);
    let clicked = release_at(held, fx, fy);
    assert_stays_maximized(&clicked, filled, false);
    assert_eq!(title_bar_at(&clicked).map(|(_, c)| c), Some(None));
    let (second, action) = pointer_down_at(clicked, fx, fy);
    assert!(action == DesktopAction::None && drag_state(&second).is_none());
    assert!(owned_generation_state(&second).pending_drag.is_none());
    let unmaxed = release_at(second, fx, fy);
    assert!(!presentation(&unmaxed, 1).maximized && window_rectangle(&unmaxed, 1) != filled);

    for case in ["after_carry", "intervening_press", "expired_interval"] {
        let state = framed_state();
        let (sx, sy) = strip_point(framed_bar(&state));
        let next = match case {
            "after_carry" => {
                let s = motion_to(pointer_down_at(state, sx, sy).0, sx + 300.0, sy + 200.0);
                let s = release_at(s, sx + 300.0, sy + 200.0);
                pointer_down_at(s, sx + 300.0, sy + 200.0).0
            }
            "intervening_press" => {
                let s = release_at(pointer_down_at(state, sx, sy).0, sx, sy);
                let s = release_at(pointer_down_at(s, 1500.0, 900.0).0, 1500.0, 900.0);
                pointer_down_at(s, sx, sy).0
            }
            "expired_interval" => {
                let micros =
                    test_input_time().micros - TITLE_BAR_TOGGLE_INTERVAL.as_micros() as u64 - 1_000;
                arm_title_bar_press(TitleBarPress {
                    window: 1,
                    at: pt(sx, sy),
                    maximized: false,
                    pressed: InputTime { epoch: 1, micros },
                });
                pointer_down_at(state, sx, sy).0
            }
            _ => unreachable!(),
        };
        assert!(
            !presentation(&next, 1).maximized && drag_state(&next).is_some(),
            "case {case}"
        );
    }
}

fn client_framed_state(declared: &str) -> DesktopState {
    take_armed_client_title_bar_press();
    let mut state = desk_state();
    state.windows.retain(|window| window.id == 1);
    state.windows[0].decoration = WindowDecoration::Client;
    state.windows[0].client_app_id = declared.to_owned();
    state.windows[0].rectangle = rect(200, 150, 600, 400);
    state.focused_window = Some(1);
    state.pointer = pt(400.0, 160.0);
    migrate_state(state)
}

fn client_move_request(state: DesktopState) -> DesktopState {
    drag_event(
        state,
        DesktopEvent::WindowMoveRequested {
            drag_id: None,
            move_origin: TEST_LAST_POINTER_PRESS
                .with(Cell::get)
                .map(MovePressOrigin::CurrentHeld),
            window: 1,
            button: PRIMARY_POINTER_BUTTON,
            grab_offset: None,
        },
    )
}

fn client_pointer_button(
    state: DesktopState,
    btn_state: DesktopPointerButtonState,
) -> DesktopState {
    let pos = state.pointer;
    drag_event(
        state,
        pointer_button_on(PRIMARY_POINTER_BUTTON, pos, btn_state, Some(1)),
    )
}

fn client_press_asking(mut state: DesktopState, asks: usize) -> DesktopState {
    state = client_pointer_button(state, DesktopPointerButtonState::Pressed);
    for _ in 0..asks {
        state = client_move_request(state);
    }
    state
}

fn client_release(state: DesktopState) -> DesktopState {
    client_pointer_button(state, DesktopPointerButtonState::Released)
}

fn client_click_asking(state: DesktopState, asks: usize) -> DesktopState {
    client_release(client_press_asking(state, asks))
}

#[test]
fn client_title_bar_pair_matching_and_toggle_sequences() {
    for (declared, expected) in [
        ("steam", true),
        ("Steam", true),
        ("STEAM", true),
        ("  Steam  ", true),
        ("steamer", false),
        ("team", false),
        ("", false),
        ("   ", false),
    ] {
        assert_eq!(
            window_answers_a_client_title_bar_pair(&client_framed_state(declared), 1),
            expected
        );
    }

    for asks in 2..=4 {
        let state = client_press_asking(client_framed_state("Steam"), asks);
        assert!(
            !presentation(&state, 1).maximized && drag_state(&state).is_some(),
            "asks={asks}"
        );
        assert!(
            !presentation(&client_release(state), 1).maximized,
            "asks={asks}"
        );
    }

    for asks in [1, 3] {
        let first = client_click_asking(client_framed_state("Steam"), asks);
        assert!(!presentation(&first, 1).maximized, "asks={asks}");
        let second = client_press_asking(first, asks);
        assert_eq!(
            (
                presentation(&second, 1).maximized,
                window_rectangle(&second, 1)
            ),
            (true, desk_area())
        );
        assert!(drag_state(&second).is_none(), "asks={asks}");
    }

    let maxed = window_request(
        client_framed_state("Steam"),
        1,
        WindowStateRequest::Maximize,
    );
    assert!(presentation(&maxed, 1).maximized);
    let restored = client_press_asking(client_click_asking(maxed, 2), 2);
    assert!(!presentation(&restored, 1).maximized && window_rectangle(&restored, 1) != desk_area());

    let state = client_click_asking(client_click_asking(client_framed_state("Steam"), 1), 1);
    assert!(presentation(&state, 1).maximized);
    let third = client_press_asking(state, 1);
    assert_stays_maximized(&third, desk_area(), true);
    let fourth = client_press_asking(client_release(third), 1);
    assert!(drag_state(&fourth).is_none() && !presentation(&fourth, 1).maximized);

    let ff = window_request(
        client_framed_state("Firefox"),
        1,
        WindowStateRequest::Maximize,
    );
    let filled = window_rectangle(&ff, 1);
    assert_stays_maximized(&client_click_asking(ff, 1), filled, false);
}

#[test]
fn client_title_bar_pair_rejections_and_invalidation() {
    let cases = [
        "unlisted_app",
        "empty_app_id",
        "moved_pointer",
        "intervening_bare_press",
        "expired_interval",
        "explicit_grab_offset",
    ];
    for case in cases {
        let state = match case {
            "unlisted_app" => {
                let first = client_click_asking(client_framed_state("Firefox"), 1);
                let placed = window_rectangle(&first, 1);
                let second = client_press_asking(first, 1);
                assert_eq!(window_rectangle(&second, 1), placed, "case {case}");
                second
            }
            "empty_app_id" => {
                client_press_asking(client_click_asking(client_framed_state(""), 1), 1)
            }
            "moved_pointer" => {
                let mut first = client_click_asking(client_framed_state("Steam"), 1);
                first.pointer = pt(700.0, 400.0);
                client_press_asking(first, 1)
            }
            "intervening_bare_press" => {
                let first = client_click_asking(client_framed_state("Steam"), 1);
                let mid = client_release(client_pointer_button(
                    first,
                    DesktopPointerButtonState::Pressed,
                ));
                client_press_asking(mid, 1)
            }
            "expired_interval" => {
                let state = client_framed_state("Steam");
                let expired = InputTime {
                    epoch: 1,
                    micros: test_input_time().micros
                        - TITLE_BAR_TOGGLE_INTERVAL.as_micros() as u64
                        - 1_000,
                };
                let origin =
                    MovePressOrigin::CurrentHeld(seeddesk_core::desktop_protocol::PointerPress {
                        sequence: TEST_INPUT_SEQUENCE.with(Cell::get),
                        time: expired,
                        button: PRIMARY_POINTER_BUTTON,
                        position: state.pointer,
                    });
                arm_client_title_bar_press(ClientTitleBarPress {
                    press: TitleBarPress {
                        window: 1,
                        at: state.pointer,
                        maximized: false,
                        pressed: expired,
                    },
                    origin,
                    answered: false,
                });
                client_press_asking(state, 1)
            }
            "explicit_grab_offset" => {
                let anchored = |s: DesktopState| {
                    let s = client_pointer_button(s, DesktopPointerButtonState::Pressed);
                    client_release(drag_event(
                        s,
                        move_request_with_offset(1, Some(pt(10.0, 10.0))),
                    ))
                };
                anchored(anchored(client_framed_state("Steam")))
            }
            _ => unreachable!(),
        };
        assert!(!presentation(&state, 1).maximized, "case {case}");
        if case != "explicit_grab_offset" {
            assert!(drag_state(&state).is_some(), "case {case}");
        }
    }
}

#[test]
fn title_bar_focus_occlusion_and_span_clipping() {
    let mut state = framed_state();
    push_cover_window(
        &mut state,
        2,
        "second",
        rect(900, 150, 400, 400),
        WindowDecoration::Server,
    );
    state.focused_window = Some(2);
    let state = migrate_state(state);
    assert_eq!(top_window_id(&state), Some(2));
    let (x, y) = strip_point(window_title_bar(&state.windows[0]).unwrap());
    let (state, _) = press_at(state, x, y);
    assert_eq!(
        (state.focused_window, top_window_id(&state)),
        (Some(1), Some(1))
    );

    let with_cover = |base: &DesktopState, r: Rect| {
        let mut s = base.clone();
        push_cover_window(&mut s, 2, "second", r, WindowDecoration::Client);
        migrate_state(s)
    };
    let base = framed_state();
    let bar = framed_bar(&base);
    let mut full = with_cover(&base, base.windows[0].rectangle);
    full.pointer = center_of(bar);
    assert!(title_bar_at(&full).is_none() && title_bar_spans(&full, 0, bar).is_empty());

    let mut close_lit = framed_state();
    let close = framed_control(&close_lit, TitleControl::Close);
    close_lit.pointer = center_of(close);
    assert_eq!(
        title_bar_at(&close_lit),
        Some((1, Some(TitleControl::Close)))
    );
    assert_eq!(title_bar_at(&with_cover(&close_lit, close)), None);

    let partial = with_cover(
        &base,
        rect(bar.x + bar.width / 2, bar.y, bar.width, bar.height),
    );
    assert_eq!(
        title_bar_spans(&partial, 0, bar),
        vec![Rect {
            width: bar.width / 2,
            ..bar
        }]
    );

    let whole = rect(0, 0, 100, 100);
    assert_eq!(
        subtract_rectangle(whole, rect(200, 200, 10, 10)),
        vec![whole]
    );
    assert!(subtract_rectangle(whole, whole).is_empty());
    let middle = subtract_rectangle(whole, rect(40, 40, 20, 20));
    assert_eq!(
        middle.iter().map(|p| p.width * p.height).sum::<i32>(),
        100 * 100 - 20 * 20
    );
    assert!(middle.iter().all(|p| p.width > 0 && p.height > 0));

    for height in [1, title_bar_height(), title_bar_height() + 1, 400, 1080] {
        let mut after = base.clone();
        after.windows[0].rectangle.height = height;
        after.windows[0].rectangle.y = 0;
        validate_migration(&base, &migrate_state(after))
            .unwrap_or_else(|e| panic!("h={height}: {e:#}"));
    }
}

#[test]
fn title_bar_controls_and_resize_corner_priority() {
    let state = framed_state();
    let window = state.windows[0].rectangle;
    let corner = pt(f64::from(window.right() - 2), f64::from(window.y + 2));
    assert!(framed_control(&state, TitleControl::Close).contains(corner));
    let state = motion_to(state, corner.x, corner.y);
    let top_right = edges(
        Some(HorizontalResizeEdge::Right),
        Some(VerticalResizeEdge::Top),
    );
    assert_eq!(
        (active_resize_zone(&state), title_bar_at(&state)),
        (Some(top_right), Some((1, None)))
    );

    let (state, action) = pointer_down_at(state, corner.x, corner.y);
    assert_eq!(
        (action, resize_state(&state).map(|r| (r.window, r.edges))),
        (DesktopAction::None, Some((1, top_right)))
    );
    let state = motion_to(state, corner.x + 40.0, corner.y - 20.0);
    assert_eq!(window_rectangle(&state, 1), rect(200, 130, 640, 420));
    let state = release_at(state, corner.x + 40.0, corner.y - 20.0);
    assert_eq!(resize_state(&state), None);
    let sized = window_rectangle(&state, 1);
    let state = motion_to(state, 500.0, 400.0);
    assert!(window_rectangle(&state, 1) == sized && state.windows.iter().any(|e| e.id == 1));

    let mut centered = framed_state();
    for control in TITLE_CONTROLS {
        centered.pointer = center_of(framed_control(&centered, control));
        assert_eq!(
            (resize_zone_at(&centered), title_bar_at(&centered)),
            (None, Some((1, Some(control))))
        );
    }

    let mut maxed = framed_state();
    maximize_window(&mut maxed, 1);
    let mut maxed = migrate_state(maxed);
    let win = maxed.windows[0].rectangle;
    maxed.pointer = pt(f64::from(win.right() - 1), f64::from(win.y));
    assert_eq!(
        (resize_zone_at(&maxed), title_bar_at(&maxed)),
        (None, Some((1, Some(TitleControl::Close))))
    );

    let mut rel = framed_state();
    rel.pointer = corner;
    assert!(resize_zone_at(&rel).is_some());
    handle_pointer_press(&mut rel, None, RESIZE_BUTTON, false);
    assert!(resize_state(&rel).is_none() && drag_state(&rel).is_none());
}

fn controlled_window_beside_mixed_scale_seams() -> DesktopState {
    let mut state = framed_state();
    state.outputs = vec![
        rect(0, 0, 1966, 823),
        rect(0, 823, 1920, 1080),
        rect(1920, 823, 1920, 1080),
    ];
    rehome_displays(&mut state);
    for (display, scale) in state.displays.iter_mut().zip([175, 200, 100]) {
        display.scale_percent = scale;
    }
    state.windows[0].rectangle = rect(2000, 900, 1440, 900);
    state
        .remote_input
        .push(remote_input_for(1, false, None, Vec::new(), "Scene one", 0));
    migrate_state(state)
}

const SPLIT_PLACES: [(i32, i32); 7] = [
    (1903, 863),
    (1910, 1300),
    (1200, 955),
    (1000, 500),
    (3000, 1400),
    (-700, 1000),
    (300, -5),
];

fn carried_to(state: &DesktopState, (x, y): (i32, i32)) -> DesktopState {
    let from = state.windows[0].rectangle;
    let grab = pt(f64::from(from.x + 700), f64::from(from.y + 10));
    take_armed_title_bar_press();
    let (mut state, _) = pointer_down_button_at(state.clone(), grab.x, grab.y, RESIZE_BUTTON);
    for pos in [
        Point {
            x: grab.x - 40.0,
            ..grab
        },
        pt(f64::from(x + 700), f64::from(y + 10)),
    ] {
        let before = state;
        state = drag_event(
            before.clone(),
            DesktopEvent::PointerMotion { position: pos },
        );
        validate_migration(&before, &state)
            .unwrap_or_else(|e| panic!("carry {:?}: {e:#}", state.windows[0].rectangle));
    }
    assert_eq!(
        (state.windows[0].rectangle.x, state.windows[0].rectangle.y),
        (x, y)
    );
    state
}

#[test]
fn title_bar_and_remote_frame_clipping_across_seams_and_mirrors() {
    let outputs = vec![rect(0, 0, 1966, 823), rect(4, 823, 1920, 1080)];
    let mut before = framed_state();
    before.outputs = outputs.clone();
    rehome_displays(&mut before);
    before.displays[0].scale_percent = 175;
    before.displays[1].scale_percent = 200;
    before.windows[0].rectangle = rect(452, 823, 1000, 680);
    before = migrate_state(before);

    let mut after = before.clone();
    after.windows[0].rectangle.y -= 1;
    after = migrate_state(after);
    validate_migration(&before, &after).expect("crossing uneven seam validates");
    let close = framed_control(&after, TitleControl::Close);
    assert_eq!(
        close,
        rect(1418, 822, title_button_width(), title_bar_height())
    );
    for part in [
        Rect { height: 1, ..close },
        Rect {
            y: outputs[1].y,
            height: title_bar_height() - 1,
            ..close
        },
    ] {
        assert!(after.scene.iter().any(|e| {
            e.rectangle == SceneRect::from_logical(part)
                && e.rgba == title_bar_rgba()
                && e.pointer_opaque
        }));
    }

    for paused in [false, true] {
        let mut state = controlled_window_beside_mixed_scale_seams();
        state.remote_input[0].paused = paused;
        let state = migrate_state(state);
        let color = if paused {
            remote_control_paused_rgba()
        } else {
            shell_rgba(|p| p.remote_control_tint(0))
        };
        for place in SPLIT_PLACES {
            let after = carried_to(&state, place);
            let window = after.windows[0].rectangle;
            for band in area(window).edges(edge_width()) {
                let band = rect(band.x, band.y, band.width, band.height);
                for output in &after.outputs {
                    if let Some(part) = rectangle_intersection(band, *output) {
                        let hits = after
                            .scene
                            .iter()
                            .filter(|e| {
                                e.rectangle == SceneRect::from_logical(part) && e.rgba == color
                            })
                            .count();
                        assert_eq!(hits, 1, "paused={paused} place={place:?} part={part:?}");
                    }
                }
            }
        }
    }

    let mut covered = controlled_window_beside_mixed_scale_seams();
    covered.windows[0].rectangle.x = 1500;
    push_cover_window(
        &mut covered,
        2,
        "cover",
        rect(1800, 1700, 300, 150),
        WindowDecoration::Client,
    );
    let cover_rect = covered.windows[1].rectangle;
    covered.focused_window = Some(2);
    let after = migrate_state(covered.clone());
    validate_migration(&covered, &after).expect("covered frame validates");
    let color = shell_rgba(|p| p.remote_control_tint(0));
    assert!(after.scene.iter().any(|e| e.rgba == color));
    assert!(after
        .scene
        .iter()
        .filter(|e| e.rgba == color)
        .all(|e| !e.rectangle.intersects(cover_rect)));

    let mut mirrored = controlled_window_beside_mixed_scale_seams();
    let mut mirror = mirrored.displays[2].clone();
    mirror.name = "card0-DP-4".to_owned();
    mirror.mirror_of = Some(mirrored.displays[2].name.clone());
    mirrored.displays.push(mirror);
    let third = mirrored.outputs[2];
    mirrored.outputs.push(third);
    let mirrored = migrate_state(mirrored);
    let top = SceneRect::from_logical(Rect {
        height: edge_width(),
        ..mirrored.windows[0].rectangle
    });
    assert_eq!(
        mirrored
            .scene
            .iter()
            .filter(|e| e.rectangle == top && e.rgba == color)
            .count(),
        1
    );
}

#[test]
fn an_agents_pointer_is_cut_to_the_displays_it_stands_across() {
    let mut before = controlled_window_beside_mixed_scale_seams();
    before.windows[0].rectangle.x = 1500;
    before = migrate_state(before);
    let window = before.windows[0].rectangle;
    assert!(before.windows[0]
        .presentation
        .frame
        .inset(window)
        .contains(pt(1917.0, 1200.0)));
    let at = |mut state: DesktopState, rectangle: Rect, x: i32, y: i32| {
        state.windows[0].rectangle = rectangle;
        let content = state.windows[0].presentation.frame.inset(rectangle);
        state.remote_input[0].regions = vec![rectangle];
        state.remote_input[0].pointer =
            Some(pt(f64::from(x - content.x), f64::from(y - content.y)));
        let after = migrate_state(state.clone());
        validate_migration(&state, &after).unwrap_or_else(|e| panic!("({x}, {y}): {e:#}"));
        after
    };

    let seam = at(before.clone(), window, 1917, 1200);
    for out in [1, 2] {
        assert!(seam
            .appearance
            .foreground
            .iter()
            .any(|e| e.rectangle.fits(seam.outputs[out])));
    }
    let color = shell_rgba(|p| p.remote_control_tint(0));
    assert!(seam.appearance.foreground.iter().all(|e| e.rgba == color));
    let widths: i64 = seam
        .appearance
        .foreground
        .iter()
        .map(|e| i64::from(e.rectangle.width))
        .sum();
    let whole = (0..17).map(|r| 1 + r / 2).sum::<i64>() * i64::from(SCENE_UNITS_PER_PIXEL);
    assert_eq!(widths, whole);

    assert!(!at(before.clone(), Rect { y: 500, ..window }, 1917, 815)
        .appearance
        .foreground
        .is_empty());
    let hanging = Rect { x: 3000, ..window };
    assert!(!at(before.clone(), hanging, 3836, 1200)
        .appearance
        .foreground
        .is_empty());
    assert!(at(before, hanging, 3900, 1200)
        .appearance
        .foreground
        .is_empty());
}

#[test]
fn window_minimize_restore_and_way_back_invariants() {
    let state = desk_state();
    assert_eq!(state.focused_window, Some(1));
    let button = window_button(&state, 1);
    let min = window_request(state, 1, WindowStateRequest::Minimize);
    assert_eq!(
        (
            presentation(&min, 1).shown,
            min.focused_window,
            window_button(&min, 1)
        ),
        (false, Some(2), button)
    );
    assert!(min
        .scene
        .iter()
        .any(|e| e.rectangle == SceneRect::from_logical(button) && e.rgba == panel_inset_rgba()));
    assert!(min.windows[..2].iter().all(|w| w.mapped));

    let (restored, action) = press_in(min.clone(), window_button(&min, 1));
    assert_eq!(
        (action, presentation(&restored, 1).shown),
        (DesktopAction::None, true)
    );
    assert_eq!(
        (restored.focused_window, top_window_id(&restored)),
        (Some(1), Some(1))
    );
    validate_migration(&min, &restored).expect("unminimize validates");

    let mut hidden_all = min.clone();
    hidden_all.windows[1].presentation.shown = false;
    hidden_all.focused_window = None;
    hidden_all.pointer = pt(398.0, 150.0);
    assert!(resize_zone_at(&hidden_all).is_none() && active_resize_zone(&hidden_all).is_none());

    let mut narrow = min;
    narrow.outputs[0] = rect(0, 0, 200, 600);
    rehome_displays(&mut narrow);
    let before = narrow.clone();
    let narrow = migrate_state(narrow);
    assert!(window_strip(shell_outputs(&narrow)[0]).is_none() && presentation(&narrow, 1).shown);
    validate_migration(&before, &narrow).expect("restoring stranded window validates");

    let mut ov = desk_state();
    ov.windows = (1..=60)
        .map(|id| lone_window_at(id, TERMINAL_APPLICATION_ID))
        .collect();
    ov.focused_window = Some(1);
    let ov = migrate_state(ov);
    assert!(!listed_windows(desk_shell(), &ov).contains(&60));
    let mut ov = window_request(ov, 60, WindowStateRequest::Minimize);
    assert!(!presentation(&ov, 60).shown);
    reveal_bar_target(&mut ov, 0, &BarTarget::Window(60));
    assert!(displayed_window_buttons(&ov, 0)
        .iter()
        .any(|b| b.available && b.entry.windows.contains(&60)));
    let btn = window_button(&ov, 60);
    let (mut ov, _) = press_in(ov, btn);
    assert!(presentation(&ov, 60).shown);
    ov = pointing_at(ov, centre_of(desk_strip()));
    displayed_bar_projection(&ov, 0).unwrap();
    ov.windows.push(lone_window_at(61, TERMINAL_APPLICATION_ID));
    ov = migrate_state(ov);
    assert!(!displayed_bar_projection(&ov, 0)
        .unwrap()
        .entries
        .iter()
        .any(|e| e.windows.contains(&61)));
    assert!(presentation(&window_request(ov, 61, WindowStateRequest::Minimize), 61).shown);
}

#[test]
fn window_maximize_work_area_and_straddling_screen_selection() {
    let state = desk_state();
    let floating = window_rectangle(&state, 1);
    let maxed = window_request(state, 1, WindowStateRequest::Maximize);
    assert_eq!(
        (
            window_rectangle(&maxed, 1),
            presentation(&maxed, 1).maximized
        ),
        (desk_area(), true)
    );
    assert_eq!(
        owned_generation_state(&maxed).restored.get(&1).copied(),
        Some(floating)
    );

    let maxed_again = window_request(maxed.clone(), 1, WindowStateRequest::Maximize);
    assert_eq!(
        owned_generation_state(&maxed_again)
            .restored
            .get(&1)
            .copied(),
        Some(floating)
    );
    let unmaxed = window_request(maxed_again, 1, WindowStateRequest::Unmaximize);
    assert_eq!(
        (
            window_rectangle(&unmaxed, 1),
            presentation(&unmaxed, 1).maximized
        ),
        (floating, false)
    );
    assert!(owned_generation_state(&unmaxed).restored.is_empty());

    let mut resized = maxed;
    resized.outputs[0] = rect(0, 0, 1280, 720);
    rehome_displays(&mut resized);
    let resized = migrate_state(resized);
    assert_eq!(
        window_rectangle(&resized, 1),
        work_area(shell_outputs(&resized)[0])
    );

    let mut two = two_desk_state();
    let straddling = rect(1_620, 100, 900, 600);
    two.windows[0].rectangle = straddling;
    let two = migrate_state(two);
    assert_eq!(window_rectangle(&two, 1), straddling);
    let two = window_request(two, 1, WindowStateRequest::Maximize);
    assert_eq!(window_rectangle(&two, 1), work_area(shell_outputs(&two)[1]));
    assert_eq!(
        window_rectangle(&window_request(two, 1, WindowStateRequest::Unmaximize), 1),
        straddling
    );
}

#[test]
fn maximized_window_drag_restore_and_resize_edge_policy() {
    let mut state = window_request(desk_state(), 1, WindowStateRequest::Maximize);
    let floating = owned_generation_state(&state).restored[&1];
    state.pointer = pt(960.0, 10.0);
    let before = state.clone();
    let state = drag_event(state, window_move_request(1));
    assert_stays_maximized(&state, desk_area(), true);
    let state = motion_to(state, 970.0, 30.0);
    let c = window_rectangle(&state, 1);
    assert!(
        !presentation(&state, 1).maximized
            && (c.width, c.height) == (floating.width, floating.height)
    );
    assert_eq!(c.x + c.width / 2, 970);
    let expected_drag = window_drag(
        1,
        272,
        state.pointer.x - f64::from(c.x),
        state.pointer.y - f64::from(c.y),
    );
    assert_eq!(drag_state(&state), Some(expected_drag));
    validate_migration(&before, &state).expect("drag unmaximize validates");

    let maxed = window_request(desk_state(), 2, WindowStateRequest::Maximize);
    let filled = window_rectangle(&maxed, 2);
    let area = desk_area();
    let (mut checked, action) = press_at(
        maxed.clone(),
        f64::from(area.right()) - 2.0,
        f64::from(area.y + area.height / 2),
    );
    assert_eq!(
        (
            action,
            resize_zone_at(&checked),
            active_resize_zone(&checked),
            resize_state(&checked)
        ),
        (DesktopAction::None, None, None, None)
    );
    assert_eq!(
        (
            presentation(&checked, 2).maximized,
            window_rectangle(&checked, 2)
        ),
        (true, filled)
    );
    checked.pointer = pt(398.0, 150.0);
    assert_eq!(resize_zone_at(&checked), None);

    let mut unmaxed = window_request(maxed, 2, WindowStateRequest::Unmaximize);
    unmaxed.pointer = pt(398.0, 150.0);
    assert!(!presentation(&unmaxed, 2).maximized);
    assert_eq!(
        resize_zone_at(&unmaxed),
        Some((2, edges(Some(HorizontalResizeEdge::Right), None)))
    );

    let (state, _) = pointer_down_at(desk_state(), 398.0, 150.0);
    assert_eq!(resize_state(&state).map(|r| r.window), Some(2));
    let (state, _) = right_press_in(state.clone(), window_button(&state, 2));
    let (state, action) = press_in(state.clone(), menu_row(&shown_menu(&state), "Maximize"));
    assert!(action == DesktopAction::None && presentation(&state, 2).maximized);
    let state = motion_to(state, 600.0, 150.0);
    assert_eq!(
        (resize_state(&state), window_rectangle(&state, 2)),
        (None, desk_area())
    );
}

#[test]
fn window_fullscreen_lifecycle_and_screen_tracking() {
    let state = desk_state();
    let floating = window_rectangle(&state, 1);
    let fs = window_request(state, 1, WindowStateRequest::Fullscreen);
    let p = presentation(&fs, 1);
    assert_eq!(
        (window_rectangle(&fs, 1), p.fullscreen, p.maximized),
        (desk_output(), true, false)
    );
    assert!(
        p.frame.is_none()
            && owned_generation_state(&fs).restored.get(&1).copied() == Some(floating)
    );

    let fs_again = window_request(fs.clone(), 1, WindowStateRequest::Fullscreen);
    assert_eq!(
        owned_generation_state(&fs_again).restored.get(&1).copied(),
        Some(floating)
    );
    let unfs = window_request(fs_again, 1, WindowStateRequest::Unfullscreen);
    assert_eq!(
        (
            window_rectangle(&unfs, 1),
            presentation(&unfs, 1).fullscreen
        ),
        (floating, false)
    );
    let g = owned_generation_state(&unfs);
    assert!(g.restored.is_empty() && g.refilled.is_empty());

    let mut tracked = fs.clone();
    tracked.outputs[0] = rect(0, 0, 1280, 720);
    rehome_displays(&mut tracked);
    let tracked = migrate_state(tracked);
    assert_eq!(window_rectangle(&tracked, 1), tracked.outputs[0]);

    let mut edge_check = fs;
    let screen = desk_output();
    edge_check.pointer = pt(
        f64::from(screen.right()) - 2.0,
        f64::from(screen.y + screen.height / 2),
    );
    assert_eq!(resize_zone_at(&edge_check), None);

    let maxed_fs = window_request(
        window_request(desk_state(), 1, WindowStateRequest::Maximize),
        1,
        WindowStateRequest::Fullscreen,
    );
    assert_eq!(
        (
            window_rectangle(&maxed_fs, 1),
            presentation(&maxed_fs, 1).maximized
        ),
        (desk_output(), false)
    );
    assert_eq!(
        owned_generation_state(&maxed_fs)
            .refilled
            .iter()
            .copied()
            .collect::<Vec<_>>(),
        vec![1]
    );
    let back_maxed = window_request(maxed_fs.clone(), 1, WindowStateRequest::Unfullscreen);
    let p = presentation(&back_maxed, 1);
    assert_eq!(
        (window_rectangle(&back_maxed, 1), p.maximized, p.fullscreen),
        (desk_area(), true, false)
    );
    assert!(owned_generation_state(&back_maxed).refilled.is_empty());
    assert_eq!(
        window_rectangle(
            &window_request(back_maxed, 1, WindowStateRequest::Unmaximize),
            1
        ),
        floating
    );

    let mut dragged = maxed_fs;
    dragged.pointer = pt(960.0, 10.0);
    let dragged = drag_event(dragged, window_move_request(1));
    assert!(
        presentation(&dragged, 1).fullscreen
            && owned_generation_state(&dragged).pending_drag.is_some()
    );
    let dragged = motion_to(dragged, 970.0, 30.0);
    let p = presentation(&dragged, 1);
    let c = window_rectangle(&dragged, 1);
    assert!(
        !p.fullscreen && !p.maximized && (c.width, c.height) == (floating.width, floating.height)
    );
    assert!(owned_generation_state(&dragged).refilled.is_empty());
}

#[test]
fn fullscreen_bar_covering_input_and_stacking_policy() {
    let mut two = two_desk_state();
    two.windows[0].rectangle = rect(1_920, 100, 400, 300);
    let two = window_request(migrate_state(two), 1, WindowStateRequest::Fullscreen);
    let outs = shell_outputs(&two);
    assert!(outs[0].bar && outs[0].shows_bar() && outs[1].bar && !outs[1].shows_bar());
    assert_eq!(work_area(outs[1]).height, work_area(outs[0]).height);
    assert!(
        shell_outputs(&window_request(two, 1, WindowStateRequest::Unfullscreen))
            .iter()
            .all(|o| o.shows_bar())
    );

    let mut state = ticked_desk_state();
    focus_and_raise(&mut state, 1);
    let (button, clock) = (window_button(&state, 1), desk_clock_box());
    let fs = window_request(state, 1, WindowStateRequest::Fullscreen);
    assert!(!shell_outputs(&fs)[0].shows_bar());

    let (p1, a1) = press_in(fs.clone(), button);
    assert!(
        a1 == DesktopAction::None && presentation(&p1, 1).shown && presentation(&p1, 1).fullscreen
    );
    let (p2, a2) = press_in(fs.clone(), clock);
    assert!(a2 == DesktopAction::None && calendar_state(&p2).is_none());

    let mut revealed = fs;
    focus_and_raise(&mut revealed, 2);
    let revealed = migrate_state(revealed);
    assert!(presentation(&revealed, 1).fullscreen && shell_outputs(&revealed)[0].shows_bar());
    let (p3, a3) = press_in(revealed, clock);
    assert!(a3 == DesktopAction::None && calendar_state(&p3).is_some());

    let min_fs = window_request(
        window_request(desk_state(), 2, WindowStateRequest::Minimize),
        1,
        WindowStateRequest::Fullscreen,
    );
    assert!(
        !shell_outputs(&min_fs)[0].shows_bar()
            && !presentation(&min_fs, 2).shown
            && window_has_button(&min_fs, 2)
    );
    assert!(
        !presentation(
            &window_request(min_fs, 1, WindowStateRequest::Unfullscreen),
            2
        )
        .shown
    );

    let max_fs = window_request(
        window_request(desk_state(), 2, WindowStateRequest::Maximize),
        1,
        WindowStateRequest::Fullscreen,
    );
    assert_eq!(window_rectangle(&max_fs, 2), desk_area());
    assert_eq!(
        window_rectangle(
            &window_request(max_fs, 1, WindowStateRequest::Unfullscreen),
            2
        ),
        desk_area()
    );
}

#[test]
fn window_state_requests_ignored_when_locked_dragged_or_absent() {
    let locked = migrate_state(with_lock(desk_state()));
    for req in [
        WindowStateRequest::Minimize,
        WindowStateRequest::Maximize,
        WindowStateRequest::Unmaximize,
    ] {
        assert_eq!(
            window_request(locked.clone(), 1, req).windows,
            locked.windows,
            "{req:?}"
        );
    }

    let dragging = drag_event(desk_state(), window_move_request(1));
    assert!(drag_state(&dragging).is_some());
    let attempted = window_request(dragging.clone(), 1, WindowStateRequest::Maximize);
    assert_eq!(
        (
            window_rectangle(&attempted, 1),
            presentation(&attempted, 1).maximized
        ),
        (window_rectangle(&dragging, 1), false)
    );

    let base = desk_state();
    for window in [3, 999] {
        let ans = window_request(base.clone(), window, WindowStateRequest::Minimize);
        assert_eq!(
            (&ans.windows, ans.focused_window),
            (&base.windows, base.focused_window),
            "{window}"
        );
    }
}

#[test]
fn sci_fi_title_controls_keep_the_cut_corner_edge_and_input_targets() {
    use seeddesk_ui::appearance::theme::ThemeName;
    use seeddesk_ui::appearance::{self as visual, Snapshot, TextSize};
    let _restore = AppearanceGuard::capture();
    let _clock = StableTargetClock::new();
    for size in TextSize::CHECKED {
        for contrast in [false, true] {
            let mut snap = Snapshot::default();
            snap.preferences.theme = ThemeName::new("sci-fi").unwrap();
            snap.preferences.text_size = size;
            snap.preferences.high_contrast = contrast;
            snap.preferences.background = visual::Background::Solid {
                rgb: [0x0b, 0x18, 0x27],
            };
            visual::adopt(snap);
            for control in [
                TitleControl::Close,
                TitleControl::Maximize,
                TitleControl::Minimize,
            ] {
                let mut state = framed_state();
                state.focused_window = None;
                state.outputs = vec![rect(0, 0, 640, 240)];
                rehome_displays(&mut state);
                state.windows[0].rectangle = rect(32, 32, 512, 130);
                state = migrate_state(state);
                let (bar, button) = (framed_bar(&state), framed_control(&state, control));
                state = pointer_event(
                    state,
                    DesktopEvent::PointerMotion {
                        position: centre_of(button),
                    },
                )
                .0;
                fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
                let _ = advance_motion(&mut state, SETTLED_TRANSITIONS_MICROS);
                refresh_scene(&mut state);
                let pic = style_gallery::scene_picture(&state);
                let px = |x: i32, y: i32| -> [u8; 4] {
                    pic.pixels[(y as usize * pic.width + x as usize) * 4..][..4]
                        .try_into()
                        .unwrap()
                };
                for y in [bar.y, bar.bottom() - 1] {
                    assert_eq!(
                        px(bar.x + bar.width / 2, y),
                        px(button.x + button.width / 2, y),
                        "{size:?} {contrast} {control:?}"
                    );
                }
                assert_eq!(
                    px(bar.x, bar.y),
                    px(bar.right() - 1, bar.y),
                    "{size:?} {contrast}"
                );
                if std::env::var_os("SEEDDESK_APP_FRAME_DIR").is_some() {
                    let tag = format!(
                        "sci-fi-title-{control:?}-text-{}{}",
                        size.percent(),
                        if contrast { "-contrast" } else { "" }
                    );
                    style_gallery::keep_scene(&state, &tag);
                }
                assert_eq!(title_bar_at(&state), Some((1, Some(control))));
                let (after, action) = press_in(state, button);
                let settle = |s| {
                    pointer_event(
                        s,
                        DesktopEvent::Wake {
                            elapsed_micros: SETTLED_TRANSITIONS_MICROS,
                        },
                    )
                };
                match control {
                    TitleControl::Close => {
                        assert_eq!(action, DesktopAction::None);
                        let (asked, action) = settle(after);
                        assert_eq!(
                            action,
                            DesktopAction::RequestWindow {
                                window: 1,
                                request: WindowRequest::Close
                            }
                        );
                        // Nobody takes the window away: it stands again, and
                        // has the keyboard back, before the next desktop.
                        pointer_event(
                            asked,
                            DesktopEvent::Wake {
                                elapsed_micros: CLOSE_HOLD_MICROS,
                            },
                        );
                    }
                    TitleControl::Minimize => assert!(!presentation(&settle(after).0, 1).shown),
                    TitleControl::Maximize => assert!(presentation(&after, 1).maximized),
                }
            }
        }
    }
}

fn two_chat_controlled_windows() -> DesktopState {
    let mut state = framed_state();
    let mut second = state.windows[0].clone();
    second.id = 2;
    second.title = "Sketch".to_owned();
    second.rectangle.x = 900;
    let mut mutator = state.windows[0].clone();
    mutator.id = 3;
    mutator.title = "Mutator".to_owned();
    mutator.application_id = Some(MUTATOR_APPLICATION_ID.to_owned());
    mutator.rectangle = rect(0, 0, 150, 100);
    state.windows.insert(0, mutator);
    state.windows.push(second);
    for (window, label, tint) in [(1, "Scene one", 1), (2, "Scene two", 4)] {
        state.remote_input.push(remote_input_for(
            window,
            false,
            None,
            Vec::new(),
            label,
            tint,
        ));
    }
    migrate_state(state)
}

fn badge_of(state: &DesktopState, window: u64) -> Option<WindowBadge> {
    window_badge(
        state,
        state.windows.iter().find(|r| r.id == window).unwrap(),
    )
}

fn press_badge(state: DesktopState, window: u64) -> (DesktopState, DesktopAction) {
    let c = center_of(badge_of(&state, window).unwrap().rectangle);
    press_at(state, c.x, c.y)
}

fn scene_elements_in(state: &DesktopState, area: Rect, rgba: [u8; 4]) -> usize {
    let a = SceneRect::from_logical(area);
    state
        .scene
        .iter()
        .filter(|e| {
            e.rgba == rgba
                && e.rectangle.x >= a.x
                && e.rectangle.y >= a.y
                && e.rectangle.x + e.rectangle.width <= a.x + a.width
                && e.rectangle.y + e.rectangle.height <= a.y + a.height
        })
        .count()
}

#[test]
fn chat_controlled_window_badges_appearance_and_press_routing() {
    let state = two_chat_controlled_windows();
    let tints = [
        shell_rgba(|p| p.remote_control_tint(1)),
        shell_rgba(|p| p.remote_control_tint(4)),
    ];
    assert_ne!(tints[0], tints[1]);
    for (idx, (window, text)) in [(1, "Chat: Scene one"), (2, "Chat: Scene two")]
        .into_iter()
        .enumerate()
    {
        let badge = badge_of(&state, window).unwrap();
        assert_eq!(badge.text, text);
        let rec = state.windows.iter().find(|r| r.id == window).unwrap();
        let bar = window_title_bar(rec).unwrap();
        assert!(
            badge.rectangle.x >= bar.x && badge.rectangle.right() <= title_controls(bar)[0].1.x
        );
        assert!(badge.rectangle.y >= bar.y && badge.rectangle.bottom() <= bar.bottom());
        assert!(scene_elements_in(&state, badge.rectangle, tints[idx]) > 0);
        assert_eq!(
            scene_elements_in(&state, badge.rectangle, tints[1 - idx]),
            0
        );
        assert!(
            scene_elements_in(
                &state,
                Rect {
                    height: 2,
                    ..rec.rectangle
                },
                tints[idx]
            ) > 0
        );
    }

    let mut unnamed = two_chat_controlled_windows();
    unnamed.remote_input[0].label.clear();
    let unnamed = migrate_state(unnamed);
    assert!(badge_of(&unnamed, 1).is_none() && badge_of(&unnamed, 2).is_some());

    let mut locked = two_chat_controlled_windows();
    let _ = lock_desktop(&mut locked);
    let locked = migrate_state(locked);
    assert!(
        owned_generation_state(&locked).locked()
            && badge_of(&locked, 1).is_none()
            && badge_of(&locked, 2).is_none()
    );

    let (focused, action) = press_badge(two_chat_controlled_windows(), 2);
    assert_eq!(
        (action, focused.focused_window, top_window_id(&focused)),
        (
            DesktopAction::PressWindowBadge { window: 2 },
            Some(3),
            Some(3)
        )
    );

    let mut closed = two_chat_controlled_windows();
    closed.windows.retain(|w| w.id != 3);
    let (mut starting, action) = press_badge(closed, 2);
    assert!(matches!(
        expect_batch_ref(&action),
        [DesktopAction::PressWindowBadge { window: 2 }, DesktopAction::LaunchApplication { application_id, .. }]
            if application_id == MUTATOR_APPLICATION_ID
    ));
    update_generation_state(&mut starting, |g| {
        g.launches.waiting[0].rectangle = rect(0, 0, 1, 1)
    });
    assert_eq!(
        press_badge(starting, 1).1,
        DesktopAction::PressWindowBadge { window: 1 }
    );

    let mut other = two_chat_controlled_windows();
    update_generation_state(&mut other, |g| {
        g.desktops.windows.get_mut(&3).unwrap().desktop = 1
    });
    assert!(!owned_generation_state(&other).window_on_shown_desktop(3));
    let (switched, action) = press_badge(other, 2);
    assert_eq!(
        (action, switched.focused_window),
        (DesktopAction::PressWindowBadge { window: 2 }, Some(3))
    );
    assert!(owned_generation_state(&switched).window_on_shown_desktop(3));
}

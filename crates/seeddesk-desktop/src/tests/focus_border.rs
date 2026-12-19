/// A rectangle standing free in the middle of the desk fixture's display,
/// clear of every screen edge, so a whole ring has room around it.
fn free_standing() -> Rect {
    rect(500, 300, 400, 300)
}

fn bordered_desk_state() -> DesktopState {
    let mut state = desk_state();
    state.windows[0].rectangle = free_standing();
    state.windows[1].rectangle = Rect {
        x: 1100,
        ..free_standing()
    };
    let state = migrate_state(state);
    assert_eq!(state.focused_window, Some(1));
    assert_eq!(window_rectangle(&state, 1), free_standing());
    state
}

/// Focused border bands are returned in focus_border_bands order; that green is unique in the
/// shell, and reversing the top-to-bottom scene recovers composition order.
fn border_bands(state: &DesktopState) -> Vec<SceneRect> {
    state
        .scene
        .iter()
        .rev()
        .filter(|element| element.rgba == focus_border_rgba())
        .map(|element| element.rectangle)
        .collect()
}

fn whole_border(rectangle: Rect) -> Vec<SceneRect> {
    focus_border_bands(rectangle)
        .map(SceneRect::from_logical)
        .to_vec()
}

#[test]
fn the_focused_window_wears_a_green_ring_just_outside_it() {
    let before = desk_state();
    let state = bordered_desk_state();
    let window = window_rectangle(&state, 1);
    for band in focus_border_bands(window) {
        assert!(
            state.scene.iter().any(|element| {
                element.rectangle == SceneRect::from_logical(band)
                    && element.rgba == focus_border_rgba()
                    && !element.pointer_opaque
            }),
            "the focused window must wear the band {band:?}"
        );
    }
    assert_eq!(
        border_bands(&state).len(),
        4,
        "a ring clear of every screen edge is drawn whole and drawn once"
    );
    for band in border_bands(&state) {
        assert!(
            !band.intersects(window),
            "band {band:?} covers pixels the client drew; the ring stands outside \
             the window, because the scene stands above it"
        );
    }
    validate_migration(&before, &state)
        .expect("the bordered scene must pass broker migration validation");
}

#[test]
fn the_border_keeps_edge_ink_across_its_full_width() {
    use seeddesk_ui::appearance::{self as visual, Ink, TextSize};

    let clear = free_standing();
    let clipped = rect(2, 1, 400, 300);
    let large = TextSize::LARGEST;
    for (name, size, contrast, custom, width, window) in [
        ("bobbin", TextSize::STANDARD, true, None, 3, clear),
        ("letterpress", large, true, None, 4, clear),
        ("vitrail", TextSize::STANDARD, true, None, 3, clear),
        ("bobbin", large, true, Some(i32::MAX), 4, clipped),
        ("bobbin", TextSize::SMALLEST, true, Some(0), 1, clear),
        ("bobbin", large, false, Some(i32::MIN), 1, clear),
        ("bobbin", large, false, Some(i32::MAX), 4, clear),
    ] {
        let mut theme = visual::theme::named(name).unwrap();
        if let Some(value) = custom {
            theme.shape.shell.focus_ring = value;
        }
        let _guard = AppearanceGuard::published(theme, |snapshot| {
            snapshot.preferences.text_size = size;
            snapshot.preferences.high_contrast = contrast;
            snapshot.preferences.reduced_motion = true;
        });
        let before = desk_state();
        let mut state = before.clone();
        state.windows[0].rectangle = window;
        state.windows[1].rectangle.x = 1100;
        let state = migrate_state(state);
        validate_migration(&before, &state).unwrap();
        assert_eq!(focus_border_width(), width);
        let ink = if contrast {
            visual::contrasted_premultiplied(focus_border_rgba(), Ink::Edge)
        } else {
            focus_border_rgba()
        };
        for scene in [&state.scene, &state.capture_scene] {
            let output = SceneRect::from_logical(desk_output());
            for band in whole_border(window)
                .into_iter()
                .filter_map(|band| band.intersection(output))
            {
                let mut pieces = Vec::new();
                let area = i64::from(band.width) * i64::from(band.height);
                let mut covered = 0;
                for solid in scene {
                    if let Some(piece) = solid.rectangle.intersection(band) {
                        assert!(!solid.pointer_opaque);
                        // Solids are front to back. In ordinary contrast the
                        // shadow may cross the band only behind the full ring.
                        if !contrast && solid.rgba[3] < 255 {
                            assert_eq!(covered, area, "shadow in front of {name} at {piece:?}");
                            continue;
                        }
                        assert_eq!(solid.rgba, ink, "{name} at {piece:?}");
                        assert_eq!(piece, solid.rectangle);
                        assert!(pieces
                            .iter()
                            .all(|other| piece.intersection(*other).is_none()));
                        covered += i64::from(piece.width) * i64::from(piece.height);
                        pieces.push(piece);
                    }
                }
                assert_eq!(covered, area, "{name} at {band:?}");
            }
        }
    }
}

#[test]
fn the_border_follows_the_keyboard_from_one_window_to_another() {
    let state = bordered_desk_state();
    let first = window_rectangle(&state, 1);
    let second = window_rectangle(&state, 2);
    assert_eq!(
        border_bands(&state),
        whole_border(first),
        "only the window holding the keyboard wears a border"
    );
    let state = drag_event(
        state,
        pointer_button_on(
            272,
            pt(
                f64::from(second.x + second.width / 2),
                f64::from(second.y + second.height / 2),
            ),
            DesktopPointerButtonState::Pressed,
            Some(2),
        ),
    );
    assert_eq!(state.focused_window, Some(2));
    assert_eq!(border_bands(&state), whole_border(second));
}

#[test]
fn a_maximized_window_wears_no_border() {
    let bordered = bordered_desk_state();
    assert!(!border_bands(&bordered).is_empty());
    let state = window_request(bordered, 1, WindowStateRequest::Maximize);
    assert!(presentation(&state, 1).maximized);
    assert!(
        border_bands(&state).is_empty(),
        "a window filling its work area has nowhere to wear a border, and the \
         bar it reaches down to is not that place"
    );
    let state = window_request(state, 1, WindowStateRequest::Unmaximize);
    assert!(!presentation(&state, 1).maximized);
    assert_eq!(border_bands(&state).len(), 4);
}

#[test]
fn a_window_covering_a_whole_display_wears_no_border() {
    // Hiding the second display's bar makes its work area the whole screen, exercising
    // window_fills_its_screen's geometry-only branch (neither maximized nor fullscreen).
    let mut state = two_desk_state();
    let hidden = state.displays[1].name.clone();
    update_persistent_state(&mut state, |persistent| {
        persistent.hidden_bars.insert(hidden);
    });
    state.windows[0].rectangle = state.outputs[1];
    let state = migrate_state(state);
    assert_eq!(state.focused_window, Some(1));
    assert_eq!(
        window_rectangle(&state, 1),
        state.outputs[1],
        "the window must be left covering the whole second display"
    );
    assert!(!presentation(&state, 1).maximized);
    assert!(
        border_bands(&state).is_empty(),
        "a window with no screen left outside it wears no border, on its own \
         display or on the one beside it"
    );
}

#[test]
fn a_border_against_the_desktop_edge_keeps_only_what_is_on_screen() {
    let mut state = desk_state();
    state.windows[0].rectangle = rect(0, 0, 400, 300);
    let state = migrate_state(state);
    let window = window_rectangle(&state, 1);
    assert_eq!(
        border_bands(&state),
        vec![
            SceneRect::from_logical(rect(
                0,
                window.bottom(),
                window.width + focus_border_width(),
                focus_border_width()
            )),
            SceneRect::from_logical(rect(window.right(), 0, focus_border_width(), window.height)),
        ],
        "the bands above and left of a corner-slammed window left the screen, \
         and the one below it keeps only the part that did not"
    );
}

#[test]
fn a_window_nobody_can_see_wears_no_border() {
    let state = bordered_desk_state();
    let put_away = window_request(state.clone(), 1, WindowStateRequest::Minimize);
    assert!(!presentation(&put_away, 1).shown);
    assert_eq!(put_away.focused_window, Some(2));
    assert_eq!(
        border_bands(&put_away),
        whole_border(window_rectangle(&put_away, 2))
    );
    // The broker gives a fresh window the keyboard before its client has
    // committed a first buffer. Nothing of it is on screen yet, so there
    // is nothing for a border to stand around.
    let mut unmapped = state;
    unmapped.focused_window = Some(3);
    let unmapped = migrate_state(unmapped);
    assert_eq!(unmapped.focused_window, Some(3));
    assert!(border_bands(&unmapped).is_empty());
}

#[test]
fn the_bar_covers_the_border_of_a_window_standing_against_it() {
    let mut state = bordered_desk_state();
    state.windows[0].rectangle = Rect {
        y: desk_area().bottom() - free_standing().height,
        ..free_standing()
    };
    let state = migrate_state(state);
    let bar = SceneRect::from_logical(bar_rect(shell(desk_output())));
    let under_the_bar = border_bands(&state)
        .into_iter()
        .filter(|band| band.intersects(bar_rect(shell(desk_output()))))
        .collect::<Vec<_>>();
    assert_eq!(
        under_the_bar.len(),
        1,
        "the window's lower band must be the one that reaches into the bar"
    );
    // The scene is handed over top to bottom, so the element that covers
    // another is the earlier one.
    let bar_index = state
        .scene
        .iter()
        .position(|element| element.rectangle == bar && element.rgba == bar_rgba())
        .expect("the scene must carry the bar");
    for band in under_the_bar {
        let index = state
            .scene
            .iter()
            .position(|element| element.rectangle == band)
            .expect("the scene must carry the band it was just read from");
        assert!(
            bar_index < index,
            "the bar must stand over band {band:?}: a window's border is that \
             window's own chrome, not another layer of the shell"
        );
    }
    use seeddesk_ui::appearance as visual;
    for name in ["letterpress", "kintsugi"] {
        let _guard = AppearanceGuard::published(visual::theme::named(name).unwrap(), |snapshot| {
            snapshot.preferences.reduced_motion = true;
        });
        let mut themed = bordered_desk_state();
        let edge = bar_rect(shell(desk_output())).y;
        let window = &mut themed.windows[0].rectangle;
        window.y = edge - window.height;
        let seam = SceneRect::from_logical(rect(window.x + 10, edge, 1, 1));
        let themed = migrate_state(themed);
        for scene in [&themed.scene, &themed.capture_scene] {
            let top = scene
                .iter()
                .find(|s| s.rectangle.intersection(seam).is_some())
                .unwrap();
            assert_eq!(top.rgba, focus_border_rgba(), "{name}");
            assert!(!top.pointer_opaque);
        }
    }
}

fn ringed_under_a_framed_neighbour() -> DesktopState {
    let mut state = desk_state();
    state.windows[0].rectangle = free_standing();
    state.windows[1].decoration = WindowDecoration::Server;
    state.windows[1].rectangle = rect(
        free_standing().right() - 20,
        free_standing().y + 100,
        400,
        300,
    );
    let state = migrate_state(state);
    assert_eq!(state.focused_window, Some(1));
    assert_eq!(window_rectangle(&state, 1), free_standing());
    state
}

#[test]
fn the_ring_stands_over_the_title_bar_of_the_window_in_front_of_it() {
    let state = ringed_under_a_framed_neighbour();
    let bar = window_title_bar(&state.windows[1]).expect("the neighbour is framed");
    // The right-hand band, which is the one that neighbour was placed over.
    let band = focus_border_bands(window_rectangle(&state, 1))[3];
    let probe = pt(f64::from(band.x) + 0.5, f64::from(bar.y + bar.height / 2));
    assert!(
        band.contains(probe) && bar.contains(probe),
        "the fixture must really stand the neighbour's strip across the ring"
    );
    // The scene is handed over top to bottom, so the first element covering
    // a point is the one that shows there.
    let covering = state
        .scene
        .iter()
        .find(|element| element.rectangle.contains(probe))
        .expect("the shell composed something at a point it draws both of these at");
    assert_eq!(
        covering.rgba,
        focus_border_rgba(),
        "the ring must show over the neighbour's title bar: this scene already \
         stands over that neighbour's client, so a strip of its chrome cutting the \
         ring leaves the mark broken rather than covered"
    );
}

#[test]
fn a_curtained_desktop_wears_no_border() {
    let mut state = bordered_desk_state();
    assert!(!border_bands(&state).is_empty());
    update_generation_state(&mut state, |generation| {
        generation.lock = Some(Lock::default())
    });
    let state = migrate_state(state);
    assert_eq!(state.focused_window, None);
    assert!(
        border_bands(&state).is_empty(),
        "the curtain owns the screen, and names no window behind it"
    );
}

#[test]
fn value_labels_read_the_way_the_hardware_reports_them() {
    assert_eq!(refresh_label(mode(1920, 1080, 60_000)), "60.00 Hz");
    assert_eq!(refresh_label(mode(1920, 1080, 59_940)), "59.94 Hz");
    assert_eq!(refresh_label(mode(1920, 1080, 143_856)), "143.85 Hz");
    assert_eq!(scale_label(100), "1.00");
    assert_eq!(scale_label(125), "1.25");
    assert_eq!(scale_label(400), "4.00");
    assert_eq!(resolution_label(mode(3840, 2160, 60_000)), "3840x2160");
}

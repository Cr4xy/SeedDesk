fn shown_text_button(
    state: DesktopState,
    (x, y): (f64, f64),
    button: u32,
    pressed: bool,
) -> (DesktopState, DesktopAction) {
    let button_state = if pressed {
        DesktopPointerButtonState::Pressed
    } else {
        DesktopPointerButtonState::Released
    };
    let response = handle_request(
        BrokerRequest::Event {
            state,
            event: pointer_button_event(button, Point { x, y }, button_state),
        },
        &DesktopPolicy::default(),
    );
    let (state, action) = expect_updated(response);
    (state, action)
}

fn shown_text_drag(
    state: DesktopState,
    from: (f64, f64),
    to: (f64, f64),
) -> (DesktopState, DesktopAction) {
    let (state, _) = shown_text_button(state, from, PRIMARY_POINTER_BUTTON, true);
    let state = motion_to(state, (from.0 + to.0) / 2.0, (from.1 + to.1) / 2.0);
    let state = motion_to(state, to.0, to.1);
    shown_text_button(state, to, PRIMARY_POINTER_BUTTON, false)
}

fn shown_text_copied(state: DesktopState) -> (DesktopState, Option<String>) {
    let (state, action, consumed) = ring_key(state, MOD_CTRL, COPY_EVDEV_CODE);
    let copied = match action {
        DesktopAction::SetClipboard { mut contents, .. } if consumed => {
            match contents.remove(0).source {
                ClipboardSource::Text { text } => Some(text),
                other => panic!("the selection copies text: {other:?}"),
            }
        }
        _ => None,
    };
    (state, copied)
}

fn shown_text_clipboard(action: DesktopAction) -> Option<String> {
    let DesktopAction::SetClipboard { mut contents, .. } = action else {
        return None;
    };
    match contents.remove(0).source {
        ClipboardSource::Text { text } => Some(text),
        _ => None,
    }
}

fn shown_text_hold_alt(state: &mut DesktopState, alt: bool) {
    state.input_routing.modifiers.alt = alt;
    HELD_MODIFIERS.with(|modifiers| modifiers.set(state.input_routing.modifiers));
}

fn shown_text_detail() -> (DesktopState, notifications::PublishedNotification) {
    shown_text::reset();
    let (mut state, notification) = notification_detail_state();
    shown_text_hold_alt(&mut state, false);
    (state, notification)
}

fn shown_text_body_row(state: &DesktopState, n: usize) -> (Rect, f64) {
    let layout = open_notification_detail(state).expect("the detail stands open");
    let (rectangle, _) = layout
        .lines
        .iter()
        .filter(|(_, line)| line.part == NotificationDetailPart::Body && line.line.is_some())
        .nth(n)
        .expect("the body has rows enough");
    (
        *rectangle,
        f64::from(rectangle.y) + f64::from(rectangle.height) / 2.0,
    )
}

#[test]
fn a_drag_across_text_the_shell_shows_selects_it_and_ctrl_c_copies_it() {
    let _clock = StableTargetClock::new();
    let (state, notification) = shown_text_detail();
    let (row, y) = shown_text_body_row(&state, 0);
    let (state, action) = shown_text_drag(
        state,
        (f64::from(row.x) + 0.5, y),
        (f64::from(row.x) + 70.0, y),
    );
    assert_eq!(action, DesktopAction::None, "the release does nothing else");
    let (_, copied) = shown_text_copied(state);
    let copied = copied.expect("the drag selected text");
    assert!(
        notification.body.starts_with(&copied) && copied.starts_with("Chosen"),
        "the start of the body: {copied:?}"
    );
}

#[test]
fn a_wrapped_paragraph_the_shell_shows_copies_without_its_wrap_breaks() {
    let _clock = StableTargetClock::new();
    let (state, notification) = shown_text_detail();
    let (first, y) = shown_text_body_row(&state, 0);
    let (third, last_y) = shown_text_body_row(&state, 2);
    let (state, _) = shown_text_drag(
        state,
        (f64::from(first.x) + 0.5, y),
        (f64::from(third.right()) + 4.0, last_y),
    );
    let (_, copied) = shown_text_copied(state);
    let copied = copied.expect("the drag selected three rows");
    assert!(
        !copied.contains('\n'),
        "one paragraph copies as one: {copied:?}"
    );
    assert!(
        notification.body.starts_with(&copied),
        "the rows join as the paragraph ran: {copied:?}"
    );
}

#[test]
fn a_shell_control_keeps_its_plain_press_and_alt_selects_its_text() {
    let _clock = StableTargetClock::new();
    let (state, notification) = shown_text_detail();
    let copy = open_notification_detail(&state).unwrap().copy;
    let at = centre_of(copy);
    let (state, action) = press_button_at(state, at.x, at.y, PRIMARY_POINTER_BUTTON);
    assert!(
        shown_text_clipboard(action).is_some_and(|copied| copied.contains(&notification.body)),
        "the Copy button still copies the notification"
    );
    let label = ui_static("Copy");
    let width = f64::from(text_width(detail_font(), label));
    let from = (at.x - width / 2.0 + 0.5, at.y);
    let to = (at.x + width / 2.0 + 2.0, at.y);
    let (state, _) = shown_text_drag(state, from, to);
    let (state, copied) = shown_text_copied(state);
    assert_ne!(
        copied.as_deref(),
        Some(label),
        "a plain drag on a control selects nothing"
    );
    let mut state = state;
    shown_text_hold_alt(&mut state, true);
    let (mut state, action) = shown_text_drag(state, from, to);
    shown_text_hold_alt(&mut state, false);
    assert_eq!(
        action,
        DesktopAction::None,
        "an Alt drag is the selection's alone"
    );
    let (_, copied) = shown_text_copied(state);
    assert_eq!(copied.as_deref(), Some(label));
}

#[test]
fn a_right_press_on_a_shell_control_offers_to_copy_its_text() {
    let _clock = StableTargetClock::new();
    let (state, _) = shown_text_detail();
    let copy = open_notification_detail(&state).unwrap().copy;
    let at = centre_of(copy);
    let (state, _) = shown_text_button(state, (at.x, at.y), SECONDARY_POINTER_BUTTON, true);
    let (state, _) = shown_text_button(state, (at.x, at.y), SECONDARY_POINTER_BUTTON, false);
    let (_, menu, _) = shown_text::open_copy_menu(&state).expect("the menu opened");
    assert_eq!(menu.rows.len(), 1);
    assert_eq!(menu.rows[0].label, ui_static(shown_text::COPY_TEXT_LABEL));
    let row = centre_of(menu.rows[0].rectangle);
    let (state, action) = press_button_at(state, row.x, row.y, PRIMARY_POINTER_BUTTON);
    assert_eq!(
        shown_text_clipboard(action).as_deref(),
        Some(ui_static("Copy"))
    );
    assert!(shown_text::open_copy_menu(&state).is_none(), "and closed");
}

#[test]
fn the_clocks_settings_open_and_close_with_no_selection_or_copy_menu_in_the_way() {
    let _clock = StableTargetClock::new();
    shown_text::reset();
    let mut state = ticked_desk_state();
    shown_text_hold_alt(&mut state, false);
    refresh_scene(&mut state);
    // A right press that opens a panel of its own is the clock's alone: no
    // Copy text menu opens over the panel.
    let clock = centre_of(desk_clock_box());
    let (state, _) = shown_text_button(state, (clock.x, clock.y), SECONDARY_POINTER_BUTTON, true);
    let (state, _) = shown_text_button(state, (clock.x, clock.y), SECONDARY_POINTER_BUTTON, false);
    let (_, _, rows) = time_settings_layout(&state).expect("the clock's settings opened");
    assert!(
        shown_text::open_copy_menu(&state).is_none(),
        "the right press was the clock's alone"
    );
    let close_label = ui_static("Close");
    assert!(
        shown_text::shown()
            .lines()
            .iter()
            .any(|line| &*line.text == close_label),
        "the panel's Close row is shown text"
    );
    // The press on Close is the control's: it selects nothing, and Close
    // closes the panel.
    let _bar_button_clock = HeldBarButtonClock::at_now();
    let close = centre_of(*rows.last().expect("the panel has rows"));
    let (state, _) = shown_text_button(state, (close.x, close.y), PRIMARY_POINTER_BUTTON, true);
    assert!(!shown_text::holding(), "the press selects nothing");
    let (state, _) = shown_text_button(state, (close.x, close.y), PRIMARY_POINTER_BUTTON, false);
    assert!(
        time_settings_layout(&state).is_none(),
        "Close closed the panel"
    );
    assert!(
        shown_text::shown()
            .lines()
            .iter()
            .all(|line| &*line.text != close_label),
        "and the closed panel's text is shown no more"
    );
}

#[test]
fn the_copy_text_menu_goes_away_on_escape_or_a_press_elsewhere() {
    let _clock = StableTargetClock::new();
    let (state, _) = shown_text_detail();
    let at = centre_of(open_notification_detail(&state).unwrap().copy);
    let (state, _) = shown_text_button(state, (at.x, at.y), SECONDARY_POINTER_BUTTON, true);
    assert!(shown_text::open_copy_menu(&state).is_some());
    let (state, _, consumed) = ring_key(state, MOD_NONE, ESCAPE_EVDEV_CODE);
    assert!(consumed);
    assert!(shown_text::open_copy_menu(&state).is_none());
    let (state, _) = shown_text_button(state, (at.x, at.y), SECONDARY_POINTER_BUTTON, true);
    let (row, y) = shown_text_body_row(&state, 0);
    let (state, _) = press_button_at(state, f64::from(row.x) + 2.0, y, PRIMARY_POINTER_BUTTON);
    assert!(shown_text::open_copy_menu(&state).is_none());
}

#[test]
fn a_selected_line_holds_still_while_its_press_is_held() {
    let _clock = StableTargetClock::new();
    for (private, revoke) in [(false, false), (true, false), (false, true)] {
        let (mut state, _) = shown_text_detail();
        if revoke {
            theme_access::grant_for_test(&mut state, &[theme_access::Operation::ReactToWindows]);
            refresh_scene(&mut state);
            assert!(theme_access::allows(
                &state,
                theme_access::Operation::ReactToWindows
            ));
        }
        let (row, y) = shown_text_body_row(&state, 0);
        let (state, _) = shown_text_button(
            state,
            (f64::from(row.x) + 0.5, y),
            PRIMARY_POINTER_BUTTON,
            true,
        );
        let mut state = motion_to(state, f64::from(row.x) + 60.0, y);
        let shown = state.scene_id;
        assert!(shown_text::holding());
        close_notification_detail();
        refresh_scene(&mut state);
        assert_eq!(state.scene_id, shown, "the selected text holds still");
        if private || revoke {
            state.target_geometry.caret_sensitive = private;
            if revoke {
                theme_access::grant_for_test(&mut state, &[]);
            }
            refresh_scene(&mut state);
            assert_ne!(
                state.scene_id, shown,
                "protection or revocation retires the old scene"
            );
            assert!(
                shown_text::holding(),
                "the release still belongs to the selection"
            );
        }
        let (state, _) = shown_text_button(
            state,
            (f64::from(row.x) + 60.0, y),
            PRIMARY_POINTER_BUTTON,
            false,
        );
        assert!(!shown_text::holding());
        assert_ne!(
            state.scene_id, shown,
            "the change is shown once the press ends"
        );
        let (_, copied) = shown_text_copied(state);
        assert!(
            copied.is_none_or(|copied| !copied.starts_with("Chosen")),
            "and the selection of text no longer shown is dropped"
        );
    }
}

#[test]
fn withheld_selection_keeps_the_microphone_foreground_copy() {
    let _clock = StableTargetClock::new();
    let (mut state, _) = shown_text_detail();
    status_with_sound(
        &state,
        &sound::StandInMachine {
            activity: Some(sound::CaptureActivity {
                known: true,
                microphone_running: 1,
                ..sound::CaptureActivity::default()
            }),
            ..ordinary_machine()
        },
    );
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    refresh_scene(&mut state);
    assert!(
        !state.appearance.foreground.is_empty(),
        "recording shows microphone foreground copy before selection press"
    );
    let expected_foreground = state.appearance.foreground.clone();
    let (row, y) = shown_text_body_row(&state, 0);
    let (state, _) = shown_text_button(
        state,
        (f64::from(row.x) + 0.5, y),
        PRIMARY_POINTER_BUTTON,
        true,
    );
    let mut state = motion_to(state, f64::from(row.x) + 60.0, y);
    let shown = state.scene_id;
    assert!(shown_text::holding());
    // Selected text vanishes while press is held: scene stays withheld and
    // foreground keeps the microphone copy.
    close_notification_detail();
    refresh_scene(&mut state);
    assert_eq!(state.scene_id, shown, "the selected text holds still");
    assert_eq!(
        state.appearance.foreground, expected_foreground,
        "withheld composition must keep the microphone copy in the foreground"
    );
    let _ = shown_text_button(
        state,
        (f64::from(row.x) + 60.0, y),
        PRIMARY_POINTER_BUTTON,
        false,
    );
}

#[test]
fn the_pointer_over_selectable_shell_text_is_the_text_cursor() {
    let _clock = StableTargetClock::new();
    let (state, _) = shown_text_detail();
    let (row, y) = shown_text_body_row(&state, 0);
    let mut state = motion_to(state, f64::from(row.x) + 4.0, y);
    assert_eq!(shown_text::cursor(&mut state), Some(PointerCursor::Text));
    let at = centre_of(open_notification_detail(&state).unwrap().copy);
    let mut state = motion_to(state, at.x, at.y);
    assert_eq!(
        shown_text::cursor(&mut state),
        None,
        "a control keeps its own"
    );

    shown_text::reset();
    let mut state = framed_state();
    refresh_scene(&mut state);
    let title = shown_text::shown()
        .lines()
        .iter()
        .find(|line| &*line.text == "Report")
        .expect("the window's title is drawn")
        .bounds();
    let at = centre_of(rect(title.x, title.y, title.width, title.height));
    let mut state = motion_to(state, at.x, at.y);
    assert_eq!(title_bar_at(&state), Some((1, None)));
    assert_eq!(
        shown_text::cursor(&mut state),
        None,
        "the window's title keeps the title bar's cursor"
    );
    let (state, _) = shown_text_button(state, (at.x, at.y), PRIMARY_POINTER_BUTTON, true);
    assert!(!shown_text::holding(), "the title starts no text selection");
    assert_eq!(
        drag_state(&state).map(|drag| drag.window),
        Some(1),
        "the press takes hold of the window"
    );
    let (state, _) = shown_text_button(state, (at.x, at.y), PRIMARY_POINTER_BUTTON, false);
    let (_, copied) = shown_text_copied(state);
    assert_eq!(copied, None, "the window title was not selected");
}

#[test]
fn nothing_the_lock_screen_shows_is_recorded() {
    let _clock = StableTargetClock::new();
    let (mut state, _) = shown_text_detail();
    assert!(!shown_text::shown().is_empty());
    let _ = lock_desktop(&mut state);
    refresh_scene(&mut state);
    assert!(shown_text::shown().is_empty());
}

#[test]
fn a_fields_text_is_never_recorded() {
    let field = rect(10, 10, 200, 24);
    let geometry = ShellTextGeometry::new(
        body_font(),
        "typed into a field",
        seeddesk_ui::text_layout::Caret::default(),
        None,
        None,
        field,
        field,
    );
    let grid = OutputGrid {
        output: rect(0, 0, 400, 100),
        scale_percent: 100,
    };
    let mut elements = Vec::new();
    let ((), drawn) = shown_text::recording(|| {
        geometry.paint(&mut elements, grid, body_font(), text_rgba());
    });
    assert!(!elements.is_empty(), "the field's text was drawn");
    assert!(drawn.is_empty(), "and not recorded");
}

#[test]
fn a_label_shown_shortened_copies_whole() {
    let font = body_font();
    let whole = "a name far too long for the little room the shell has for it";
    let fitted = fitted_text(font, whole, 80);
    assert!(fitted.ends_with(LABEL_CUT_MARK));
    let line = shell_line(font, &fitted);
    let ((), drawn) = shown_text::recording(|| {
        shown_text::record_line(&line, (&fitted, None), (0, 0), 0);
    });
    let grid_state = desk_state();
    let shown = shown_text::assemble(&grid_state, (&[], &[]), (&drawn, &[]));
    assert_eq!(shown.lines().len(), 1);
    assert_eq!(shown.lines()[0].whole.as_deref(), Some(whole));
}

fn notification_detail_state() -> (DesktopState, notifications::PublishedNotification) {
    close_notification_detail();
    close_tray_overflow();
    let mut state = desk_state();
    let mut notification =
        published_notification(501, "Chosen message", &[("default", "Open chosen")]);
    // Published bodies are already normalized by the provider. Keep this
    // complete accepted paragraph within its bound and long enough to scroll.
    notification.body = (0..80)
        .map(|line| format!("Chosen paragraph {line} 界界界. "))
        .collect::<String>();
    notification.body.push_str("FINAL-LINE-🦉 end");
    assert!(notification.body.chars().count() <= notifications::MAX_BODY_CHARS);
    assert!(
        notification.is_valid(),
        "the fixture is a provider-accepted snapshot"
    );
    add_notification(&mut state, notification.clone(), true);
    open_notification_center(&mut state, 0);
    // Observe the actual target first, then cross its shield on the manual
    // input clock. A generation wake alone does not advance that clock.
    refresh_scene(&mut state);
    fix_keyboard_clock(keyboard_now() + BAR_SETTLE);
    let detail = notification_center_layout(&state).unwrap().rows[0].detail;
    let at = centre_of(detail);
    let (state, action) = press_button_at(state, at.x, at.y, PRIMARY_POINTER_BUTTON);
    assert_eq!(action, DesktopAction::None);
    assert!(open_notification_detail(&state).is_some());
    (state, notification)
}

fn notification_detail_copied_text(action: DesktopAction) -> String {
    let DesktopAction::SetClipboard { mut contents, .. } = action else {
        panic!("chosen Copy must publish the complete text: {action:?}");
    };
    let ClipboardSource::Text { text } = contents.remove(0).source else {
        panic!("the notification clipboard value must be text");
    };
    text
}

#[test]
fn notification_detail_keeps_complete_chosen_text_readable_and_copyable_after_close_or_replacement()
{
    let _clock = StableTargetClock::new();
    for replaced in [false, true] {
        let (mut state, notification) = notification_detail_state();
        let expected = format!(
            "{}\n{}\n{}",
            notification.app_name, notification.summary, notification.body
        );
        if replaced {
            let mut replacement = notification.clone();
            replacement.summary = "Replacement is not chosen".to_owned();
            replacement.body = "Different body".to_owned();
            add_notification(&mut state, replacement, true);
        } else {
            update_generation_state(&mut state, |generation| {
                generation.notifications.items[0].active = false;
            });
        }
        refresh_scene(&mut state);
        let layout = open_notification_detail(&state).unwrap();
        assert!(!layout.actions_live);
        assert!(layout.scrollbar.is_some());
        let heard = heard(&state);
        assert!(heard
            .iter()
            .any(|node| node.name == expected.replace('\n', " ")));
        let inventory = shell_ui_inventory(&state);
        validate_widget_inventory_payload(&inventory).unwrap();
        assert!(inventory.nodes_complete);
        assert!(!inventory
            .nodes
            .iter()
            .any(|node| node.label.contains("Chosen paragraph")));
        let action = inventory
            .nodes
            .iter()
            .find(|node| {
                node.sources.first() == Some(&NOTIFICATION_DETAIL_DRAW.source())
                    && node.label == "Notification action"
            })
            .expect("the retired action keeps its visible slot");
        assert!(!action.interaction.supports_press);
        let text = inventory
            .nodes
            .iter()
            .find(|node| node.label == "Notification text")
            .unwrap();
        assert!(
            text.value.is_none(),
            "the diagnostic forest must not disclose notification content"
        );
        let (next, action, consumed) = ring_key(state, MOD_NONE, END_EVDEV_CODE);
        state = next;
        assert!(consumed);
        assert_eq!(action, DesktopAction::None);
        let layout = open_notification_detail(&state).unwrap();
        let last = layout.lines.last().unwrap().1.line.as_ref().unwrap();
        assert_eq!(
            last.source_len,
            notification.body.len(),
            "the complete accepted paragraph remains drawable through its final Unicode text"
        );
        assert!(last
            .carets
            .iter()
            .any(|stop| stop.caret.byte == last.source_len));
        let at = centre_of(layout.copy);
        let (state, action) = press_button_at(state, at.x, at.y, PRIMARY_POINTER_BUTTON);
        assert_eq!(notification_detail_copied_text(action), expected);
        let (_, action, consumed) = ring_key(state, MOD_CTRL, COPY_EVDEV_CODE);
        assert!(consumed);
        assert_eq!(notification_detail_copied_text(action), expected);
        close_notification_detail();
    }
}

#[test]
fn notification_detail_held_copy_or_sender_action_cannot_retarget_a_reopened_replacement() {
    let _clock = StableTargetClock::new();
    for copy in [false, true] {
        let (mut state, notification) = notification_detail_state();
        let layout = open_notification_detail(&state).unwrap();
        let at = centre_of(if copy {
            layout.copy
        } else {
            layout.actions[0].0
        });
        let (next, action) = pointer_down_button_at(state, at.x, at.y, PRIMARY_POINTER_BUTTON);
        state = next;
        assert_eq!(action, DesktopAction::None);
        close_notification_detail();
        close_notification_center(&mut state);
        let mut replacement = notification.clone();
        replacement.body = "New publication at the same key".to_owned();
        add_notification(&mut state, replacement, true);
        open_notification_center(&mut state, 0);
        open_notification_detail_for(&state, &notification.key);
        let layout = open_notification_detail(&state).unwrap();
        assert!(layout.actions_live);
        assert_eq!(
            at,
            centre_of(if copy {
                layout.copy
            } else {
                layout.actions[0].0
            })
        );
        refresh_scene(&mut state);
        let (state, action) = prompt_release_at(state, at);
        assert_eq!(
            action,
            DesktopAction::None,
            "a stale press reached replacement content"
        );
        assert!(open_notification_detail(&state).is_some());
        close_notification_detail();
    }
}

#[test]
fn notification_detail_ring_walks_its_controls_and_sender_actions_refuse_retired_publications() {
    let _clock = StableTargetClock::new();
    let (mut state, _) = notification_detail_state();
    assert_eq!(
        shell_focus::front(&state),
        Some((NOTIFICATION_DETAIL_DRAW, true))
    );
    state = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE).0;
    let stops = ring_stops(&state);
    assert!(stops
        .iter()
        .any(|node| node.label == "Back to notifications"));
    assert!(stops.iter().any(|node| node.label == "Copy notification"));
    assert!(stops
        .iter()
        .all(|node| node.sources.first() == Some(&NOTIFICATION_DETAIL_DRAW.source())));
    let state = ring_key(state, MOD_NONE, ESCAPE_EVDEV_CODE).0;
    let layout = open_notification_detail(&state).unwrap();
    let at = centre_of(layout.actions[0].0);
    let (mut state, _) = pointer_down_button_at(state, at.x, at.y, PRIMARY_POINTER_BUTTON);
    update_generation_state(&mut state, |generation| {
        generation.notifications.items[0].active = false
    });
    refresh_scene(&mut state);
    let (state, action) = prompt_release_at(state, at);
    assert_eq!(action, DesktopAction::None);
    assert!(open_notification_detail(&state).is_some());
    close_notification_detail();
}

/// Previously, the whole notification's scrollbar turned a page under a press
/// beside its thumb, but a press on the thumb took hold of nothing.
#[test]
fn notification_detail_thumb_is_dragged_and_the_text_follows_it() {
    let _clock = StableTargetClock::new();
    let (state, _) = notification_detail_state();
    let layout = open_notification_detail(&state).unwrap();
    let (track, thumb) = layout.scrollbar.expect("the long body scrolls");
    assert_eq!(layout.first, 0);
    assert!(layout.last_first > 0);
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
        Some(RowScrollView::NotificationDetail)
    );
    assert_eq!(
        open_notification_detail(&state).unwrap().first,
        0,
        "the press alone moves nothing"
    );
    let state = move_to(state, pt(grip.x - 120.0, grip.y + travel * 3.0));
    let layout = open_notification_detail(&state).unwrap();
    assert_eq!(
        layout.first, layout.last_first,
        "the thumb carried past its track's end, however far sideways, shows the text's end"
    );
    let state = move_to(state, grip);
    assert_eq!(
        open_notification_detail(&state).unwrap().first,
        0,
        "and carried back, its start"
    );
    let state = release_button(state, PRIMARY_POINTER_BUTTON);
    assert_eq!(row_scroll_drag(), None, "the button up lets the thumb go");
    assert!(open_notification_detail(&state).is_some());
    close_notification_detail();
}

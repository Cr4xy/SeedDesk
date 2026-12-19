/// One six-source public session and an independent single-source session.
/// Starting only the first member exercises Stop during partial graph setup.
fn semantic_share_state(partial: bool) -> (DesktopState, Vec<portal::CaptureApproval>) {
    let (mut state, approvals) = approved_source_set();
    for window in &mut state.windows {
        window.title = format!("Document {}", window.id);
    }
    for (index, approval) in approvals.iter().enumerate() {
        if partial && index > 0 {
            break;
        }
        start_source_set_member(&mut state, approval, 1100 + index as u64);
    }
    let independent = active_portal_capture_state();
    state.captures.extend(independent.captures.clone());
    update_generation_state(&mut state, |generation| {
        generation
            .portal_sessions
            .extend(owned_generation_state(&independent).portal_sessions);
    });
    reset_portal_indicators();
    refresh_scene(&mut state);
    (state, approvals)
}

fn semantic_group_stop(state: &DesktopState) -> WidgetInventoryNode {
    ring_stops(state)
        .into_iter()
        .find(|node| {
            node.label.contains("source-set-client")
                && node
                    .control_id
                    .as_deref()
                    .is_some_and(|id| id.starts_with("portal-share-stop:"))
        })
        .expect("the exact public session is a named Stop on the native ring")
}

fn admit_semantic_ring_stop(state: DesktopState, label: &str) -> DesktopState {
    let (state, _, consumed) = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE);
    assert!(consumed);
    let mut state = walk_to(state, |node| node.label == label);
    let key = key_press(RETURN_EVDEV_CODE);
    assert_eq!(
        handle_shell_focus_key(&mut state, key),
        Some((DesktopAction::None, true))
    );
    state
}

fn finish_semantic_ring_stop(state: DesktopState) -> (DesktopState, DesktopAction) {
    let (state, action, consumed) = expect_key(finish_ring_press(
        DesktopResponse::Key {
            state,
            action: DesktopAction::None,
            consumed: true,
            samples: Vec::new(),
        },
        &desktop_policy(),
    ));
    assert!(consumed);
    (state, action)
}

#[test]
fn reader_share_stop_names_and_stops_the_complete_approved_set_only() {
    let (mut state, approvals) = semantic_share_state(false);
    let stop = semantic_group_stop(&state);
    assert!(stop.label.contains("6 sources"));
    assert!(stop.label.contains("source-set-client"));
    let original_label = stop.label.clone();
    for window in &mut state.windows {
        window.title = "changed title".repeat(100);
    }
    assert_eq!(
        semantic_group_stop(&state).label,
        original_label,
        "every source stays pinned without concatenating a whole set of titles into one action"
    );
    let heard = heard(&state);
    assert!(heard
        .iter()
        .any(|node| node.name == stop.label && node.role == "push button"));
    let (target, action) = reader_press_request(&state, &stop.label);
    assert_eq!(target.control_id, stop.control_id);
    assert_eq!(action, seeddesk_ui::accessibility::Action::Press);
    let pointer = state.pointer;
    let mut actions = Vec::new();
    assert!(reader_press(
        &mut state,
        &mut actions,
        &desktop_policy(),
        &target,
        &action
    ));
    assert!(
        flattened(desktop_actions(actions)).contains(&DesktopAction::StopDesktopCaptures {
            captures: approvals.iter().map(|approval| approval.capture).collect(),
        })
    );
    assert_eq!(state.pointer, pointer);
    assert_eq!(
        portal_share_targets(&state)
            .iter()
            .map(|target| target.capture)
            .collect::<Vec<_>>(),
        vec![91]
    );
}

#[test]
fn native_ring_share_stop_keeps_focus_and_independent_session_identity() {
    let (state, approvals) = semantic_share_state(false);
    let stop = semantic_group_stop(&state);
    let pointer = state.pointer;
    let (state, _, _) = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE);
    let state = walk_to(state, |node| node.control_id == stop.control_id);
    assert!(focused(&heard(&state))
        .iter()
        .any(|node| node.name == stop.label));
    let (state, action, consumed) = ring_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert!(consumed);
    assert!(
        flattened(action).contains(&DesktopAction::StopDesktopCaptures {
            captures: approvals.iter().map(|approval| approval.capture).collect(),
        })
    );
    assert_eq!(ring_index(&state), None);
    assert_eq!(state.pointer, pointer);
    assert_eq!(portal_share_targets(&state).len(), 1);
    assert_eq!(portal_share_targets(&state)[0].capture, 91);
}

#[test]
fn reader_share_stop_rechecks_request_validity_before_the_exact_action() {
    let (mut state, _) = semantic_share_state(false);
    let stop = semantic_group_stop(&state);
    let (target, action) = reader_press_request(&state, &stop.label);
    let before = owned_generation_state(&state).portal_sessions;
    let checked = std::cell::Cell::new(false);
    let mut actions = Vec::new();
    assert!(!reader_press_if(
        &mut state,
        &mut actions,
        &desktop_policy(),
        &target,
        &action,
        || {
            checked.set(true);
            false
        }
    ));
    assert!(
        checked.get(),
        "validity is checked after current target admission"
    );
    assert!(actions.is_empty());
    assert_eq!(owned_generation_state(&state).portal_sessions, before);

    update_generation_state(&mut state, |generation| {
        generation.portal_picker = Some(PortalPicker {
            remember: Default::default(),
            broker_request: 1300,
            request_handle: "/org/freedesktop/portal/desktop/request/1_2/modal".to_owned(),
            application_id: "another-client".to_owned(),
            application_instance: DesktopApplicationInstance::Launch { serial: 1300 },
            origin: None,
            purpose: PortalPickerPurpose::Screenshot,
            allowed_types: portal::SOURCE_MONITOR,
            cursor_mode: portal::CURSOR_HIDDEN,
            first_source: 0,
            selected: None,
            additional_selected: Vec::new(),
        });
    });
    assert!(heard(&state)
        .iter()
        .all(|node| !node.name.contains("source-set-client")));
    assert!(portal_share_semantics::ring_stops(&state).is_empty());
    assert!(!reader_press(
        &mut state,
        &mut actions,
        &desktop_policy(),
        &target,
        &action
    ));
    assert!(actions.is_empty());
    assert_eq!(owned_generation_state(&state).portal_sessions, before);
}

#[test]
fn admitted_share_stops_refuse_replaced_sources_and_owners_without_row_retargeting() {
    for replace_owner in [false, true] {
        let (state, approvals) = semantic_share_state(false);
        let old_stop = semantic_group_stop(&state);
        let (target, reader_action) = reader_press_request(&state, &old_stop.label);
        let mut state = admit_semantic_ring_stop(state, &old_stop.label);
        if replace_owner {
            let replacement = DesktopApplicationInstance::Launch { serial: 900 };
            update_generation_state(&mut state, |generation| {
                generation.portal_sessions[0].application_instance = replacement;
            });
            for capture in &mut state.captures {
                if approvals
                    .iter()
                    .any(|approval| approval.capture == capture.capture)
                {
                    capture.application_instance = Some(replacement);
                }
            }
        } else {
            state = with_window(state, "Replacement", 17);
            let old = &approvals[1];
            let mut replacement = old.source.clone();
            let DesktopCaptureSource::Window { window, .. } = &mut replacement else {
                panic!("the approved source set contains windows");
            };
            *window = 17;
            update_generation_state(&mut state, |generation| {
                generation.portal_sessions[0].additional_approvals[0].source = replacement.clone();
            });
            state
                .captures
                .iter_mut()
                .find(|capture| capture.capture == old.capture)
                .unwrap()
                .source = replacement.identity();
        }
        reset_portal_indicators();
        refresh_scene(&mut state);
        assert_eq!(
            portal_share_targets(&state).len(),
            2,
            "both replacement and independent share are real live targets"
        );
        let new_stop = semantic_group_stop(&state);
        assert_ne!(
            old_stop.control_id, new_stop.control_id,
            "a new full authority never reuses its old opaque ID"
        );
        let before = owned_generation_state(&state).portal_sessions;
        let mut actions = Vec::new();
        assert!(!reader_press(
            &mut state,
            &mut actions,
            &desktop_policy(),
            &target,
            &reader_action
        ));
        assert!(actions.is_empty());
        let (state, action) = finish_semantic_ring_stop(state);
        assert_eq!(
            action,
            DesktopAction::None,
            "the saved native node cannot click its replacement row"
        );
        assert_eq!(owned_generation_state(&state).portal_sessions, before);
        assert_eq!(portal_share_targets(&state).len(), 2);
    }
}

#[test]
fn locked_shares_have_no_reader_or_ring_stop_and_retire_admitted_activation() {
    let (state, _) = semantic_share_state(false);
    let stop = semantic_group_stop(&state);
    let (target, reader_action) = reader_press_request(&state, &stop.label);
    let mut state = admit_semantic_ring_stop(state, &stop.label);
    let _ = lock_desktop(&mut state);
    refresh_scene(&mut state);
    assert!(generation_state(&state).locked());
    assert!(heard(&state)
        .iter()
        .all(|node| !node.name.contains("source-set-client")));
    assert!(ring_stops(&state).iter().all(|node| !node
        .control_id
        .as_deref()
        .is_some_and(|id| id.starts_with("portal-share-stop:"))));
    let mut actions = Vec::new();
    assert!(!reader_press(
        &mut state,
        &mut actions,
        &desktop_policy(),
        &target,
        &reader_action
    ));
    assert!(actions.is_empty());
    let (state, action) = finish_semantic_ring_stop(state);
    assert_eq!(action, DesktopAction::None);
    assert!(generation_state(&state).locked());
}

#[test]
fn reader_share_stop_is_available_during_partial_source_set_setup() {
    let (mut state, approvals) = semantic_share_state(true);
    let stop = semantic_group_stop(&state);
    assert!(stop.label.contains("6 sources") && stop.label.contains("source-set-client"));
    let (target, action) = reader_press_request(&state, &stop.label);
    let mut actions = Vec::new();
    assert!(reader_press(
        &mut state,
        &mut actions,
        &desktop_policy(),
        &target,
        &action
    ));
    assert!(
        flattened(desktop_actions(actions)).contains(&DesktopAction::StopDesktopCaptures {
            captures: approvals.iter().map(|approval| approval.capture).collect(),
        })
    );
    assert!(generation_state(&state)
        .portal_sessions
        .iter()
        .all(|session| session.handle != SOURCE_SET_SESSION));
    assert_eq!(portal_share_targets(&state)[0].capture, 91);
}

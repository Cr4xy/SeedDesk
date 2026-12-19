fn color_request_handle() -> String {
    "/org/freedesktop/portal/desktop/request/1_42/color".into()
}

fn color_fixture() -> DesktopState {
    let mut state = desk_state();
    let instance = DesktopApplicationInstance::Launch { serial: 7 };
    state.windows[0].application_id = Some("trusted-browser".into());
    state.windows[0].application_instance = Some(instance);
    state.focused_window = Some(state.windows[0].id);
    use seeddesk_core::desktop_protocol::{
        DisplayHardwareCapabilities, DisplayHardwareFact as Fact, DisplayMonitorIdentity,
        DisplayMonitorUnknownReason, PhysicalDisplayInfo,
    };
    state.displays[0].physical = Some(PhysicalDisplayInfo {
        incarnation: 3,
        capability_revision: 9,
        monitor: DisplayMonitorIdentity::Unknown {
            reason: DisplayMonitorUnknownReason::Virtual,
        },
        capabilities: DisplayHardwareCapabilities {
            gamma_lut_size: Fact::Absent,
            degamma_lut_size: Fact::Absent,
            ctm: Fact::Absent,
            hdr_output_metadata: Fact::Absent,
            colorspace: Fact::Absent,
            max_bpc: Fact::Absent,
            vrr_capable: Fact::Absent,
            vrr: Fact::Absent,
        },
    });
    let action = portal_service_call(
        &mut state,
        501,
        "trusted-browser",
        instance,
        asking_program("/usr/bin/example", 4242),
        portal::encode_policy_call(portal::PolicyCall::PickColor {
            request_handle: color_request_handle(),
            parent_window: String::new(),
        })
        .unwrap(),
    );
    assert_eq!(action, DesktopAction::None);
    state
}

fn color_click(state: &mut DesktopState, rectangle: Rect) -> DesktopAction {
    state.pointer = pt(
        f64::from(rectangle.x) + f64::from(rectangle.width) / 2.0,
        f64::from(rectangle.y) + f64::from(rectangle.height) / 2.0,
    );
    assert_eq!(
        color_pointer_button(
            state,
            PRIMARY_POINTER_BUTTON,
            true,
            PointerButtonOrigin::Native
        ),
        DesktopAction::None
    );
    color_pointer_button(
        state,
        PRIMARY_POINTER_BUTTON,
        false,
        PointerButtonOrigin::Native,
    )
}

fn color_selecting() -> DesktopState {
    let mut state = color_fixture();
    let confirm = generation_state(&state)
        .portal_color
        .as_ref()
        .unwrap()
        .picker
        .layout()
        .confirm;
    assert_eq!(color_click(&mut state, confirm), DesktopAction::None);
    assert_eq!(
        generation_state(&state)
            .portal_color
            .as_ref()
            .unwrap()
            .phase,
        ColorPhase::Selecting
    );
    state
}

fn color_approved() -> (DesktopState, u64) {
    let mut state = color_selecting();
    state.pointer = Point { x: 20.0, y: 20.0 };
    color_pointer_motion(&mut state);
    let confirm = generation_state(&state)
        .portal_color
        .as_ref()
        .unwrap()
        .picker
        .layout()
        .confirm;
    let action = color_click(&mut state, confirm);
    let portal::PolicyReply::ColorApproved { capture } = portal_reply_from(action) else {
        panic!("one approved pixel");
    };
    (state, capture)
}

fn color_policy(
    state: &mut DesktopState,
    instance: u64,
    request: u64,
    call: portal::PolicyCall,
    descriptor: bool,
) -> DesktopAction {
    handle_portal_service_request(
        state,
        request,
        "trusted-browser".into(),
        DesktopApplicationInstance::Launch { serial: instance },
        asking_program("/usr/bin/example", 4242),
        portal::encode_policy_call(call).unwrap(),
        descriptor,
    )
}

#[test]
fn color_selection_requires_begin_then_a_fresh_target_and_returns_only_one_native_pixel() {
    let mut state = color_fixture();
    assert!(state.appearance.held_desktop_frame.is_none());
    let confirm = generation_state(&state)
        .portal_color
        .as_ref()
        .unwrap()
        .picker
        .layout()
        .confirm;
    color_click(&mut state, confirm);
    let frame = generation_state(&state)
        .portal_color
        .as_ref()
        .unwrap()
        .frame;
    assert_ne!(frame, 0);
    assert_eq!(
        color_click(&mut state, confirm),
        DesktopAction::None,
        "Begin never also confirms a pixel"
    );
    assert_eq!(
        generation_state(&state)
            .portal_color
            .as_ref()
            .unwrap()
            .phase,
        ColorPhase::Selecting
    );
    state.pointer = Point { x: 20.0, y: 20.0 };
    color_pointer_motion(&mut state);
    let pixel = generation_state(&state)
        .portal_color
        .as_ref()
        .unwrap()
        .picker
        .target
        .unwrap();
    let approval = color_click(&mut state, confirm);
    let portal::PolicyReply::ColorApproved { capture } = portal_reply_from(approval) else {
        panic!("approved");
    };
    let write = color_policy(
        &mut state,
        7,
        502,
        portal::PolicyCall::WriteColor {
            request_handle: color_request_handle(),
            capture,
        },
        true,
    );
    let DesktopAction::CaptureHeldImage {
        frame: actual_frame,
        region,
        format,
        ..
    } = write
    else {
        panic!("bounded crop");
    };
    assert_eq!(actual_frame, frame);
    assert_eq!(
        (region.x, region.y, region.width, region.height),
        (pixel.x as u32, pixel.y as u32, 1, 1)
    );
    assert_eq!(format, ClipboardImageFormat::Png);
    assert!(matches!(
        portal_reply_from(
            color_image_captured(&mut state, capture, 1, 1, DesktopCaptureOutcome::Completed)
                .unwrap()
        ),
        portal::PolicyReply::ColorWritten
    ));
    let done = color_policy(
        &mut state,
        7,
        503,
        portal::PolicyCall::CompletePickColor {
            request_handle: color_request_handle(),
            capture,
        },
        false,
    );
    assert_eq!(portal_reply_from(done), portal::PolicyReply::Accepted);
    assert!(generation_state(&state).portal_color.is_none());
}

#[test]
fn color_request_close_and_late_pixels_are_scoped_to_the_exact_owner() {
    let (mut state, capture) = color_approved();
    let wrong = color_policy(
        &mut state,
        8,
        510,
        portal::PolicyCall::CancelRequest {
            request_handle: color_request_handle(),
        },
        false,
    );
    assert_eq!(portal_reply_from(wrong), portal::PolicyReply::Accepted);
    assert!(generation_state(&state).portal_color.is_some());
    let wrong = color_policy(
        &mut state,
        8,
        511,
        portal::PolicyCall::WriteColor {
            request_handle: color_request_handle(),
            capture,
        },
        true,
    );
    assert_eq!(
        portal_reply_from(wrong),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::InvalidState
        }
    );
    let _ = color_policy(
        &mut state,
        7,
        512,
        portal::PolicyCall::WriteColor {
            request_handle: color_request_handle(),
            capture,
        },
        true,
    );
    let _ = color_policy(
        &mut state,
        7,
        513,
        portal::PolicyCall::CancelRequest {
            request_handle: color_request_handle(),
        },
        false,
    );
    assert!(generation_state(&state).portal_color.is_none());
    assert!(
        color_image_captured(&mut state, capture, 1, 1, DesktopCaptureOutcome::Completed).is_none()
    );
    let late = color_policy(
        &mut state,
        7,
        514,
        portal::PolicyCall::CompletePickColor {
            request_handle: color_request_handle(),
            capture,
        },
        false,
    );
    assert_eq!(
        portal_reply_from(late),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::InvalidState
        }
    );
}

#[test]
fn color_authority_migrates_with_its_phase_and_rejects_detached_or_forged_pixels() {
    let mut state = color_selecting();
    state.pointer = Point { x: 20.0, y: 20.0 };
    color_pointer_motion(&mut state);
    let generation = owned_generation_state(&state);
    validate_color_state(&state, &generation, false).unwrap();
    let encoded = serde_json::to_vec(&generation).unwrap();
    let migrated: GenerationState = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(generation, migrated);
    let mut forged = migrated.clone();
    forged
        .portal_color
        .as_mut()
        .unwrap()
        .picker
        .target
        .as_mut()
        .unwrap()
        .x = -1;
    assert!(validate_color_state(&state, &forged, false).is_err());
    let mut replaced = state.clone();
    replaced.displays[0].physical.as_mut().unwrap().incarnation += 1;
    assert!(
        validate_color_state(&replaced, &migrated, false).is_err(),
        "same geometry cannot migrate authority to a replacement output"
    );
    // Both consent admissions use their real gate. Neither can stand behind
    // the other and inherit a release or a frozen source.
    let wallpaper = super::portal_wallpaper::PortalWallpaper {
        broker_request: 590,
        request_handle: "/org/freedesktop/portal/desktop/request/1_42/wallpaper".into(),
        application_id: "trusted-browser".into(),
        application_instance: DesktopApplicationInstance::Launch { serial: 7 },
        origin: asking_program("/usr/bin/example", 4242),
        parent: None,
        target: portal::WallpaperTarget::Background,
        prepared_path: b"/proc/900/root/tmp/fixture/image.rgba".to_vec(),
        applying: false,
    };
    assert!(super::portal_wallpaper::valid(&wallpaper));
    let mut admitted = owned_generation_state(&state);
    assert_eq!(
        portal_reply_from(super::portal_wallpaper::begin(
            &state,
            &mut admitted,
            wallpaper.clone(),
        )),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::Limit
        }
    );
    assert_eq!(admitted.portal_color, generation.portal_color);
    assert!(admitted.portal_wallpaper.is_none());
    let mut other = state.clone();
    let _ = cancel_color(&mut other);
    let mut admitted = owned_generation_state(&other);
    assert_eq!(
        super::portal_wallpaper::begin(&other, &mut admitted, wallpaper.clone()),
        DesktopAction::None
    );
    write_generation_state(&mut other, admitted);
    let blocked = color_policy(
        &mut other,
        7,
        591,
        portal::PolicyCall::PickColor {
            request_handle: color_request_handle(),
            parent_window: String::new(),
        },
        false,
    );
    assert_eq!(
        portal_reply_from(blocked),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::Limit
        }
    );
    assert!(generation_state(&other).portal_color.is_none());
    assert_eq!(
        generation_state(&other).portal_wallpaper.as_ref(),
        Some(&wallpaper)
    );
    assert!(other.appearance.held_desktop_frame.is_none());
    state.appearance.held_desktop_frame = None;
    assert!(validate_color_state(&state, &migrated, false).is_err());
}

#[test]
fn color_ready_result_requires_the_exact_current_output_incarnation_and_capability_identity() {
    for change in 0..3 {
        let (mut state, capture) = color_approved();
        let _ = color_policy(
            &mut state,
            7,
            520,
            portal::PolicyCall::WriteColor {
                request_handle: color_request_handle(),
                capture,
            },
            true,
        );
        assert!(matches!(
            portal_reply_from(
                color_image_captured(&mut state, capture, 1, 1, DesktopCaptureOutcome::Completed)
                    .unwrap()
            ),
            portal::PolicyReply::ColorWritten
        ));
        let physical = state.displays[0].physical.as_mut().unwrap();
        match change {
            0 => physical.incarnation += 1,
            1 => physical.capability_revision += 1,
            2 => {
                physical.monitor = seeddesk_core::desktop_protocol::DisplayMonitorIdentity::Edid {
                    fingerprint: "a".repeat(64),
                    manufacturer: "SAM".into(),
                    product_code: 7,
                    serial_number: None,
                }
            }
            _ => unreachable!(),
        }
        let done = color_policy(
            &mut state,
            7,
            521,
            portal::PolicyCall::CompletePickColor {
                request_handle: color_request_handle(),
                capture,
            },
            false,
        );
        assert_eq!(
            portal_reply_from(done),
            portal::PolicyReply::Refused {
                reason: portal::Refusal::InvalidState
            },
            "encoded pixels cannot transfer to changed output custody {change}"
        );
        let _ = settle_color(&mut state, 0);
        assert!(generation_state(&state).portal_color.is_none());
    }
}

#[test]
fn color_wait_output_change_and_session_loss_withdraw_without_rearming() {
    for phase in 0..3 {
        let mut state = match phase {
            0 => color_fixture(),
            1 => color_selecting(),
            _ => {
                let (mut state, capture) = color_approved();
                let _ = color_policy(
                    &mut state,
                    7,
                    520,
                    portal::PolicyCall::WriteColor {
                        request_handle: color_request_handle(),
                        capture,
                    },
                    true,
                );
                state
            }
        };
        state.displays[0].orientation = DisplayOrientation::Inverted;
        let generation = owned_generation_state(&state);
        assert!(
            validate_color_state(&state, &generation, false).is_err(),
            "a candidate cannot restore changed output custody"
        );
        validate_color_state(&state, &generation, true).unwrap();
        let (after, action) = indicator_event(state, DesktopEvent::StateChanged);
        assert!(
            generation_state(&after).portal_color.is_none(),
            "the live event must retire phase {phase} instead of rejecting the generation"
        );
        assert!(after.appearance.held_desktop_frame.is_none());
        let actions = match action {
            DesktopAction::Batch { actions } => actions,
            other => vec![other],
        };
        assert!(
            actions.iter().any(|action| match action {
                DesktopAction::AnswerDesktopServiceRequest { body, .. } =>
                    portal::decode_policy_reply(body).unwrap()
                        == portal::PolicyReply::Refused {
                            reason: portal::Refusal::SourceGone,
                        },
                _ => false,
            }),
            "the pending caller receives a terminal refusal"
        );
    }
    let selecting = color_selecting();
    let mut changed = selecting.clone();
    changed.displays[0].scale_percent = 125;
    assert_ne!(settle_color(&mut changed, 0), DesktopAction::None);
    assert!(generation_state(&changed).portal_color.is_none());
    let mut expired = selecting.clone();
    let _ = settle_color(&mut expired, 120_000_000);
    assert!(generation_state(&expired).portal_color.is_none());
    let mut gone = selecting;
    let _ = stop_all_portal_work(&mut gone, portal::Refusal::Transport);
    assert!(generation_state(&gone).portal_color.is_none());
    assert_eq!(
        color_pointer_button(
            &mut gone,
            PRIMARY_POINTER_BUTTON,
            false,
            PointerButtonOrigin::Native
        ),
        DesktopAction::None
    );
}

#[test]
fn synthetic_color_keys_and_an_unmatched_release_cannot_begin_selection() {
    let mut state = color_fixture();
    let retire_confirm = |state: &mut DesktopState| {
        let phase = generation_state(state).portal_color.as_ref().unwrap().phase;
        assert_eq!(
            color_pointer_button(
                state,
                PRIMARY_POINTER_BUTTON,
                true,
                PointerButtonOrigin::Native
            ),
            DesktopAction::None
        );
        assert!(generation_state(state)
            .portal_color
            .as_ref()
            .unwrap()
            .pressed
            .is_some());
        assert_eq!(
            color_pointer_button(
                state,
                PRIMARY_POINTER_BUTTON,
                false,
                PointerButtonOrigin::NativeRetirement
            ),
            DesktopAction::None
        );
        assert!(generation_state(state)
            .portal_color
            .as_ref()
            .unwrap()
            .pressed
            .is_none());
        assert_eq!(
            color_pointer_button(
                state,
                PRIMARY_POINTER_BUTTON,
                false,
                PointerButtonOrigin::Native
            ),
            DesktopAction::None
        );
        assert_eq!(
            generation_state(state).portal_color.as_ref().unwrap().phase,
            phase
        );
    };
    let key = key_press(RETURN_EVDEV_CODE);
    assert_eq!(color_key(&mut state, key, false), DesktopAction::None);
    assert_eq!(
        generation_state(&state)
            .portal_color
            .as_ref()
            .unwrap()
            .phase,
        ColorPhase::Question
    );
    let confirm = generation_state(&state)
        .portal_color
        .as_ref()
        .unwrap()
        .picker
        .layout()
        .confirm;
    state.pointer = pt(f64::from(confirm.x + 1), f64::from(confirm.y + 1));
    assert_eq!(
        color_pointer_button(
            &mut state,
            PRIMARY_POINTER_BUTTON,
            false,
            PointerButtonOrigin::Native
        ),
        DesktopAction::None
    );
    assert!(state.appearance.held_desktop_frame.is_none());
    for pressed in [true, false] {
        assert_eq!(
            color_pointer_button(
                &mut state,
                PRIMARY_POINTER_BUTTON,
                pressed,
                PointerButtonOrigin::Synthesized
            ),
            DesktopAction::None
        );
    }
    assert_eq!(
        generation_state(&state)
            .portal_color
            .as_ref()
            .unwrap()
            .phase,
        ColorPhase::Question
    );
    retire_confirm(&mut state);
    color_click(&mut state, confirm);
    state.pointer = Point { x: 20.0, y: 20.0 };
    color_pointer_motion(&mut state);
    let confirm = generation_state(&state)
        .portal_color
        .as_ref()
        .unwrap()
        .picker
        .layout()
        .confirm;
    state.pointer = pt(f64::from(confirm.x + 1), f64::from(confirm.y + 1));
    for pressed in [true, false] {
        assert_eq!(
            color_pointer_button(
                &mut state,
                PRIMARY_POINTER_BUTTON,
                pressed,
                PointerButtonOrigin::Synthesized
            ),
            DesktopAction::None
        );
    }
    assert_eq!(
        generation_state(&state)
            .portal_color
            .as_ref()
            .unwrap()
            .phase,
        ColorPhase::Selecting
    );
    retire_confirm(&mut state);
    assert_ne!(
        color_click(&mut state, confirm),
        DesktopAction::None,
        "native confirmation still works after refused synthesized presses"
    );
}

#[test]
fn color_semantic_controls_are_request_scoped_and_observation_cannot_approve() {
    let mut state = color_fixture();
    refresh_scene(&mut state);
    let before = owned_generation_state(&state);
    let inventory = shell_ui_inventory(&state);
    assert_eq!(before, owned_generation_state(&state));
    for id in ["color-begin", "color-cancel"] {
        assert_eq!(
            inventory
                .nodes
                .iter()
                .filter(|node| node.control_id.as_deref() == Some(id))
                .count(),
            1
        );
    }
    let question = inventory
        .nodes
        .iter()
        .find_map(|node| match &node.value {
            Some(WidgetValue::Scope {
                complete: true,
                modal: Some(modal),
                ..
            }) if modal.identity.starts_with("color:") => Some(modal.identity.clone()),
            _ => None,
        })
        .expect("complete current question scope");
    assert!(question.ends_with(":question"));
    let confirm = generation_state(&state)
        .portal_color
        .as_ref()
        .unwrap()
        .picker
        .layout()
        .confirm;
    color_click(&mut state, confirm);
    refresh_scene(&mut state);
    let inventory = shell_ui_inventory(&state);
    let confirm = inventory
        .nodes
        .iter()
        .find(|node| node.control_id.as_deref() == Some("color-confirm"))
        .unwrap();
    assert!(!confirm.interaction.enabled, "fresh target is required");
    assert!(inventory.nodes.iter().any(|node| matches!(&node.value,
        Some(WidgetValue::Scope { complete: true, modal: Some(modal), .. })
            if modal.identity == question.replace(":question", ":selecting"))));
}

#[test]
fn an_unfocused_color_question_rejects_accessibility_synthetic_confirmation() {
    let mut state = color_fixture();
    update_generation_state(&mut state, |generation| {
        generation.portal_color.as_mut().unwrap().keyboard_active = false
    });
    state.pointer = Point { x: 10.0, y: 900.0 };
    refresh_scene(&mut state);
    assert_eq!(
        InteractionRoute::of(&state).keyboard(),
        InteractionOwner::Shell
    );
    assert_eq!(
        InteractionRoute::of(&state).pointer(),
        InteractionOwner::Shell
    );
    let (target, action) =
        reader_press_request(&state, super::eyedropper::eyedropper_confirm_label(false));
    let before = state.clone();
    let mut actions = Vec::new();
    assert!(!reader_press(
        &mut state,
        &mut actions,
        &desktop_policy(),
        &target,
        &action
    ));
    assert!(actions.is_empty());
    assert_eq!(state, before);
}

#[test]
fn color_keyboard_confirmation_requires_navigation_and_a_new_press_after_begin() {
    let mut state = color_fixture();
    let key = |code, state| KeyPress {
        press_serial: 0,
        other_modifiers: false,
        keysym: 0,
        physical_modifiers: None,
        modifiers: MOD_NONE,
        evdev_code: code,
        state,
        broker_owned: false,
        remote: false,
        text: None,
    };
    let _ = color_key(
        &mut state,
        key(TAB_EVDEV_CODE, ShortcutKeyState::Pressed),
        true,
    );
    let _ = color_key(
        &mut state,
        key(TAB_EVDEV_CODE, ShortcutKeyState::Released),
        true,
    );
    assert_eq!(
        color_key(
            &mut state,
            key(RETURN_EVDEV_CODE, ShortcutKeyState::Pressed),
            true
        ),
        DesktopAction::None
    );
    assert_eq!(
        generation_state(&state)
            .portal_color
            .as_ref()
            .unwrap()
            .phase,
        ColorPhase::Selecting
    );
    let _ = color_key(
        &mut state,
        key(RIGHT_EVDEV_CODE, ShortcutKeyState::Pressed),
        true,
    );
    assert!(
        generation_state(&state)
            .portal_color
            .as_ref()
            .unwrap()
            .targeted
    );
    assert_eq!(
        color_key(
            &mut state,
            key(RETURN_EVDEV_CODE, ShortcutKeyState::Pressed),
            true
        ),
        DesktopAction::None,
        "a held Begin key cannot also approve the targeted pixel"
    );
    let _ = color_key(
        &mut state,
        key(RETURN_EVDEV_CODE, ShortcutKeyState::Released),
        true,
    );
    assert!(matches!(
        portal_reply_from(color_key(
            &mut state,
            key(RETURN_EVDEV_CODE, ShortcutKeyState::Pressed),
            true
        )),
        portal::PolicyReply::ColorApproved { .. }
    ));
}

#[test]
fn color_snapshot_admission_bounds_aggregate_source_bytes_before_any_frame_is_held() {
    let mut state = desk_state();
    state.outputs = vec![rect(0, 0, 8192, 4096)];
    rehome_displays(&mut state);
    let begin = |state: &mut DesktopState| {
        color_policy(
            state,
            7,
            550,
            portal::PolicyCall::PickColor {
                request_handle: color_request_handle(),
                parent_window: String::new(),
            },
            false,
        )
    };
    assert_eq!(
        begin(&mut state),
        DesktopAction::None,
        "exactly 128 MiB is admitted"
    );
    assert!(
        state.appearance.held_desktop_frame.is_none(),
        "question admission allocates no screenshot"
    );
    let _ = cancel_color(&mut state);
    state.outputs.push(rect(8192, 0, 800, 600));
    rehome_displays(&mut state);
    assert_eq!(
        portal_reply_from(begin(&mut state)),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::Limit
        }
    );
    assert!(generation_state(&state).portal_color.is_none());
    assert!(state.appearance.held_desktop_frame.is_none());
}

#[test]
fn color_question_keeps_its_authority_when_display_profile_import_is_requested() {
    let mut state = color_fixture();
    let before = generation_state(&state).portal_color.clone();
    let target = state.displays[0].physical_target().unwrap();
    assert_eq!(
        begin_color_profile_picker(&mut state, target),
        DesktopAction::None
    );
    let generation = generation_state(&state);
    assert_eq!(generation.portal_color, before);
    assert!(generation.portal_file_chooser.is_none());
    assert!(generation.display_color.import_target.is_none());
    assert!(state.appearance.held_desktop_frame.is_none());
    validate_color_state(&state, &generation, false).unwrap();
}

/// Raises a Background question during a colour pick; requires the harness clock because the
/// question expires relative to its issue time.
fn raise_background_question(state: &mut DesktopState) {
    use seeddesk_core::background_portal::{
        BackgroundOperation, BackgroundRequest, BACKGROUND_SERVICE, BACKGROUND_VERSION,
    };
    use seeddesk_core::service_principal::DesktopServicePrincipal;
    state.power.session_active = true;
    state.power.preparing = false;
    state.power.lock_required = false;
    let origin = asking_program("/usr/bin/example", 4242);
    let proof = DesktopServicePrincipal::Registered {
        application_id: "trusted-browser".into(),
    };
    let request = BackgroundRequest {
        service: BACKGROUND_SERVICE.into(),
        version: BACKGROUND_VERSION,
        issued_at_millis: Some(
            u64::try_from(seeddesk_core::clock::behaviour_monotonic().as_millis()).unwrap(),
        ),
        operation: BackgroundOperation::RequestBackground {
            sender: ":1.42".into(),
            request_handle: "/request/background".into(),
            parent_window: String::new(),
            reason: None,
            autostart: false,
            commandline: None,
            dbus_activatable: false,
        },
    };
    let action = super::background_runtime::handle_background_service(
        state,
        600,
        super::background_runtime::BackgroundServiceAdmission {
            application_id: "trusted-browser",
            instance: DesktopApplicationInstance::Launch { serial: 7 },
            origin: &origin,
            principal: Some(&proof),
            authenticated_relay: true,
        },
        &serde_json::to_vec(&request).unwrap(),
        false,
    );
    assert_eq!(action, DesktopAction::None);
    assert!(background_consent_is_pending(state));
}

#[test]
fn background_consent_retires_color_pixels_before_presenting_its_exclusive_scene() {
    seeddesk_test_seal::seal_test!();
    let clock_directory = tempfile::tempdir().unwrap();
    seeddesk_core::clock::harness::HarnessClock::install(clock_directory.path());
    for selecting in [false, true] {
        let mut state = if selecting {
            color_selecting()
        } else {
            color_fixture()
        };
        raise_background_question(&mut state);
        let (mut state, action) = indicator_event(state, DesktopEvent::StateChanged);
        assert_eq!(
            portal_reply_from(action),
            portal::PolicyReply::Refused {
                reason: portal::Refusal::SourceGone
            }
        );
        assert!(generation_state(&state).portal_color.is_none());
        assert!(state.appearance.held_desktop_frame.is_none());
        assert_eq!(state.appearance.scene_plane, ScenePlane::Exclusive);
        assert!(
            background_consent_is_pending(&state),
            "retiring color cannot answer Background consent"
        );
        let action = color_policy(
            &mut state,
            7,
            601,
            portal::PolicyCall::PickColor {
                request_handle: color_request_handle(),
                parent_window: String::new(),
            },
            false,
        );
        assert_eq!(
            portal_reply_from(action),
            portal::PolicyReply::Refused {
                reason: portal::Refusal::Limit
            }
        );
        assert!(generation_state(&state).portal_color.is_none());
        assert!(background_consent_is_pending(&state));
    }
}

/// Questions becoming pending after an answer's last colour check (e.g. launcher or
/// discovery-resolved camera questions) stay hidden behind the pick's still until the desktop's
/// next answer ends the pick.
#[test]
fn a_question_raised_late_during_a_colour_pick_waits_for_the_next_answer() {
    seeddesk_test_seal::seal_test!();
    let clock_directory = tempfile::tempdir().unwrap();
    seeddesk_core::clock::harness::HarnessClock::install(clock_directory.path());
    for approved in [false, true] {
        let (mut state, capture) = if approved {
            let (state, capture) = color_approved();
            (state, Some(capture))
        } else {
            (color_selecting(), None)
        };
        raise_background_question(&mut state);
        let before = state.clone();
        refresh_scene(&mut state);
        assert!(state.appearance.held_desktop_frame.is_some());
        assert_eq!(
            state.appearance.held_desktop_frame,
            before.appearance.held_desktop_frame
        );
        assert_ne!(state.appearance.scene_plane, ScenePlane::Exclusive);
        assert!(!background_consent_shown(&state));
        validate_migration(&before, &state).expect("the broker accepts the waiting question");

        let before = state.clone();
        let (state, action) = indicator_event(state, DesktopEvent::StateChanged);
        let actions = flatten_actions(action.clone());
        match capture {
            Some(capture) => assert!(
                actions.contains(&DesktopAction::StopDesktopCapture { capture }),
                "{actions:?}"
            ),
            None => assert_eq!(
                portal_reply_from(action),
                portal::PolicyReply::Refused {
                    reason: portal::Refusal::SourceGone
                }
            ),
        }
        assert!(generation_state(&state).portal_color.is_none());
        assert!(state.appearance.held_desktop_frame.is_none());
        assert_eq!(state.appearance.scene_plane, ScenePlane::Exclusive);
        assert!(background_consent_shown(&state));
        validate_migration(&before, &state).expect("the broker accepts the shown question");
    }
}

/// An answer to a clock tick that ends a colour pick lets its still go in
/// that same answer, so no answer names a still that nothing holds.
#[test]
fn a_colour_pick_ended_on_a_clock_tick_lets_its_still_go_in_that_answer() {
    seeddesk_test_seal::seal_test!();
    let clock_directory = tempfile::tempdir().unwrap();
    seeddesk_core::clock::harness::HarnessClock::install(clock_directory.path());
    let mut state = color_selecting();
    raise_background_question(&mut state);
    refresh_scene(&mut state);
    assert!(state.appearance.held_desktop_frame.is_some());
    let (state, action) = pointer_event(
        state,
        DesktopEvent::Clock {
            time: CLOCK_LAYOUT_SAMPLE,
        },
    );
    let reply = flatten_actions(action)
        .into_iter()
        .find(|action| matches!(action, DesktopAction::AnswerDesktopServiceRequest { .. }))
        .expect("the colour request is answered");
    assert_eq!(
        portal_reply_from(reply),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::SourceGone
        }
    );
    assert!(generation_state(&state).portal_color.is_none());
    assert!(state.appearance.held_desktop_frame.is_none());
    assert_eq!(state.appearance.scene_plane, ScenePlane::Exclusive);
    validate_private_state_for_live_update(&state).expect("the next request accepts this state");
}

#[test]
fn color_language_changes_keep_frozen_targets_held_confirmation_and_request_authority() {
    use seeddesk_locale::Language;
    let _restore = AppearanceGuard::capture().with_cleanup(forget_locale_cache);
    let mut state = color_selecting();
    state.pointer = Point { x: 20.0, y: 20.0 };
    color_pointer_motion(&mut state);
    let layout = generation_state(&state)
        .portal_color
        .as_ref()
        .unwrap()
        .picker
        .layout();
    state.pointer = pt(
        f64::from(layout.confirm.x + 1),
        f64::from(layout.confirm.y + 1),
    );
    assert_eq!(
        color_pointer_button(
            &mut state,
            PRIMARY_POINTER_BUTTON,
            true,
            PointerButtonOrigin::Native
        ),
        DesktopAction::None
    );
    let before = generation_state(&state).portal_color.clone();
    let windows = state.windows.clone();
    for (language, caption, title) in [
        (Language::English, "Use color", "Choose a screen color"),
        (
            Language::German,
            "Farbe verwenden",
            "Bildschirmfarbe wählen",
        ),
        (Language::English, "Use color", "Choose a screen color"),
    ] {
        update_persistent_state(&mut state, |preferences| {
            preferences.locale.language = language
        });
        refresh_locale(&state);
        refresh_scene(&mut state);
        let inventory = shell_ui_inventory(&state);
        let control = inventory
            .nodes
            .iter()
            .find(|node| node.control_id.as_deref() == Some("color-confirm"))
            .unwrap();
        assert_eq!(control.label, caption);
        assert_eq!(super::eyedropper::eyedropper_title(), title);
        assert_eq!(generation_state(&state).portal_color, before);
        assert_eq!(
            generation_state(&state)
                .portal_color
                .as_ref()
                .unwrap()
                .picker
                .layout(),
            layout
        );
        assert_eq!(state.windows, windows);
    }
    assert!(matches!(
        portal_reply_from(color_pointer_button(
            &mut state,
            PRIMARY_POINTER_BUTTON,
            false,
            PointerButtonOrigin::Native
        )),
        portal::PolicyReply::ColorApproved { .. }
    ));
}

#[test]
fn color_questions_and_selection_reject_remote_keys_and_envelopes_before_payload_dispatch() {
    for selecting in [false, true] {
        let mut state = color_fixture();
        state.focused_window = None;
        update_generation_state(&mut state, |generation| {
            generation.portal_color.as_mut().unwrap().keyboard_active = false
        });
        state.pointer = Point { x: 20.0, y: 700.0 };
        if selecting {
            let begin = generation_state(&state)
                .portal_color
                .as_ref()
                .unwrap()
                .picker
                .layout()
                .confirm;
            color_click(&mut state, begin);
        }
        refresh_scene(&mut state);
        assert!(state.input_access.local_only);
        assert!(InteractionRoute::of(&state).local_only());
        if !selecting {
            assert_eq!(
                InteractionRoute::of(&state).keyboard(),
                InteractionOwner::Shell
            );
            assert_eq!(
                InteractionRoute::of(&state).pointer(),
                InteractionOwner::Shell
            );
        }
        let before = generation_state(&state).portal_color.clone();
        let pointer = state.pointer;
        for code in [
            RETURN_EVDEV_CODE,
            ESCAPE_EVDEV_CODE,
            RIGHT_EVDEV_CODE,
            TAB_EVDEV_CODE,
        ] {
            for direction in [ShortcutKeyState::Pressed, ShortcutKeyState::Released] {
                let key = key_press(code).key_state(direction).remote();
                assert_eq!(
                    handle_key(&mut state, key, None),
                    (DesktopAction::None, true)
                );
                assert_eq!(generation_state(&state).portal_color, before);
            }
        }
        let confirm = before.as_ref().unwrap().picker.layout().confirm;
        let point = pt(f64::from(confirm.x + 1), f64::from(confirm.y + 1));
        let events = [
            DesktopEvent::PointerMotion { position: point },
            DesktopEvent::PointerButton {
                origin: PointerButtonOrigin::Native,
                position: point,
                button: PRIMARY_POINTER_BUTTON,
                state: DesktopPointerButtonState::Pressed,
                source_time: test_input_time(),
                press_sequence: 1,
                target_window: None,
            },
            DesktopEvent::PointerButton {
                origin: PointerButtonOrigin::Native,
                position: point,
                button: PRIMARY_POINTER_BUTTON,
                state: DesktopPointerButtonState::Released,
                source_time: test_input_time(),
                press_sequence: 1,
                target_window: None,
            },
        ];
        for payload in events {
            let (after, action) = indicator_event(
                state,
                DesktopEvent::RemoteInput {
                    input: 91,
                    payload: Box::new(payload),
                },
            );
            state = after;
            assert_eq!(action, DesktopAction::None);
            assert_eq!(generation_state(&state).portal_color, before);
            assert_eq!(
                state.pointer, pointer,
                "outer remote authority overrides even a native-tagged payload"
            );
        }
    }
}

#[test]
fn color_keyboard_consent_requires_a_positive_physical_receipt() {
    for selecting in [false, true] {
        let mut state = if selecting {
            color_selecting()
        } else {
            color_fixture()
        };
        // Native navigation arms the exact control/pixel before confirmation.
        let navigation = if selecting {
            RIGHT_EVDEV_CODE
        } else {
            TAB_EVDEV_CODE
        };
        let key = |code, direction, physical: bool| KeyPress {
            press_serial: 0,
            modifiers: MOD_NONE,
            other_modifiers: false,
            physical_modifiers: physical.then(ShortcutModifiers::default),
            keysym: 0,
            evdev_code: code,
            state: direction,
            broker_owned: false,
            remote: false,
            text: None,
        };
        for direction in [ShortcutKeyState::Pressed, ShortcutKeyState::Released] {
            let _ = handle_key_from_source(
                &mut state,
                key(navigation, direction, true),
                seeddesk_core::desktop_protocol::KeyInputSource::Physical,
                None,
            );
        }
        let before = generation_state(&state).portal_color.clone();
        for direction in [ShortcutKeyState::Pressed, ShortcutKeyState::Released] {
            assert_eq!(
                handle_key_from_source(
                    &mut state,
                    key(RETURN_EVDEV_CODE, direction, false),
                    seeddesk_core::desktop_protocol::KeyInputSource::Physical,
                    None
                ),
                (DesktopAction::None, direction == ShortcutKeyState::Pressed)
            );
            assert_eq!(
                generation_state(&state).portal_color,
                before,
                "remote:false without the positive physical receipt cannot approve"
            );
        }
        let (action, consumed) = handle_key_from_source(
            &mut state,
            key(RETURN_EVDEV_CODE, ShortcutKeyState::Pressed, true),
            seeddesk_core::desktop_protocol::KeyInputSource::Physical,
            None,
        );
        assert!(consumed);
        if selecting {
            assert!(matches!(
                portal_reply_from(action),
                portal::PolicyReply::ColorApproved { .. }
            ));
        } else {
            assert_eq!(action, DesktopAction::None);
            assert_eq!(
                generation_state(&state)
                    .portal_color
                    .as_ref()
                    .unwrap()
                    .phase,
                ColorPhase::Selecting
            );
        }
    }
}

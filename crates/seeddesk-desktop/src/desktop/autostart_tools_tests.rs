//! Tests startup desktop-tool policy: only entries marked desktop tools start with tools; on-disk
//! entries prompt on first use, persist **Always** answers named after the entry, and lose screen
//! copy when Stop is pressed.
use super::*;
use seeddesk_core::camera_portal::CameraConsentChoice;
use seeddesk_core::desktop_protocol::ScreenCopier;

const ENTRY: &str = "org.example.Bar.desktop";
const NAME: &str = "Example Bar";

/// A desktop whose startup scan found one ordinary entry, with the consent
/// route free to ask.
fn fixture() -> DesktopState {
    reset_camera_consent_press();
    let mut state = super::super::tests::desk_state();
    state.power.session_active = true;
    state.power.lock_required = false;
    update_generation_state(&mut state, |g| g.autostart.session = "b".repeat(32));
    install_scan(
        &mut state,
        ScanResult {
            rows: Some(vec![StartupRow {
                entry: StartupEntry {
                    id: ENTRY.into(),
                    name: NAME.into(),
                    path: format!("/config/{ENTRY}").into(),
                    command: vec!["/usr/bin/example-bar".into()],
                    dbus_name: None,
                    terminal: false,
                    directory: None,
                    reason: None,
                    reason_text: None,
                },
                evidence: Evidence {
                    presence: Presence::Absent,
                    detail: "fixture evidence".into(),
                    detail_text: None,
                },
                status: "fixture evidence".into(),
                status_text: None,
            }]),
            reports: BTreeMap::new(),
            error: None,
            error_text: None,
            complete: true,
        },
    );
    state
}

/// Starts the entry as **Start now…** does and tags the launch as the
/// runtime does: whether it was started with the desktop tools, and the
/// launch context it was given.
fn started(state: &mut DesktopState) -> (bool, u64) {
    let mut action = start_entry(state, ENTRY, true);
    tag_application_launches(state, &mut action);
    let DesktopAction::LaunchApplication {
        desktop_tools,
        launch_context,
        ..
    } = action
    else {
        panic!("the entry was not started: {action:?}");
    };
    assert_ne!(launch_context, 0);
    (desktop_tools, launch_context)
}

fn owner(context: u64) -> DesktopToolOwner {
    DesktopToolOwner {
        application_id: AUTOSTART_APPLICATION_ID.into(),
        instance: DesktopApplicationInstance::Launch { serial: context },
        launch_context: context,
    }
}

fn question(id: u64, tool: DesktopTool, context: u64) -> DesktopToolRequest {
    DesktopToolRequest {
        id,
        tool,
        owner: owner(context),
    }
}

/// Marks or unmarks the entry through Settings' service, against the entry
/// identity the page showed, and answers the row the reply shows.
fn mark(state: &mut DesktopState, desktop_tool: bool) -> serde_json::Value {
    let entry = StartupEntryRef {
        id: ENTRY.into(),
        incarnation: generation_state(state).autostart.entry_identities[ENTRY].incarnation,
    };
    let call = serde_json::json!({
        "service": "autostart", "version": 3, "operation": "tools", "id": ENTRY,
        "entry": entry, "desktop_tool": desktop_tool,
    });
    let action = handle_autostart_service(state, 7, serde_json::to_vec(&call).unwrap(), false);
    let answer = match action {
        DesktopAction::AnswerDesktopServiceRequest { body, .. } => body,
        DesktopAction::Batch { actions } => actions
            .into_iter()
            .find_map(|action| match action {
                DesktopAction::AnswerDesktopServiceRequest { body, .. } => Some(body),
                _ => None,
            })
            .expect("the service answers"),
        other => panic!("the service did not answer: {other:?}"),
    };
    let reply: serde_json::Value = serde_json::from_slice(&answer).unwrap();
    assert_eq!(reply["result"], "autostart", "{reply}");
    reply["rows"][0].clone()
}

fn press(state: &mut DesktopState, choice: CameraConsentChoice) -> DesktopAction {
    settle_consent_for_test(state);
    let layout = camera_consent_layout(state).expect("the question is shown");
    let button = layout
        .buttons
        .iter()
        .find(|button| button.choice == choice)
        .expect("the question offers the answer")
        .rectangle;
    state.pointer = Point {
        x: f64::from(button.x + button.width / 2),
        y: f64::from(button.y + button.height / 2),
    };
    camera_consent_pointer_button(
        state,
        PRIMARY_POINTER_BUTTON,
        DesktopPointerButtonState::Pressed,
    );
    camera_consent_pointer_button(
        state,
        PRIMARY_POINTER_BUTTON,
        DesktopPointerButtonState::Released,
    )
}

#[test]
fn only_an_entry_the_person_marked_starts_with_the_desktop_tools() {
    let mut state = fixture();
    let (tools, _) = started(&mut state);
    assert!(
        !tools,
        "an entry merely found on disk got the desktop tools"
    );

    let row = mark(&mut state, true);
    assert_eq!(row["desktop_tool"], true);
    assert!(persistent_state(&state).autostart_tools[ENTRY].desktop_tool);
    let (tools, _) = started(&mut state);
    assert!(
        tools,
        "a marked entry was not started with the desktop tools"
    );

    let row = mark(&mut state, false);
    assert!(row["desktop_tool"].is_null() || row["desktop_tool"] == false);
    assert!(!persistent_state(&state).autostart_tools.contains_key(ENTRY));
    let (tools, _) = started(&mut state);
    assert!(!tools);
}

#[test]
fn a_mark_is_saved_only_against_the_entry_the_page_showed() {
    let mut state = fixture();
    let call = serde_json::json!({
        "service": "autostart", "version": 3, "operation": "tools", "id": ENTRY,
        "entry": {"id": ENTRY, "incarnation": SurfaceIdentity::new()}, "desktop_tool": true,
    });
    let DesktopAction::AnswerDesktopServiceRequest { body, .. } =
        handle_autostart_service(&mut state, 7, serde_json::to_vec(&call).unwrap(), false)
    else {
        panic!("a refused mark launches and saves nothing");
    };
    let reply: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(reply["result"], "unavailable");
    assert!(persistent_state(&state).autostart_tools.is_empty());
}

#[test]
fn a_startup_entry_s_answer_is_kept_for_the_entry_and_given_under_its_name() {
    let mut state = fixture();
    let (_, first) = started(&mut state);
    // An answer for this run only is not kept.
    state
        .desktop_tools
        .requests
        .push(question(8, DesktopTool::ScreenCopy, first));
    assert_eq!(
        press(&mut state, CameraConsentChoice::AllowForRun),
        DesktopAction::AnswerDesktopTool {
            request: 8,
            allow: true,
        }
    );
    assert!(persistent_state(&state).autostart_tools.is_empty());
    state.desktop_tools.requests.clear();

    state
        .desktop_tools
        .requests
        .push(question(9, DesktopTool::ScreenCopy, first));
    assert_eq!(
        startup_entry_label(&state, &owner(first)).as_deref(),
        Some(NAME)
    );
    let layout = camera_consent_layout(&state).expect("the entry asks");
    assert!(
        layout.lines.iter().any(|line| line.text.contains(NAME)),
        "the question does not name the entry: {:?}",
        layout.lines
    );
    assert!(!layout
        .lines
        .iter()
        .any(|line| line.text.contains(AUTOSTART_APPLICATION_ID)));
    assert_eq!(
        press(&mut state, CameraConsentChoice::RememberAllow),
        DesktopAction::AnswerDesktopTool {
            request: 9,
            allow: true,
        }
    );
    assert!(persistent_state(&state).autostart_tools[ENTRY].answers[&DesktopTool::ScreenCopy]);

    // The next launch of the entry — the next login — is not asked again
    // for screen copy, but still asks for a tool it was never asked about.
    state.desktop_tools.requests.clear();
    let (tools, second) = started(&mut state);
    assert!(!tools);
    state
        .desktop_tools
        .requests
        .push(question(10, DesktopTool::ScreenCopy, second));
    assert!(!consent_question_pending(&state));
    assert_eq!(
        settle_startup_tool_answers(&state),
        DesktopAction::AnswerDesktopTool {
            request: 10,
            allow: true,
        }
    );
    state
        .desktop_tools
        .requests
        .push(question(11, DesktopTool::Overlay, second));
    assert!(consent_question_pending(&state));
    assert_eq!(
        press(&mut state, CameraConsentChoice::RememberBlock),
        DesktopAction::AnswerDesktopTool {
            request: 11,
            allow: false,
        }
    );
    assert!(!persistent_state(&state).autostart_tools[ENTRY].answers[&DesktopTool::Overlay]);

    // A launch that is no startup entry's is offered nothing to keep.
    state.desktop_tools.requests = vec![question(12, DesktopTool::WindowList, 0)];
    assert_eq!(settle_startup_tool_answers(&state), DesktopAction::None);
    let layout = camera_consent_layout(&state).expect("the program asks");
    assert!(!layout
        .buttons
        .iter()
        .any(|button| button.choice == CameraConsentChoice::RememberAllow));
    press(&mut state, CameraConsentChoice::AllowForRun);
    assert!(!persistent_state(&state).autostart_tools[ENTRY]
        .answers
        .contains_key(&DesktopTool::WindowList));
}

#[test]
fn stop_names_the_entry_and_takes_its_kept_screen_copy_answer_back() {
    let mut state = fixture();
    update_persistent_state(&mut state, |preferences| {
        preferences.autostart_tools.insert(
            ENTRY.into(),
            StartupToolChoice {
                desktop_tool: false,
                answers: BTreeMap::from([
                    (DesktopTool::ScreenCopy, true),
                    (DesktopTool::WindowList, true),
                ]),
            },
        );
    });
    let (_, context) = started(&mut state);
    state.desktop_tools.copiers.push(ScreenCopier {
        id: 12,
        owner: owner(context),
    });
    synchronize_portal_indicators(&state);
    let rows = portal_indicator_rows(&state);
    assert!(
        rows.iter().any(|row| row.label.contains(NAME)),
        "the indicator does not name the entry: {:?}",
        rows.iter().map(|row| &row.label).collect::<Vec<_>>()
    );
    assert!(!rows
        .iter()
        .any(|row| row.label.contains(AUTOSTART_APPLICATION_ID)));
    let targets = portal_share_targets(&state);
    assert_eq!(
        stop_portal_share_target(&mut state, &targets[0]),
        DesktopAction::StopScreenCopy { copier: 12 }
    );
    let kept = &persistent_state(&state).autostart_tools[ENTRY];
    assert!(!kept.answers.contains_key(&DesktopTool::ScreenCopy));
    assert_eq!(kept.answers.get(&DesktopTool::WindowList), Some(&true));

    // The broker asks again for the stopped program; the person is asked.
    state.desktop_tools.copiers.clear();
    state
        .desktop_tools
        .requests
        .push(question(13, DesktopTool::ScreenCopy, context));
    assert!(consent_question_pending(&state));
    assert_eq!(settle_startup_tool_answers(&state), DesktopAction::None);
}

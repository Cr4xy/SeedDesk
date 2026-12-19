use super::super::portal_test_support::{active_desk_state, begin_wallpaper, rect_center};
use super::*;
use seeddesk_core::camera_portal::{camera_request_path, CameraBackendStatus, CameraPreferences};
use seeddesk_core::desktop_protocol::DesktopToolOwner;
use CameraConsentChoice as Choice;
use DesktopAction as Act;
use DesktopPointerButtonState as Btn;

fn question() -> DesktopState {
    reset_camera_consent_press();
    let mut state = active_desk_state();
    let mut auth = CameraAuthority::default();
    auth.set_backend(CameraBackendStatus::Ready, 1);
    update_generation_state(&mut state, |g| g.camera = auth);
    add_q(&mut state, 1);
    state
}
fn add_q(s: &mut DesktopState, req: u64) {
    let owner = CameraOwner {
        instance: DesktopApplicationInstance::Launch { serial: 501 },
        bus_pid: 500,
        bus_start: 50,
        caller_pid: 501,
        caller_start: 51,
        sender: ":1.5".into(),
    };
    update_generation_state(s, |g| {
        let p = camera_request_path(&owner.sender, &format!("q{req}")).unwrap();
        assert!(g
            .camera
            .access(
                &CameraPreferences::default(),
                req,
                p,
                owner,
                None,
                "Same".into()
            )
            .unwrap()
            .is_none());
    });
}
fn drop_q1(s: &mut DesktopState) {
    update_generation_state(s, |g| {
        g.camera.withdraw_request(1);
    });
}
fn aim(s: &mut DesktopState, ch: Choice) {
    let r = camera_consent_layout(s)
        .unwrap()
        .buttons
        .iter()
        .find(|b| b.choice == ch)
        .unwrap()
        .rectangle;
    s.pointer = rect_center(r);
}
fn edge(s: &mut DesktopState, e: Btn) -> Act {
    handle_portal_pointer_button(s, PRIMARY_POINTER_BUTTON, e).unwrap()
}
fn click(s: &mut DesktopState) -> Act {
    edge(s, Btn::Pressed);
    edge(s, Btn::Released)
}
fn grants(s: &DesktopState) -> usize {
    generation_state(s)
        .camera
        .snapshot(&CameraPreferences::default())
        .grants
        .len()
}
fn enabled_q() -> DesktopState {
    let s = question();
    reset_direct_input();
    request_began(None, None);
    assert!(consent_settling(&s));
    request_began(Some(1), None);
    settle_consent_for_test(&s);
    s
}
fn link_q(req: &str, tgt: &str) -> DesktopState {
    let mut s = question();
    drop_q1(&mut s);
    s.open_path_links.push(OpenPathLinkQuestion {
        id: 7,
        application_id: "fixture-viewer".into(),
        requested: req.as_bytes().to_vec(),
        target: tgt.as_bytes().to_vec(),
        link: true,
        own_files: None,
    });
    settle_consent_for_test(&s);
    s
}
fn words(s: &DesktopState) -> String {
    camera_consent_layout(s)
        .unwrap()
        .lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<String>()
        .split_whitespace()
        .collect()
}

#[test]
fn camera_consent_settling_press_sequences_and_preemption() {
    // Replaced camera question drops held press and settles anew.
    let mut s = question();
    settle_consent_for_test(&s);
    aim(&mut s, Choice::AllowForRun);
    edge(&mut s, Btn::Pressed);
    drop_q1(&mut s);
    add_q(&mut s, 2);
    edge(&mut s, Btn::Released);
    assert!(grants(&s) == 0 && consent_settling(&s) && click(&mut s) == Act::None);
    settle_consent_for_test(&s);
    click(&mut s);
    assert!(grants(&s) == 1 && camera_consent_views(&s).is_empty());

    // Pre-enable pointer press is swallowed; post-enable press answers.
    let mut s = enabled_q();
    aim(&mut s, Choice::AllowForRun);
    request_began(Some(4), Some(4));
    assert_eq!(edge(&mut s, Btn::Pressed), Act::None);
    request_began(Some(4), None);
    assert!(edge(&mut s, Btn::Released) == Act::None && grants(&s) == 0);
    request_began(Some(4), Some(5));
    edge(&mut s, Btn::Pressed);
    request_began(Some(5), None);
    edge(&mut s, Btn::Released);
    assert_eq!(grants(&s), 1);

    // Queued tool questions re-settle between answers and yield to camera preemption.
    let mut s = question();
    drop_q1(&mut s);
    for id in [9, 10] {
        let owner = DesktopToolOwner {
            application_id: "fixture-tracker".into(),
            instance: DesktopApplicationInstance::Launch { serial: 70 + id },
            launch_context: 0,
        };
        s.desktop_tools.requests.push(DesktopToolRequest {
            id,
            owner,
            tool: DesktopTool::WindowList,
        });
    }
    settle_consent_for_test(&s);
    aim(&mut s, Choice::AllowForRun);
    assert_eq!(
        click(&mut s),
        Act::AnswerDesktopTool {
            request: 9,
            allow: true
        }
    );
    s.desktop_tools.requests.remove(0);
    assert!(consent_settling(&s) && click(&mut s) == Act::None);
    settle_consent_for_test(&s);
    assert_eq!(
        click(&mut s),
        Act::AnswerDesktopTool {
            request: 10,
            allow: true
        }
    );
    add_q(&mut s, 2);
    assert!(
        matches!(
            camera_consent_layout(&s).unwrap().view,
            ConsentView::Camera(_)
        ) && consent_settling(&s)
    );
    click(&mut s);
    assert_eq!(grants(&s), 0);
}

#[test]
fn camera_consent_route_snip_wallpaper_and_inventory() {
    use seeddesk_core::widget_inspection::validate_widget_inventory_payload;

    // Question waits while snip holds desktop frame, then takes exclusive plane and blocks snip.
    let mut s = question();
    request_began(None, None);
    drop_q1(&mut s);
    refresh_scene(&mut s);
    open_snip(&mut s);
    add_q(&mut s, 2);
    refresh_scene(&mut s);
    assert!(
        !camera_consent_shown(&s) && InteractionRoute::of(&s).keyboard() == InteractionOwner::Snip
    );
    close_snip(&mut s);
    refresh_scene(&mut s);
    assert!(
        camera_consent_shown(&s)
            && consent_settling(&s)
            && s.appearance.scene_plane == ScenePlane::Exclusive
            && s.capture_scene_plane != ScenePlane::Exclusive
            && s.capture_scene
                .iter()
                .all(|element| element.rgba != portal_veil_rgba())
    );
    open_snip(&mut s);
    assert!(snip_state(&s).is_none());

    // Settling schedules wake, keeps button non-interactive, and repaints once settled.
    let mut s = question();
    aim(&mut s, Choice::AllowForRun);
    s.wake_after_micros = None;
    refresh_scene(&mut s);
    assert!(consent_settle_wait(&s).unwrap() <= BAR_SETTLE && s.wake_after_micros.is_some());
    let interactive = |st: &DesktopState| {
        camera_consent_widget_nodes(st, st.outputs[0])
            .unwrap()
            .into_iter()
            .find(|n| n.role == "button")
            .unwrap()
            .interactive
    };
    assert!(!interactive(&s));
    let before = s.scene.clone();
    settle_consent_for_test(&s);
    assert!(interactive(&s));
    refresh_scene(&mut s);
    assert_ne!(before, s.scene);

    // Retire input drops held press; wallpaper preemption hides consent and forces fresh settle.
    edge(&mut s, Btn::Pressed);
    retire_interaction_input(&mut s);
    assert!(edge(&mut s, Btn::Released) == Act::None && grants(&s) == 0);
    edge(&mut s, Btn::Pressed);
    begin_wallpaper(&mut s, 11);
    let mut paint = Vec::new();
    push_camera_consent(&mut paint, &s);
    assert!(paint.is_empty() && !camera_consent_shown(&s));
    assert_eq!(portal_service_request_closed(&mut s, 11), Act::None);
    edge(&mut s, Btn::Released);
    assert!(grants(&s) == 0 && consent_settling(&s));
    settle_consent_for_test(&s);
    click(&mut s);
    assert_eq!(grants(&s), 1);

    // Closed modal inventory exposes dialog + exact button regions and yields to DisplayChange.
    let mut s = question();
    refresh_scene(&mut s);
    let layout = camera_consent_layout(&s).unwrap();
    let inv = shell_ui_inventory(&s);
    validate_widget_inventory_payload(&inv).unwrap();
    let dlg = inv
        .nodes
        .iter()
        .position(|n| n.control_id.as_deref() == Some("camera.consent"))
        .unwrap();
    assert!(inv.nodes_complete && inv.nodes[dlg].region == WidgetRegion::logical(layout.panel));
    for b in layout.buttons {
        let n = inv
            .nodes
            .iter()
            .find(|n| n.control_id.as_deref() == Some(b.choice.action_id()))
            .unwrap();
        assert_eq!(
            (n.role.as_str(), n.parent, &n.region),
            ("button", Some(dlg), &WidgetRegion::logical(b.rectangle))
        );
    }
    s.display_change = DisplayChange::Pending {
        id: 7,
        remaining_millis: 15_000,
    };
    refresh_scene(&mut s);
    assert!(shell_ui_inventory(&s).nodes.iter().all(|n| !n
        .control_id
        .as_deref()
        .is_some_and(|id| id.starts_with("camera."))));
}

#[test]
fn open_path_link_questions_show_whole_paths_or_decline_only() {
    let long = format!("/home/someone/Downloads/{}.txt", "long-name".repeat(26));
    let s = link_q(&long, "/home/someone/.bashrc");
    let w = words(&s);
    let app = shortcut_application_label("fixture-viewer").replace(' ', "");
    assert!(w.contains(&format!("{long}isalinkto/home/someone/.bashrc.")));
    assert!(w.contains(&format!("Open/home/someone/.bashrcwith{app}?")));
    for (ch, label, open) in [
        (Choice::AllowForRun, "Open", true),
        (Choice::Deny, "Don't open", false),
    ] {
        let mut s = link_q("/home/someone/notes.txt", "/home/someone/.bashrc");
        assert_eq!(
            consent_choice_label(&camera_consent_layout(&s).unwrap().view, ch),
            label
        );
        aim(&mut s, ch);
        assert_eq!(click(&mut s), Act::AnswerOpenPathLink { question: 7, open });
    }
    let s = link_q(
        "/home/someone/notes.txt",
        &format!("/home/someone/{}", "deep/".repeat(700)),
    );
    let btns: Vec<_> = camera_consent_layout(&s)
        .unwrap()
        .buttons
        .iter()
        .map(|b| b.choice)
        .collect();
    assert!(btns == [Choice::Deny] && words(&s).contains("toolongtoshowhere"));
    let mut short = link_q(
        "/home/someone/notes.txt",
        &format!("/home/someone/{}", "deep/".repeat(300)),
    );
    for o in &mut short.outputs {
        o.height = 300;
    }
    assert!(!camera_consent_layout(&short)
        .unwrap()
        .buttons
        .iter()
        .any(|b| camera_choice_grants(b.choice)));
}

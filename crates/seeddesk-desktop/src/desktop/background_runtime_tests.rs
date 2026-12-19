use super::super::{
    portal_test_support::{
        active_desk_state, begin_wallpaper, key_press_full, rect_center, service_origin,
    },
    tests::{catalog_app, hold_catalog},
};
use super::*;
use seeddesk_core::clock::harness::HarnessClock;
use std::time::Duration;
use BackgroundConsentChoice as Choice;
use BackgroundOperation as Op;
use BackgroundPermission as Perm;
use BackgroundReply as Rep;
use BackgroundSettingsOperation as SetOp;
use DesktopAction as Act;
use DesktopPointerButtonState as Btn;

struct Bg {
    _dir: tempfile::TempDir,
    clock: &'static HarnessClock,
    state: DesktopState,
}

impl Bg {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let clock = HarnessClock::install(dir.path());
        reset_background_consent_press();
        let mut state = active_desk_state();
        initialize_background(&mut state);
        Self {
            _dir: dir,
            clock,
            state,
        }
    }
    fn remember() -> (Self, FullWrite) {
        let mut b = Self::new();
        b.ask(1);
        assert!(answers(b.decide(Choice::RememberAllow, true)).is_empty());
        validate_background(&b.state).unwrap();
        let w = b.write();
        (b, w)
    }
    fn send(
        &mut self,
        req: u64,
        (app, inst): (&str, DesktopApplicationInstance),
        op: Op,
        proof: Option<&DesktopServicePrincipal>,
        relay: bool,
        ts: Option<u64>,
    ) -> Act {
        let req_msg = BackgroundRequest {
            service: BACKGROUND_SERVICE.into(),
            version: BACKGROUND_VERSION,
            issued_at_millis: ts,
            operation: op,
        };
        let body = serde_json::to_vec(&req_msg).unwrap();
        let o = origin();
        let adm = BackgroundServiceAdmission {
            application_id: app,
            instance: inst,
            origin: &o,
            principal: proof,
            authenticated_relay: relay,
        };
        handle_background_service(&mut self.state, req, adm, &body, false)
    }
    fn call(
        &mut self,
        req: u64,
        op: Op,
        proof: Option<DesktopServicePrincipal>,
        inst: DesktopApplicationInstance,
        relay: bool,
    ) -> Act {
        self.send(
            req,
            ("fixture-app", inst),
            op,
            proof.as_ref(),
            relay,
            Some(now_millis()),
        )
    }
    fn ask(&mut self, req: u64) -> Act {
        self.call(req, req_op(req, false), Some(reg_p()), launch(), true)
    }
    fn settings(&mut self, req: u64, operation: SetOp) -> Act {
        let inst = DesktopApplicationInstance::Launch { serial: 77 };
        let w = self.state.windows.first_mut().unwrap();
        (w.application_id, w.application_instance) =
            (Some(SETTINGS_APPLICATION_ID.into()), Some(inst));
        let sp = DesktopServicePrincipal::Registered {
            application_id: SETTINGS_APPLICATION_ID.into(),
        };
        self.send(
            req,
            (SETTINGS_APPLICATION_ID, inst),
            Op::Settings { operation },
            Some(&sp),
            false,
            None,
        )
    }
    fn decide(&mut self, choice: Choice, confirm: bool) -> Act {
        let view = background_consent_views(&self.state).remove(0);
        decide_background_consent(&mut self.state, &view, choice, confirm)
    }
    fn edge(&mut self, e: Btn) -> Act {
        background_consent_pointer_button(&mut self.state, PRIMARY_POINTER_BUTTON, e)
    }
    fn write(&self) -> FullWrite {
        generation_state(&self.state)
            .background_portal
            .write
            .clone()
            .unwrap()
    }
    fn saved(
        &mut self,
        id: Option<PersistentWriteId>,
        doc: &serde_json::Value,
        err: Option<&str>,
    ) -> Vec<(u64, Rep)> {
        answers(background_preferences_saved(&mut self.state, id, doc, err))
    }
    fn has_owner(&self) -> bool {
        generation_state(&self.state)
            .background_portal
            .authority
            .snapshot()
            .owners
            .iter()
            .any(|o| o.background)
    }
    fn perm(&self) -> Perm {
        persistent_state(&self.state).background_portal.records[0].permission
    }
}

fn origin() -> DesktopServiceOrigin {
    service_origin((400, 40), Some((501, 51)), None, BTreeMap::new())
}
fn principal() -> RegisteredPrincipalId {
    RegisteredPrincipalId::new("fixture-app").unwrap()
}
fn reg_p() -> DesktopServicePrincipal {
    DesktopServicePrincipal::Registered {
        application_id: "fixture-app".into(),
    }
}
fn launch() -> DesktopApplicationInstance {
    DesktopApplicationInstance::Launch { serial: 501 }
}
fn allow_r(req: u64) -> Vec<(u64, Rep)> {
    vec![(
        req,
        Rep::Background {
            background: true,
            autostart: false,
        },
    )]
}
fn req_op(req: u64, autostart: bool) -> Op {
    Op::RequestBackground {
        sender: ":1.5".into(),
        request_handle: format!("/request/example{req}"),
        parent_window: String::new(),
        reason: Some("Finish transfer".into()),
        autostart,
        commandline: None,
        dbus_activatable: false,
    }
}
fn answers(action: Act) -> Vec<(u64, Rep)> {
    match action {
        Act::AnswerDesktopServiceRequest { request, body } => {
            vec![(request, serde_json::from_slice(&body).unwrap())]
        }
        Act::Batch { actions } => actions.into_iter().flat_map(answers).collect(),
        _ => Vec::new(),
    }
}

#[test]
fn background_admission_consent_protection_and_live_routing() {
    use seeddesk_core::widget_inspection::validate_widget_inventory_payload;

    let mut b = Bg::new();
    let flatpak = DesktopServicePrincipal::Flatpak {
        application_id: "org.example.App".into(),
    };
    let proc_inst = DesktopApplicationInstance::Process {
        pid: 501,
        start_ticks: 51,
    };
    for (proof, inst, relay) in [
        (None, launch(), true),
        (Some(flatpak), launch(), true),
        (Some(reg_p()), proc_inst, true),
        (Some(reg_p()), launch(), false),
    ] {
        assert_eq!(
            answers(b.call(1, req_op(1, false), proof, inst, relay)),
            vec![(1, Rep::NotAllowed)]
        );
    }
    assert_eq!(b.ask(1), Act::None);
    validate_background(&b.state).unwrap();

    // Exclusive local consent rejects remote keys, replaced holds, wallpaper preemption, and unsettled clicks.
    refresh_scene(&mut b.state);
    let route = InteractionRoute::of(&b.state);
    assert!(
        (route.keyboard(), route.pointer())
            == (
                InteractionOwner::PortalConsent,
                InteractionOwner::PortalConsent
            )
            && (b.state.appearance.scene_plane, b.state.capture_scene_plane)
                == (ScenePlane::Exclusive, ScenePlane::Chrome)
            && b.state.input_access.local_only
    );
    let inv = shell_ui_inventory(&b.state);
    validate_widget_inventory_payload(&inv).unwrap();
    let allow = inv
        .nodes
        .iter()
        .find(|n| n.control_id.as_deref() == Some("background.allow-once"))
        .unwrap();
    let hold = background_consent_hold_identity(&b.state, allow).unwrap();
    assert!(background_consent_hold_current(&b.state, &hold));
    assert_eq!(
        handle_key(
            &mut b.state,
            key_press_full(ESCAPE_EVDEV_CODE, false, true),
            None
        ),
        (Act::None, true)
    );
    let btn = background_consent_layout(&b.state)
        .unwrap()
        .buttons
        .iter()
        .find(|x| x.target == BackgroundConsentTarget::Answer(Choice::AllowOnce))
        .unwrap()
        .rectangle;
    b.state.pointer = rect_center(btn);
    b.edge(Btn::Pressed);
    background_request_closed(&mut b.state, 1);
    b.ask(2);
    assert!(
        !background_consent_hold_current(&b.state, &hold) && b.edge(Btn::Released) == Act::None
    );

    let pending = background_consent_views(&b.state)[0].clone();
    b.edge(Btn::Pressed);
    begin_wallpaper(&mut b.state, 11);
    let mut painted = Vec::new();
    push_background_consent(&mut painted, &b.state);
    assert!(
        painted.is_empty()
            && !background_consent_shown(&b.state)
            && portal_service_request_closed(&mut b.state, 11) == Act::None
    );
    assert!(
        background_consent_layout(&b.state).unwrap().view == pending
            && b.edge(Btn::Released) == Act::None
            && consent_settling(&b.state)
    );
    b.clock.advance(BAR_SETTLE);
    assert!(!consent_settling(&b.state));
    b.edge(Btn::Pressed);
    assert_eq!(answers(b.edge(Btn::Released)), allow_r(2));
    let snap = b.state.persistent_state.encode();
    let op = Op::SetStatus {
        sender: ":1.5".into(),
        message: Some("Ok".into()),
    };
    assert_eq!(
        answers(b.call(3, op, Some(reg_p()), launch(), true)),
        vec![(3, Rep::StatusSet)]
    );
    assert_eq!(settle_background(&mut b.state), Act::None);
    b.call(
        4,
        Op::OwnerLost {
            sender: ":1.5".into(),
        },
        None,
        launch(),
        true,
    );
    assert!(!b.has_owner() && b.state.persistent_state == snap);
}

#[test]
fn background_save_receipts_recovery_and_quiet_lifetime() {
    // Full-doc receipt binding, uncertain reply, and late reconciliation.
    let (mut b, w) = Bg::remember();
    assert!(b.saved(None, &w.expected, None).is_empty());
    let mut other = w.expected.clone();
    other["unrelated"] = true.into();
    assert_eq!(b.saved(Some(w.write.id), &other, None), allow_r(1));
    assert!(b.has_owner() && generation_state(&b.state).background_portal.write.is_some());
    assert!(b.saved(Some(w.write.id), &w.expected, None).is_empty() && b.perm() == Perm::Allow);

    // Failed save rolls back background prefs; inactive session withdraws pending consent while reconciling save.
    let (mut b, w) = Bg::remember();
    assert_eq!(
        b.saved(Some(w.write.id), &w.expected, Some("refused")),
        allow_r(1)
    );
    assert!(persistent_state(&b.state)
        .background_portal
        .records
        .is_empty());

    let (mut b, w) = Bg::remember();
    b.state.power.session_active = false;
    assert_eq!(
        answers(settle_background(&mut b.state)),
        vec![(1, Rep::Cancelled)]
    );
    assert!(
        b.saved(Some(w.write.id), &w.expected, None).is_empty()
            && !b.has_owner()
            && b.perm() == Perm::Allow
    );

    // Authority waits for preference recovery and remembers pre-init instance loss.
    let mut b = Bg::new();
    update_generation_state(&mut b.state, |g| {
        g.background_portal = BackgroundRuntime::default();
        g.preferences_read_error = Some("unreadable".into());
    });
    assert_eq!(answers(b.ask(1)), vec![(1, Rep::NotAllowed)]);
    background_instance_lost(&mut b.state, launch());
    update_generation_state(&mut b.state, |g| g.preferences_read_error = None);
    initialize_background(&mut b.state);
    assert_eq!(answers(b.ask(2)), vec![(2, Rep::NotAllowed)]);
}

#[test]
fn background_settings_deadlines_window_context_and_startup_recipe() {
    let mut b = Bg::new();
    let rev = SetOp::Revoke {
        principal: principal(),
        expected_revision: 0,
    };
    assert_eq!(b.settings(8, rev.clone()), Act::None);
    b.clock.advance(Duration::from_secs(119));
    b.decide(Choice::ConfirmChange, true);
    let w = b.write();
    b.clock.advance(Duration::from_secs(1));
    assert_eq!(
        answers(settle_background(&mut b.state)),
        vec![(8, Rep::Expired)]
    );
    assert!(b.saved(Some(w.write.id), &w.expected, None).is_empty() && b.perm() == Perm::Block);

    let mut b = Bg::new();
    b.settings(9, rev);
    let view = background_consent_views(&b.state).remove(0);
    b.state.windows.retain(|x| {
        x.application_instance != Some(DesktopApplicationInstance::Launch { serial: 77 })
    });
    assert_eq!(
        answers(decide_background_consent(
            &mut b.state,
            &view,
            Choice::ConfirmChange,
            true
        )),
        vec![(9, Rep::Cancelled)]
    );

    // SetStartup writes Separate + default_recipe; catalog removal during save suppresses startup.
    let mut b = Bg::new();
    let mut app = catalog_app("fixture-app", 640, 480);
    (app.background, app.open_path, app.command_argv) = (true, true, true);
    let _catalog = hold_catalog(vec![app]);
    assert_eq!(
        b.settings(
            9,
            SetOp::SetStartup {
                principal: principal(),
                expected_revision: 0,
                enabled: true
            }
        ),
        Act::None
    );
    let view = background_consent_views(&b.state).remove(0);
    assert_eq!(
        decide_background_consent(&mut b.state, &view, Choice::ConfirmChange, false),
        Act::None
    );
    let act = decide_background_consent(&mut b.state, &view, Choice::ConfirmChange, true);
    let w = b.write();
    validate_background(&b.state).unwrap();
    assert_eq!(
        act,
        Act::SavePersistentState {
            request: Some(w.write.id)
        }
    );
    let doc: PersistentState = serde_json::from_value(w.expected.clone()).unwrap();
    assert_eq!(
        doc.autostart.get(&background_startup_key(&principal())),
        Some(&StartupMode::Separate)
    );
    let entry = doc.background_portal.records[0].startup.as_ref().unwrap();
    assert!(entry.enabled && entry.recipe == default_recipe(&principal()).unwrap());
    let done = b.saved(Some(w.write.id), &w.expected, None);
    assert!(
        matches!(done.as_slice(), [(9, Rep::Settings { snapshot })] if snapshot.preferences[0].startup.as_ref().is_some_and(|e| e.enabled))
    );
    let mut auto = Bg::new();
    update_generation_state(&mut auto.state, |g| {
        let mut enc = serde_json::to_value(&g.autostart).unwrap();
        enc["catalog_complete"] = true.into();
        g.autostart = serde_json::from_value(enc).unwrap();
    });
    update_persistent_state(&mut auto.state, |p| {
        p.autostart
            .insert(background_startup_key(&principal()), StartupMode::Separate);
    });
    assert_eq!(
        auto.call(12, req_op(12, true), Some(reg_p()), launch(), true),
        Act::None
    );
    assert!(answers(auto.decide(Choice::RememberAllow, true)).is_empty());
    let aw = auto.write();
    assert_eq!(
        auto.saved(Some(aw.write.id), &aw.expected, None),
        vec![(
            12,
            Rep::Background {
                background: true,
                autostart: true,
            }
        )]
    );

    // Live DesktopServiceRequest routing enters background handler and surfaces consent.
    let b = Bg::new();
    let body = serde_json::to_vec(&BackgroundRequest {
        service: BACKGROUND_SERVICE.into(),
        version: BACKGROUND_VERSION,
        issued_at_millis: Some(now_millis()),
        operation: req_op(19, false),
    })
    .unwrap();
    let DesktopResponse::Updated { state: routed, .. } = handle_request(
        BrokerRequest::Event {
            state: b.state,
            event: DesktopEvent::DesktopServiceRequest {
                request: 19,
                confined_network: None,
                principal: Some(reg_p()),
                authenticated_relay: true,
                authenticated_image: None,
                source: DesktopServiceRequestSource::Application,
                application_id: "fixture-app".into(),
                application_instance: launch(),
                origin: origin(),
                body,
                descriptor: false,
            },
        },
        &DesktopPolicy::default(),
    ) else {
        panic!()
    };
    assert_eq!(background_consent_views(&routed).len(), 1);
    validate_background(&routed).unwrap();
}

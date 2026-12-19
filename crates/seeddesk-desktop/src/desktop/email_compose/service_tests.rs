use super::super::super::portal_test_support::{
    active_desk_state, flat_actions, proc_ref, publish_catalog, service_origin, write_desktop_entry,
};
use super::*;
use DesktopAction as Act;

struct Readers {
    requests: std::sync::mpsc::Receiver<Read>,
    answers: std::sync::mpsc::SyncSender<ReadAnswer>,
    _reap_req: std::sync::mpsc::Receiver<Vec<ProcessReference>>,
    _reap_ans: std::sync::mpsc::SyncSender<Vec<ProcessReference>>,
}

impl Readers {
    fn new() -> Self {
        let (reader, requests, answers) = desktop_reader::DesktopReader::mailboxes();
        let (reaper, reap_req, reap_ans) = desktop_reader::DesktopReader::mailboxes();
        let rt = Runtime {
            reader: Some(reader),
            reaper: Some(reaper),
            reaping: true,
            ..Default::default()
        };
        RUNTIME.with(|h| *h.borrow_mut() = rt);
        Self {
            requests,
            answers,
            _reap_req: reap_req,
            _reap_ans: reap_ans,
        }
    }
    fn complete(&self) {
        self.answers
            .send(read(self.requests.try_recv().expect("one read")))
            .unwrap();
    }
}

impl Drop for Readers {
    fn drop(&mut self) {
        RUNTIME.with(|h| *h.borrow_mut() = Runtime::default());
    }
}

fn reply(action: Act) -> Reply {
    let Act::AnswerDesktopServiceRequest { body, .. } = action else {
        panic!()
    };
    wire::decode(&body, false).unwrap()
}
fn admission() -> Admission {
    Admission {
        source: DesktopServiceRequestSource::Application,
        application: "test-caller".into(),
        instance: DesktopApplicationInstance::Launch { serial: 7 },
        relay: true,
        image: None,
        origin: service_origin(
            (20, 200),
            Some((20, 200)),
            Some("test-caller"),
            BTreeMap::new(),
        ),
    }
}
fn test_scope(suffix: &str) -> wire::Scope {
    wire::Scope {
        bus: seeddesk_core::service_principal::DelegatedProcessIdentity {
            pid: 40,
            start_ticks: 400,
        },
        sender: ":1.9".into(),
        handle: format!("/org/freedesktop/portal/desktop/request/1_9/{suffix}"),
    }
}
fn call_h(s: &mut DesktopState, req: u64, adm: &Admission, sc: &wire::Scope, op: Operation) -> Act {
    let body = wire::encode(&Call::new(sc.clone(), op)).unwrap();
    handle(s, req, adm, None, &body, false)
}

#[test]
fn helper_retirement_and_generation_dispatch_checkpoint_recovery() {
    let root = tempfile::tempdir().unwrap();
    let r = proc_ref(42, 77);
    let dir = root.path().join("42");
    fs::create_dir(&dir).unwrap();
    seeddesk_atomic_file::write(
        dir.join("stat"),
        format!("42 (fix) S{} 77", " 0".repeat(18)),
    )
    .unwrap();
    assert!(!helper_gone_at(root.path(), r) && helper_gone_at(root.path(), proc_ref(42, 78)));
    seeddesk_atomic_file::write(dir.join("stat"), b"unavailable").unwrap();
    assert!(!helper_gone_at(root.path(), r));
    fs::remove_file(dir.join("stat")).unwrap();
    assert!(!helper_gone_at(root.path(), r));
    fs::remove_dir(&dir).unwrap();
    assert!(helper_gone_at(root.path(), r));

    // Manifest helper selection, DiscardAnswer rollback, and single dispatch across checkpoint recovery.
    let held = program::hold_test_catalog();
    let inst = tempfile::tempdir().unwrap();
    let extra = "MimeType=x-scheme-handler/mailto;\nX-SeedDesk-Email=mailto-attachments-v1\n";
    write_desktop_entry(
        inst.path(),
        "Org.Composer",
        "Composer",
        "/usr/bin/true --compose %U",
        extra,
    );
    publish_catalog(&held, inst.path());
    let mut state = active_desk_state();
    for w in &mut state.windows {
        w.client_connection = 1000 + w.id;
    }
    let readers = Readers::new();
    let (adm, sc) = (admission(), test_scope("fixture"));
    let ev = |request, op| DesktopEvent::DesktopServiceRequest {
        request,
        confined_network: None,
        source: adm.source,
        application_id: adm.application.clone(),
        application_instance: adm.instance,
        principal: None,
        authenticated_relay: adm.relay,
        authenticated_image: None,
        origin: adm.origin.clone(),
        body: wire::encode(&Call::new(sc.clone(), op)).unwrap(),
        descriptor: false,
    };
    let mut pipe = super::super::super::tests::EmailPipe::restored(state);
    let begin = Operation::Begin {
        fields: crate::portal_dbus::email_compose::Fields {
            subject: Some("Opaque & {subject}".into()),
            body: Some("Grüße\n$(literal) %".into()),
            ..Default::default()
        },
        attachments: 0,
        parent: String::new(),
        activation_token: Some("opaque-bearer".into()),
        association_hint: Some("Org.Composer.desktop".into()),
    };
    let Reply::Begun { id, .. } = reply(pipe.event(ev(10, begin))) else {
        panic!()
    };
    let mut state = pipe.export();
    let call = |s: &mut DesktopState, req, op| call_h(s, req, &adm, &sc, op);
    let Act::AnswerDesktopServiceRequest { body, .. } =
        call(&mut state, 11, Operation::Choose { id })
    else {
        panic!()
    };
    assert!(matches!(
        wire::decode::<seeddesk_core::resource_choice::PortalReply>(&body, false),
        Ok(seeddesk_core::resource_choice::PortalReply::Selected { .. })
    ));
    assert!(launcher_spec(
        super::super::super::constants::DESKTOP_ENTRY_NATIVE_PAYLOAD_APPLICATION_ID
    )
    .is_some());
    assert_eq!(
        call(&mut state, 12, Operation::Prepare { id, staged: None }),
        Act::None
    );
    assert_eq!(poll(&mut state), Act::None);
    readers.complete();
    assert!(matches!(reply(poll(&mut state)), Reply::Prepared { .. }));
    let windows = state.windows.clone();
    assert_eq!(
        call(&mut state, 13, Operation::Publish { id, custody: None }),
        Act::None
    );

    let mut pipe = super::super::super::tests::EmailPipe::restored(state);
    let before = pipe.export();
    let launches = |act: Act| {
        flat_actions(act)
            .into_iter()
            .filter(|a| matches!(a, Act::LaunchApplication { .. }))
            .count()
    };
    let propose = |s: &mut DesktopState| {
        poll(s);
        readers.complete();
        poll(s)
    };
    assert_eq!(launches(pipe.propose(propose)), 1);
    pipe.discard();
    assert_eq!(
        generation_state(&pipe.export()).email_compose,
        generation_state(&before).email_compose
    );
    assert_eq!(launches(pipe.propose(propose)), 1);
    let mut pipe = super::super::super::tests::EmailPipe::restored(pipe.export());
    let dup = pipe.event(ev(14, Operation::Publish { id, custody: None }));
    assert!(matches!(reply(dup), Reply::Dispatched) && pipe.export().windows == windows);
}

#[test]
fn composition_notice_keeps_language_identity_after_finish_and_reload() {
    use seeddesk_core::resource_choice::{ChoiceCall, ChoiceOperation, ChoiceReply};

    let mut state = active_desk_state();
    let (adm, sc, id) = (admission(), test_scope("notice"), [9; 16]);
    let owner = source(&adm, None, &sc).unwrap();
    let chooser = DesktopApplicationInstance::Launch { serial: 99 };
    let ticket = "resource-choice:0123456789abcdef0123456789abcdef";
    let handler = Handler {
        kind: ProgramKind::Entry,
        program: "Org.Composer".into(),
        name: "Opaque {Composer}".into(),
        detail: String::new(),
        claims: true,
        default: false,
        sandbox: None,
    };
    let q = Question {
        resource: Resource::Uri {
            uri: b"mailto:".to_vec(),
        },
        mime_type: MAILTO.into(),
        handlers: vec![handler.clone()],
        writable: false,
        omitted: 0,
        remember: Default::default(),
    };
    let resources = serde_json::from_value(serde_json::json!({"pending": [{
        "handle": sc.handle, "application": adm.application, "instance": adm.instance,
        "origin": adm.origin, "prepare_request": null, "question": q, "ticket": ticket,
        "window": chooser, "completion": null, "selected": handler, "persist": false,
        "reveal": false, "activation_token": "opaque-token", "handed_off": false,
        "external_selection": true, "published_resource": null, "wait_micros": 0
    }]}))
    .unwrap();
    update_generation_state(&mut state, |g| {
        g.resource_open = resources;
        g.email_compose
            .authority
            .begin(
                owner.clone(),
                Request {
                    fields: Default::default(),
                    attachments: 0,
                    parent_name: String::new(),
                    parent_window: None,
                    activation_token: None,
                },
                id,
            )
            .unwrap();
        g.email_compose.slots.push(Slot {
            id,
            candidates: Vec::new(),
            association: None,
            choosing: true,
            completed: false,
            save_claimed: false,
            receipt_waiter: None,
            job: None,
        });
    });
    call_h(
        &mut state,
        10,
        &adm,
        &sc,
        Operation::Complete {
            id,
            saved: false,
            warning: Some(Notice::HandoffUnconfirmed),
        },
    );
    call_h(&mut state, 11, &adm, &sc, Operation::Finished { id });
    assert!(
        !generation_state(&state).email_compose.active()
            && generation_state(&state).email_compose.presentations.len() == 1
    );
    let before = serde_json::to_value(&generation_state(&state).resource_open).unwrap();
    let mut state = super::super::super::tests::EmailPipe::restored(state).export();
    update_persistent_state(&mut state, |p| {
        p.locale.language = seeddesk_locale::Language::German
    });
    assert_eq!(poll(&mut state), Act::None);
    let after = serde_json::to_value(&generation_state(&state).resource_open).unwrap();
    for k in ["ticket", "activation_token", "wait_micros", "question"] {
        assert_eq!(before["pending"][0][k], after["pending"][0][k]);
    }
    let choice = |operation| {
        serde_json::to_vec(&ChoiceCall {
            service: seeddesk_core::resource_choice::CHOICE_SERVICE.into(),
            version: 1,
            ticket: ticket.into(),
            operation,
        })
        .unwrap()
    };
    opening_services::with_resources(&mut state, |res, _| {
        let Act::AnswerDesktopServiceRequest { body, .. } = res.handle_choice(
            12,
            FILE_EXPLORER_APPLICATION_ID,
            chooser,
            &choice(ChoiceOperation::Status),
            false,
        ) else {
            panic!()
        };
        let ChoiceReply::Unavailable { reason } = serde_json::from_slice(&body).unwrap() else {
            panic!()
        };
        assert_eq!(
            reason,
            Notice::HandoffUnconfirmed
                .owned()
                .render(seeddesk_locale::Language::German)
                .unwrap()
        );
        res.handle_choice(
            13,
            FILE_EXPLORER_APPLICATION_ID,
            chooser,
            &choice(ChoiceOperation::Acknowledge),
            false,
        )
    });
    assert!(
        poll(&mut state) == Act::None
            && generation_state(&state)
                .email_compose
                .presentations
                .is_empty()
    );
}

#[test]
fn refused_draft_tells_the_person_in_a_notice_why_nothing_opened() {
    let held = program::hold_test_catalog();
    let inst = tempfile::tempdir().unwrap();
    // An ordinary email program: it opens mailto: links, but declares no
    // SeedDesk draft profile, as no email program does.
    write_desktop_entry(
        inst.path(),
        "Org.Mail",
        "Mail",
        "/usr/bin/true %u",
        "MimeType=x-scheme-handler/mailto;\n",
    );
    publish_catalog(&held, inst.path());
    let mut state = active_desk_state();
    let adm = admission();
    let long = "x".repeat(seeddesk_core::resource_choice::MAX_URI);
    let cases = [
        (2, "Short", Notice::NoCapableAttachmentHandler),
        (0, long.as_str(), Notice::DraftTooLong),
        (0, "Short", Notice::NoCapableHandler),
    ];
    for (index, (attachments, body, notice)) in cases.into_iter().enumerate() {
        let begin = Operation::Begin {
            fields: Fields {
                addresses: vec!["first@example.test".into()],
                body: Some(body.into()),
                ..Default::default()
            },
            attachments,
            parent: String::new(),
            activation_token: None,
            association_hint: Some("Org.Mail.desktop".into()),
        };
        let scope = test_scope(&format!("refused{index}"));
        let answered = reply(call_h(&mut state, 10 + index as u64, &adm, &scope, begin));
        assert!(matches!(answered, Reply::Unavailable { notice: refused } if refused == notice));
        let generation = generation_state(&state);
        assert!(!generation.email_compose.active());
        assert_eq!(generation.notifications.items.len(), index + 1);
        let shown = &generation.notifications.items[0].notification;
        assert_eq!(shown.summary, "Email draft not opened");
        assert_eq!(shown.body, english_text(notice));
        // The notice explains; it never repeats what the draft contained.
        assert!(!shown.body.contains("first@example.test") && !shown.body.contains(body));
    }
    assert_eq!(
        english_text(Notice::DraftTooLong),
        "This email draft is too long to hand to your email application."
    );

    update_persistent_state(&mut state, |p| {
        p.locale.language = seeddesk_locale::Language::German
    });
    let begin = Operation::Begin {
        fields: Default::default(),
        attachments: 1,
        parent: String::new(),
        activation_token: None,
        association_hint: None,
    };
    reply(call_h(&mut state, 20, &adm, &test_scope("german"), begin));
    let shown = &generation_state(&state).notifications.items[0].notification;
    assert_eq!(shown.summary, "E-Mail-Entwurf nicht geöffnet");
    assert_eq!(
        shown.body,
        "Keine installierte E-Mail-Anwendung kann diesen Entwurf mit allen Anhängen öffnen."
    );
}

fn english_text(notice: Notice) -> String {
    notice
        .owned()
        .render(seeddesk_locale::Language::English)
        .unwrap()
}

#[test]
fn attachment_free_draft_link_reaches_an_undeclared_default_program_through_the_shared_opener() {
    use seeddesk_core::resource_choice::{PortalCall, PortalOperation, PortalReply};

    let held = program::hold_test_catalog();
    let inst = tempfile::tempdir().unwrap();
    write_desktop_entry(
        inst.path(),
        "Org.Mail",
        "Mail",
        "/usr/bin/true --compose %u",
        "MimeType=x-scheme-handler/mailto;\n",
    );
    publish_catalog(&held, inst.path());
    let mut state = active_desk_state();
    let adm = admission();
    let fields = Fields {
        addresses: vec!["first@example.test".into()],
        subject: Some("Opaque & {subject}".into()),
        body: Some("Grüße\n$(literal) %".into()),
        ..Default::default()
    };
    // What the Email portal's worker sends for a draft without attachments.
    let link = Resource::Uri {
        uri: fields.mailto(&[]).unwrap().into_bytes(),
    };
    let call = |operation| {
        serde_json::to_vec(&PortalCall {
            service: seeddesk_core::resource_choice::PORTAL_SERVICE.into(),
            version: seeddesk_core::resource_choice::VERSION,
            handle: test_scope("link").handle,
            operation,
        })
        .unwrap()
    };
    let ask = |state: &mut DesktopState, request, operation| {
        let Act::AnswerDesktopServiceRequest { body, .. } =
            flat_actions(opening_services::handle_resource_portal(
                state,
                request,
                adm.application.clone(),
                adm.instance,
                adm.origin.clone(),
                &call(operation),
                false,
            ))
            .into_iter()
            .find(|action| matches!(action, Act::AnswerDesktopServiceRequest { .. }))
            .unwrap()
        else {
            unreachable!()
        };
        serde_json::from_slice::<PortalReply>(&body).unwrap()
    };
    let selected = ask(
        &mut state,
        10,
        PortalOperation::Prepare {
            resource: link.clone(),
            mime_type: MAILTO.into(),
            default: Some("Org.Mail.desktop".into()),
            ask: false,
            writable: false,
            reveal: false,
            activation_token: None,
            caller: None,
            runs_when_opened: false,
            remember_file: false,
        },
    );
    let PortalReply::Selected { handler, .. } = selected else {
        panic!("the default email program is selected without asking")
    };
    assert_eq!(handler.program, "Org.Mail");
    let action = opening_services::handle_resource_portal(
        &mut state,
        11,
        adm.application.clone(),
        adm.instance,
        adm.origin.clone(),
        &call(PortalOperation::Handoff {
            resource: link.clone(),
        }),
        false,
    );
    let Resource::Uri { uri } = &link else {
        unreachable!()
    };
    let launches: Vec<_> = flat_actions(action)
        .into_iter()
        .filter_map(|action| match action {
            Act::LaunchApplication { parameters, .. } => Some(parameters),
            _ => None,
        })
        .collect();
    assert_eq!(launches.len(), 1);
    assert!(
        launches[0].values().any(|value| value
            .windows(uri.len())
            .any(|window| window == uri.as_slice())),
        "the whole draft reaches the program as one unchanged link"
    );
    let completed = ask(
        &mut state,
        12,
        PortalOperation::Complete {
            saved: false,
            warning: None,
        },
    );
    assert!(matches!(completed, PortalReply::Accepted));
    assert!(!generation_state(&state).email_compose.active());
}

use super::*;
use seeddesk_printing::test_support as fixture;

struct Policy {
    endpoint: PolicyEndpoint,
    locked: Arc<AtomicBool>,
    /// While true, delays answering `ChoosePrint` so tests can act before the worker finishes
    /// printing; prevents a scheduler race where the worker completes first under load.
    held: Arc<seeddesk_wait::Shared<bool>>,
    choices: Arc<AtomicUsize>,
    registrations: Arc<Mutex<Vec<seeddesk_printing::JobIdentity>>>,
    _server: crate::test_dbus::PolicyServer,
}
impl Policy {
    fn new() -> Self {
        let locked = Arc::new(AtomicBool::new(false));
        let held = Arc::new(seeddesk_wait::Shared::new(false));
        let choices = Arc::new(AtomicUsize::new(0));
        let registrations = Arc::new(Mutex::new(Vec::new()));
        let registered = registrations.clone();
        let (lock, hold, count, release) =
            (locked.clone(), held.clone(), choices.clone(), held.clone());
        let server = crate::test_dbus::PolicyServer::start(
            "print",
            Some(Box::new(move || release.update(|held| *held = false))),
            move |incoming| {
                assert!(
                    incoming.descriptor.is_none(),
                    "document bytes never enter generation policy"
                );
                let call = portal::decode_policy_call(&incoming.body).unwrap();
                let reply = if lock.load(Ordering::Acquire) {
                    PolicyReply::Refused {
                        reason: Refusal::Locked,
                    }
                } else {
                    match call {
                        PolicyCall::ChoosePrint { request, .. } => {
                            drop(hold.wait_until(&seeddesk_wait::Forever, |held| !*held));
                            count.fetch_add(1, Ordering::Relaxed);
                            PolicyReply::PrintChosen {
                                printer: Box::new(request.printers[request.selected].clone()),
                                options: request.options,
                                render: request.render,
                            }
                        }
                        PolicyCall::RegisterAcceptedPrintJob { destination, id } => {
                            assert!(
                                incoming.delegated_pid.is_none(),
                                "accepted work outlives its original caller"
                            );
                            registered
                                .lock()
                                .unwrap()
                                .push(seeddesk_printing::JobIdentity { destination, id });
                            // Registration failure must never undo the accepted print.
                            PolicyReply::Refused {
                                reason: Refusal::Transport,
                            }
                        }
                        PolicyCall::CompletePrint { .. } | PolicyCall::CancelRequest { .. } => {
                            PolicyReply::Accepted
                        }
                        _ => panic!("unexpected printing policy operation"),
                    }
                };
                let _ = desktop_service::answer_call(
                    &incoming.connection,
                    &portal::encode_policy_reply(reply).unwrap(),
                );
            },
        );
        Self {
            endpoint: server.endpoint(),
            locked,
            held,
            choices,
            registrations,
            _server: server,
        }
    }
}
fn method(member: &str, body: Vec<Value>, owner: &str) -> Message {
    crate::test_dbus::portal_call(owner, 7, PRINT_INTERFACE, member, body)
}
fn prepare(handle: &str) -> Message {
    method(
        "PreparePrint",
        vec![
            Value::Str(String::new()),
            Value::Str("Fixture document".into()),
            dictionary(vec![
                ("n-copies", Value::Str("2".into())),
                ("duplex", Value::Str("vertical".into())),
            ]),
            empty_dictionary(),
            dictionary(vec![("handle_token", Value::Str(handle.into()))]),
        ],
        ":1.20",
    )
}
fn document(fixture: &fixture::Fixture, handle: &str, token: u32, owner: &str) -> Message {
    let path = fixture.root.join("source.pdf");
    seeddesk_atomic_file::write(
        &path,
        include_bytes!("../../seeddesk-printing/tests/document.pdf"),
    )
    .unwrap();
    let file = File::open(path).unwrap();
    let mut call = method("Print", vec![], owner);
    let fd = call.attach_unix_fd(file.into()).unwrap();
    call.with_body(vec![
        Value::Str(String::new()),
        Value::Str("Fixture document".into()),
        fd,
        dictionary(vec![
            ("handle_token", Value::Str(handle.into())),
            ("token", Value::Uint32(token)),
        ]),
    ])
}
fn response(service: &mut PortalService) -> Message {
    let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(8));
    loop {
        if let Some(message) = service
            .poll()
            .into_iter()
            .find(|m| m.member.as_deref() == Some("Response"))
        {
            return message;
        }
        assert!(
            !seeddesk_test_seal::hang_guard::passed(deadline),
            "print response deadline"
        );
        // The service's workers announce nothing to the test; poll again.
        thread::yield_now();
    }
}
#[test]
fn printing_preparation_is_owned_single_use_and_never_replays_after_uncertain_submission() {
    let fixture = fixture::Fixture::new();
    let policy = Policy::new();
    let mut service = PortalService::new(policy.endpoint.clone());
    service.printing.client = Some(fixture.client());
    let pid = Some(std::process::id());
    let mut preparation = prepare("prepare");
    preparation.body[2] = dictionary(vec![
        ("n-copies", Value::Str("2".into())),
        ("duplex", Value::Str("vertical".into())),
        ("orientation", Value::Str("landscape".into())),
        ("print-pages", Value::Str("ranges".into())),
        ("page-ranges", Value::Str("0-1,4".into())),
    ]);
    assert!(service.handle_print(&preparation, pid).error_name.is_none());
    let answer = response(&mut service);
    assert_eq!(answer.body[0], Value::Uint32(0));
    let token = answer.body[1]
        .entry("token")
        .and_then(|v| {
            if let Value::Uint32(n) = v {
                Some(*n)
            } else {
                None
            }
        })
        .unwrap();
    assert!(token > 0);
    assert_eq!(
        answer.body[1]
            .entry("settings")
            .unwrap()
            .entry("n-copies")
            .and_then(Value::as_str),
        Some("1"),
        "the caller renders one copy; the token retains the spooler count"
    );
    assert_eq!(
        answer.body[1].entry("seeddesk-copies"),
        Some(&Value::Uint32(2))
    );
    assert_eq!(
        answer.body[1]
            .entry("settings")
            .unwrap()
            .entry("duplex")
            .and_then(Value::as_str),
        Some("vertical")
    );
    assert_eq!(
        answer.body[1].entry("page-setup").unwrap().entry("Width"),
        Some(&Value::Double(210.0))
    );
    assert_eq!(
        answer.body[1]
            .entry("settings")
            .unwrap()
            .entry("page-ranges")
            .and_then(Value::as_str),
        Some("0-1,4")
    );
    assert_eq!(
        answer.body[1]
            .entry("page-setup")
            .unwrap()
            .entry("Orientation")
            .and_then(Value::as_str),
        Some("landscape")
    );
    assert_eq!(service.printing.tokens[&token].title, "Fixture document");
    let stolen = document(&fixture, "stolen", token, ":1.21");
    assert!(service.handle_print(&stolen, pid).error_name.is_some());
    seeddesk_atomic_file::write(fixture.root.join("lose-reply"), b"").unwrap();
    let mut print = document(&fixture, "print", token, ":1.20");
    print.body[1] = Value::Str("Different unapproved title".into());
    assert!(service.handle_print(&print, pid).error_name.is_none());
    let result = response(&mut service);
    assert_eq!(result.body[0], Value::Uint32(2));
    assert!(result.body[1]
        .entry("seeddesk-error")
        .and_then(Value::as_str)
        .unwrap()
        .contains("second copy"));
    assert!(service
        .handle_print(&document(&fixture, "reuse", token, ":1.20"), pid)
        .error_name
        .is_some());
    assert_eq!(fixture.client().jobs().unwrap().len(), 1);
    let jobs: serde_json::Value =
        serde_json::from_slice(&std::fs::read(fixture.root.join("jobs.json")).unwrap()).unwrap();
    assert_eq!(jobs[0]["options"]["copies"], 2);
    assert_eq!(jobs[0]["options"]["job-name"], "Fixture document");
    assert!(jobs[0]["options"].get("page-ranges").is_none());
    assert!(jobs[0]["options"].get("orientation-requested").is_none());
    assert_eq!(policy.choices.load(Ordering::Acquire), 1);
    assert_eq!(
        std::fs::read(fixture.root.join("document-1.pdf")).unwrap(),
        include_bytes!("../../seeddesk-printing/tests/document.pdf")
    );
    service.disconnect();
}
#[test]
fn printing_without_preparation_prompts_and_cancel_lock_invalid_fd_and_sender_loss_do_not_print() {
    let fixture = fixture::Fixture::new();
    let policy = Policy::new();
    let mut service = PortalService::new(policy.endpoint.clone());
    service.printing.client = Some(fixture.client());
    let pid = Some(std::process::id());
    assert!(service
        .handle_print(&document(&fixture, "ordinary", 0, ":1.20"), pid)
        .error_name
        .is_none());
    assert_eq!(response(&mut service).body[0], Value::Uint32(0));
    assert_eq!(policy.choices.load(Ordering::Acquire), 1);
    let jobs = fixture.client().current_jobs().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(
        *policy.registrations.lock().unwrap(),
        [seeddesk_printing::JobIdentity::from(&jobs[0])]
    );
    policy.locked.store(true, Ordering::Release);
    service.handle_print(&document(&fixture, "locked", 0, ":1.20"), pid);
    assert_eq!(response(&mut service).body[0], Value::Uint32(1));
    policy.locked.store(false, Ordering::Release);
    service.handle_print(&prepare("abandoned"), pid);
    response(&mut service);
    assert_eq!(service.printing.tokens.len(), 1);
    let expired = *service.printing.tokens.keys().next().unwrap();
    service.printing.tokens.get_mut(&expired).unwrap().expires = seeddesk_core::clock::behaviour();
    assert!(service
        .handle_print(&document(&fixture, "expired", expired, ":1.20"), pid)
        .error_name
        .is_some());
    assert!(service.printing.tokens.is_empty());
    service.handle_print(&prepare("disconnected"), pid);
    response(&mut service);
    assert_eq!(service.printing.tokens.len(), 1);
    service.sender_disconnected(":1.20");
    assert!(service.printing.tokens.is_empty());
    // Hold `ChoosePrint` open until sender disconnect is delivered so the worker hits cancellation
    // instead of racing the test thread to submit and print under load.
    policy.held.update(|held| *held = true);
    let call = document(&fixture, "cancel", 0, ":1.20");
    service.handle_print(&call, pid);
    service.sender_disconnected(":1.20");
    policy.held.update(|held| *held = false);
    let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(8));
    while service.active_workers.load(Ordering::Acquire) != 0 {
        assert!(service.poll().is_empty());
        assert!(!seeddesk_test_seal::hang_guard::passed(deadline));
        // The service's workers announce nothing to the test; poll again.
        thread::yield_now();
    }
    let mut bad = document(&fixture, "bad", 0, ":1.20");
    bad.body[2] = Value::UnixFd(99);
    assert!(service.handle_print(&bad, pid).error_name.is_some());
    assert!(service
        .handle_print(&prepare("unknown"), None)
        .error_name
        .is_some());
    assert_eq!(fixture.client().jobs().unwrap().len(), 1);
    service.disconnect();
}

#[test]
fn closing_a_print_request_drains_its_worker_without_submission_or_late_response() {
    const PRINT_WORKER_HANG_GUARD: Duration = Duration::from_secs(120);
    let fixture = fixture::Fixture::new();
    let policy = Policy::new();
    policy.held.update(|held| *held = true);
    let mut service = PortalService::new(policy.endpoint.clone());
    service.printing.client = Some(fixture.client());
    let call = document(&fixture, "closed", 0, ":1.20");
    let opened = service.handle_print(&call, Some(std::process::id()));
    let path = opened.body[0].as_str().unwrap().to_owned();
    let mut close = method("Close", vec![], ":1.21");
    close.interface = Some(REQUEST_INTERFACE.into());
    close.path = Some(path.clone());
    assert!(service.close_request(&close)[0].error_name.is_some());
    assert!(service.requests.contains_key(&path));
    close.sender = Some(":1.20".into());
    assert!(service.close_request(&close)[0].error_name.is_none());
    assert!(!service.requests.contains_key(&path));
    policy.held.update(|held| *held = false);
    let deadline = seeddesk_test_seal::hang_guard::deadline(PRINT_WORKER_HANG_GUARD);
    while service.active_workers.load(Ordering::Acquire) != 0 || service.cleanup.pending() != 0 {
        assert!(
            service.poll().is_empty(),
            "a closed print request emitted a late response"
        );
        assert!(
            !seeddesk_test_seal::hang_guard::passed(deadline),
            "the closed print worker did not retire"
        );
        thread::yield_now();
    }
    assert!(service.poll().is_empty());
    assert!(
        fixture.client().jobs().unwrap().is_empty(),
        "a closed print request submitted a job"
    );
    service.disconnect();
}

#[test]
fn preparation_normalizes_layout_hints_and_returns_zero_based_ranges_for_one_render() {
    let hints = parse_hints(
        &dictionary(vec![
            ("n-copies", Value::Str("3".into())),
            ("printer", Value::Str("Fixture".into())),
            ("orientation", Value::Str("portrait".into())),
            ("print-pages", Value::Str("ranges".into())),
            ("page-ranges", Value::Str("4-6,0-2,2-4,9".into())),
        ]),
        &dictionary(vec![
            ("Name", Value::Str("iso_a4_210x297mm".into())),
            ("Orientation", Value::Str("landscape".into())),
        ]),
    )
    .unwrap();
    assert!(hints.render.landscape);
    assert_eq!(hints.render.human_ranges(), "1-7,10");
    assert_eq!(hints.render.portal_ranges(), "0-6,9");
    assert_eq!(hints.options.media, "iso_a4_210x297mm");
    let printer = Printer {
        name: "Fixture".into(),
        ..Printer::default()
    };
    let returned = settings(&printer, &hints.options, &hints.render);
    assert_eq!(
        returned.entry("orientation").and_then(Value::as_str),
        Some("landscape")
    );
    assert_eq!(
        returned.entry("page-ranges").and_then(Value::as_str),
        Some("0-6,9")
    );
    assert_eq!(
        returned.entry("n-copies").and_then(Value::as_str),
        Some("1")
    );
    assert_eq!(
        returned.entry("number-up").and_then(Value::as_str),
        Some("1")
    );
    assert_eq!(returned.entry("scale").and_then(Value::as_str), Some("100"));
    assert_eq!(
        page_setup(&hints.options, &hints.render)
            .entry("Orientation")
            .and_then(Value::as_str),
        Some("landscape")
    );
    for range in ["", "2-1", "-1", "1,", "1--2", "bad", "2147483648"] {
        let value = dictionary(vec![
            ("print-pages", Value::Str("ranges".into())),
            ("page-ranges", Value::Str(range.into())),
        ]);
        assert!(parse_hints(&value, &empty_dictionary()).is_err(), "{range}");
    }
}

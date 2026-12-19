//! Controlled receipts run the production preparation/adoption path. Synthetic
//! authenticated facts here are inputs to generation policy, not evidence of
//! kernel or private-bus authentication; the broker suite owns those checks.
use super::super::portal_test_support::{
    auth_image, copy_native, exec_lease, fingerprinted_image, portal_note,
    prepared_receipt as make_receipt, proc_ref, publish_catalog, service_origin,
    write_desktop_entry,
};
use super::*;
use crate::notification_portal::{lifetime::Selection, wire::Request, Notification};
use seeddesk_core::clock::harness::HarnessClock;
use std::sync::mpsc::{Receiver, SyncSender};
use DesktopAction as Act;
use Outcome as Out;

const UUID: &str = "123456789abcdef0123456789abcdef0";

struct Fix {
    _clock_dir: tempfile::TempDir,
    clock: &'static HarnessClock,
    root: tempfile::TempDir,
    catalog: program::TestCatalog,
    state: DesktopState,
    incoming: Receiver<SourceJob>,
    answers: SyncSender<SourceAnswer>,
    previous: Option<Runtime>,
    previous_watches: Option<BTreeMap<u64, NotificationWatch>>,
}

impl Fix {
    fn new() -> Self {
        let clock_dir = tempfile::tempdir().unwrap();
        let clock = HarnessClock::install(clock_dir.path());
        let state = super::super::tests::desk_state();
        super::super::portal_notification_clicks::reset();
        let catalog = program::hold_test_catalog();
        let root = tempfile::tempdir().unwrap();
        let (reader, incoming, answers) = super::super::desktop_reader::DesktopReader::mailboxes();
        let previous_watches = LIVE_WATCHES.with(|w| std::mem::take(&mut *w.borrow_mut()));
        let previous = RUNTIME.with(|r| {
            std::mem::replace(
                &mut *r.borrow_mut(),
                Runtime {
                    reader: Some(reader),
                    ..Default::default()
                },
            )
        });
        let f = Self {
            _clock_dir: clock_dir,
            clock,
            root,
            catalog,
            state,
            incoming,
            answers,
            previous: Some(previous),
            previous_watches: Some(previous_watches),
        };
        for id in ["Org.Reader", "Org.Editor"] {
            write_desktop_entry(f.root.path(), id, id, "/usr/bin/true", "");
        }
        publish_catalog(&f.catalog, f.root.path());
        f
    }
    fn admission(&self, id: &str, serial: u64) -> Admission {
        let sel = program::cached_entry_source(id).unwrap();
        let prep = super::super::portal_notification_sources::prepare_installed_source(
            sel,
            installed_launchers(),
        )
        .unwrap();
        let sub = (200 + serial as u32, 100 + serial);
        let ctx = BTreeMap::from([("desktop_application".into(), id.into())]);
        let recipe = prep
            .current_source()
            .launch_recipe(DESKTOP_ENTRY_APPLICATION_ID)
            .cloned();
        let img = auth_image(
            prep.declaration().source_key.clone(),
            prep.native().revision().clone(),
            recipe,
            prep.native().image().device(),
            prep.native().image().inode(),
            sub,
        );
        Admission {
            source: DesktopServiceRequestSource::Application,
            application: DESKTOP_ENTRY_APPLICATION_ID.into(),
            instance: DesktopApplicationInstance::Launch { serial },
            origin: service_origin((100 + serial as u32, 10 + serial), Some(sub), None, ctx),
            relay: true,
            image: Some(img),
        }
    }
    fn route(adm: &Admission) -> RouteIdentity {
        let caller = adm.image.as_ref().map(|i| i.subject).unwrap_or_else(|| {
            let d = adm.origin.delegated.as_ref().unwrap();
            proc_ref(d.pid, d.start_ticks)
        });
        RouteIdentity {
            service_instance: UUID.into(),
            sender: ":1.2".into(),
            caller,
        }
    }
    fn add_note(&mut self, req: u64, adm: Admission, notification: Notification) -> Act {
        let body = Request::new(Operation::Add {
            route: Self::route(&adm),
            notification,
        })
        .encode()
        .unwrap();
        handle(&mut self.state, req, adm, &body, false)
    }
    fn add(&mut self, req: u64, adm: Admission, id: &str) -> Act {
        self.add_note(req, adm, portal_note(id, "Note", "normal", None))
    }
    fn remove(&mut self, req: u64, adm: Admission, id: &str, desc: bool) -> Act {
        let body = Request::new(Operation::Remove {
            route: Self::route(&adm),
            id: id.into(),
        })
        .encode()
        .unwrap();
        handle(&mut self.state, req, adm, &body, desc)
    }
    fn next_job(&mut self) -> SourceJob {
        let _ = poll(&mut self.state);
        self.incoming.try_recv().expect("one job")
    }
    fn run(&mut self) -> Act {
        let job = self.next_job();
        self.answers.send(read_source(job)).unwrap();
        poll(&mut self.state)
    }
    fn run_r(&mut self) -> Vec<(u64, Out)> {
        replies(self.run())
    }
    fn poll_r(&mut self) -> Vec<(u64, Out)> {
        replies(poll(&mut self.state))
    }
    fn reg_setup() -> (
        Self,
        super::super::tests::HeldCatalog,
        Admission,
        std::path::PathBuf,
    ) {
        let f = Self::new();
        let cat = super::super::tests::hold_catalog(vec![super::super::tests::catalog_app(
            "reader", 640, 480,
        )]);
        let (adm, path) = registered(&f);
        (f, cat, adm, path)
    }
    fn first_key(&self) -> notifications::NotificationKey {
        generation_state(&self.state).portal_notifications.records()[0]
            .key()
            .clone()
    }
    fn begin_click(&mut self) -> u64 {
        let key = self.first_key();
        let Act::RetainDesktopIntent { request } =
            super::super::invoke_notification(&mut self.state, &key, "default")
        else {
            panic!()
        };
        request
    }
    fn click_intent(&mut self, req: u64) -> Act {
        let id = seeddesk_core::desktop_protocol::DesktopIntentId::allocate();
        super::super::portal_notification_clicks::intent_ready(&mut self.state, req, Some(id))
    }
    fn click_and_run(&mut self) -> Act {
        let req = self.begin_click();
        self.click_intent(req);
        self.run()
    }
    fn preflight(&mut self, req: u64, adm: &Admission, payload: &[u8]) -> bool {
        let Act::AnswerDesktopServiceRequest { body, .. } =
            super::super::portal_notification_clicks::preflight(
                &mut self.state,
                req,
                adm,
                payload,
                false,
            )
        else {
            panic!()
        };
        seeddesk_core::application_activation::decode_reply(&body, false)
            .unwrap()
            .allowed
    }
}

impl Drop for Fix {
    fn drop(&mut self) {
        RUNTIME.with(|r| *r.borrow_mut() = self.previous.take().unwrap());
        LIVE_WATCHES.with(|w| *w.borrow_mut() = self.previous_watches.take().unwrap());
        super::super::portal_notification_clicks::reset();
    }
}

fn replies(action: Act) -> Vec<(u64, Out)> {
    match action {
        Act::AnswerDesktopServiceRequest { request, body } => {
            vec![(request, Reply::decode(&body, 0).unwrap().result)]
        }
        Act::Batch { actions } => actions.into_iter().flat_map(replies).collect(),
        Act::None | Act::ReleaseExecutable { .. } => Vec::new(),
        _ => panic!("unexpected ingress action"),
    }
}
fn registered(f: &Fix) -> (Admission, std::path::PathBuf) {
    let path = copy_native(f.root.path(), "registered-native");
    let spec = repository_program_spec(
        catalog_applications()
            .iter()
            .find(|e| e.id == "reader")
            .unwrap(),
    );
    let img = fingerprinted_image(&path, &spec, "catalog:reader".into(), (201, 101));
    let adm = Admission {
        source: DesktopServiceRequestSource::Application,
        application: "reader".into(),
        instance: DesktopApplicationInstance::Launch { serial: 1 },
        origin: service_origin((101, 11), Some((201, 101)), None, BTreeMap::new()),
        relay: true,
        image: Some(img),
    };
    (adm, path)
}
fn receipt_for(action: Act, path: &std::path::Path, serial: u64) -> PreparedExecutable {
    let Act::PrepareExecutable {
        request,
        application_id,
        expires_monotonic_micros,
    } = action
    else {
        panic!()
    };
    let mut rec = make_receipt(
        path,
        request,
        exec_lease('1', serial),
        &application_id,
        expires_monotonic_micros,
    );
    rec.reference.session = UUID.into();
    rec
}
fn released(action: &Act, reference: &seeddesk_core::desktop_protocol::ExecutableLeaseRef) -> bool {
    match action {
        Act::ReleaseExecutable { reference: actual } => actual == reference,
        Act::Batch { actions } => actions.iter().any(|a| released(a, reference)),
        _ => false,
    }
}
fn wrapped(action: &Act) -> Option<&Act> {
    match action {
        Act::WithDesktopIntent { operation, .. } => Some(operation),
        Act::Batch { actions } => actions.iter().find_map(wrapped),
        _ => None,
    }
}

#[test]
fn notification_ingress_admission_fencing_and_bounds() {
    let mut f = Fix::new();
    let reader = f.admission("Org.Reader", 1);
    for change in 0..5 {
        let mut bad = reader.clone();
        match change {
            0 => bad.relay = false,
            1 => bad.image = None,
            2 => bad.image.as_mut().unwrap().launch_recipe = None,
            3 => bad.origin.delegated.as_mut().unwrap().start_ticks += 1,
            _ => bad.source = DesktopServiceRequestSource::ActiveDesktop,
        }
        assert_eq!(
            replies(f.add(change + 1, bad, "id")),
            vec![(change + 1, Out::Denied)]
        );
    }
    assert_eq!(
        replies(f.remove(9, reader.clone(), "id", true)),
        vec![(9, Out::Denied)]
    );
    assert!(f.incoming.try_recv().is_err());

    // Closed, expired, and changed receipts drop without mutating; scoped add/replace/remove & MAX_PENDING hold.
    for case in 0..3 {
        let req = 10 + case as u64;
        f.add(req, reader.clone(), "drop");
        let j = f.next_job();
        match case {
            0 => {
                request_closed(&mut f.state, req);
                f.answers.send(read_source(j)).unwrap();
                assert!(f.poll_r().is_empty());
            }
            1 => {
                f.clock.advance(Duration::from_micros(INGRESS_MICROS));
                f.answers.send(read_source(j)).unwrap();
                assert_eq!(f.poll_r(), vec![(req, Out::Failed)]);
            }
            _ => {
                let ans = read_source(j);
                write_desktop_entry(f.root.path(), "Org.Reader", "Changed", "/usr/bin/true", "");
                publish_catalog(&f.catalog, f.root.path());
                f.answers.send(ans).unwrap();
                assert_eq!(f.poll_r(), vec![(req, Out::Denied)]);
            }
        }
    }
    assert!(generation_state(&f.state).notifications.items.is_empty());

    let reader = f.admission("Org.Reader", 1);
    assert_eq!(f.add(1, reader.clone(), "same/id"), Act::None);
    assert_eq!(f.run_r(), vec![(1, Out::Applied)]);
    let first = f.first_key();
    f.add(3, f.admission("Org.Reader", 3), "same/id");
    assert_eq!(f.run_r(), vec![(3, Out::Applied)]);
    assert_eq!(
        generation_state(&f.state)
            .portal_notifications
            .lookup(&first)
            .unwrap()
            .revision(),
        2
    );
    assert!(
        f.remove(4, reader.clone(), "same/id", false) == Act::None
            && f.run_r() == vec![(4, Out::Applied)]
    );

    for req in 20..20 + MAX_PENDING as u64 {
        assert_eq!(f.add(req, reader.clone(), "id"), Act::None);
    }
    assert_eq!(replies(f.add(99, reader, "extra")), vec![(99, Out::Failed)]);
}

#[test]
fn notification_watch_restore_and_registered_custody() {
    let mut f = Fix::new();
    let adm = f.admission("Org.Reader", 1);
    let mut helper = adm.clone();
    (helper.origin.delegated, helper.image, helper.relay) = (None, None, false);
    let call = Request::new(Operation::Watch {
        service_instance: UUID.into(),
    })
    .encode()
    .unwrap();
    assert_eq!(
        replies(handle(&mut f.state, 10, helper.clone(), &call, false)),
        vec![(10, Out::Denied)]
    );
    f.add(1, adm.clone(), "id");
    f.run();
    let mut foreign = helper.clone();
    foreign.origin.peer.start_ticks += 1;
    assert_eq!(
        replies(handle(&mut f.state, 11, foreign, &call, false)),
        vec![(11, Out::Denied)]
    );
    assert!(matches!(
        handle(&mut f.state, 12, helper, &call, false),
        Act::EstablishDesktopServiceSubscription { request: 12, .. }
    ));

    let mut restored: GenerationState =
        serde_json::from_value(f.state.generation_state.encode()).unwrap();
    let route = restored.portal_notifications.records()[0]
        .route()
        .unwrap()
        .clone();
    assert!(route_live(&restored, &route));
    drop(Lifetime);
    assert!(!route_live(&restored, &route));
    update_generation_state(&mut f.state, |g| std::mem::swap(g, &mut restored));
    assert_eq!(subscription_restored(&mut f.state, 99), Act::None);
    assert!(matches!(
        subscription_restored(&mut f.state, 12),
        Act::EstablishDesktopServiceSubscription { request: 12, .. }
    ));
    assert!(route_live(&generation_state(&f.state), &route));
    let key = f.first_key();
    request_closed(&mut f.state, 12);
    let gen = generation_state(&f.state);
    let ret = gen.portal_notifications.lookup(&key).unwrap();
    assert!(
        ret.route().is_none()
            && gen
                .portal_notifications
                .invoke(&key, ret.revision(), Selection::Default)
                .is_none()
    );

    drop(f);
    let mut f = Fix::new();
    let adm = f.admission("Org.Reader", 1);
    f.add(3, adm.clone(), "id");
    f.run();
    application_exited(&mut f.state, adm.instance);
    assert!(generation_state(&f.state).portal_notifications.records()[0]
        .route()
        .is_none());
    drop(f);

    // Registered custody releases lease on commit, serial mismatch, and request closure.
    let (mut f, _cat, adm, path) = Fix::reg_setup();
    let rec = receipt_for(f.add(1, adm.clone(), "id"), &path, 1);
    f.state.prepared_executables.push(rec.clone());
    let act = f.run();
    assert!(released(&act, &rec.reference) && replies(act) == vec![(1, Out::Applied)]);

    f.state.prepared_executables.clear();
    let rec = receipt_for(f.add(2, adm.clone(), "mismatch"), &path, 2);
    f.state.prepared_executables.push(rec);
    let j = f.next_job();
    f.answers.send(read_source(j)).unwrap();
    f.state.prepared_executables[0].reference.serial += 1;
    let act = poll(&mut f.state);
    assert!(
        released(&act, &f.state.prepared_executables[0].reference)
            && replies(act) == vec![(2, Out::Denied)]
    );
}

#[test]
fn notification_click_exec_registered_dbus_and_directed_preflight() {
    let mut f = Fix::new();
    f.add(1, f.admission("Org.Reader", 1), "id");
    f.run();
    let req = f.begin_click();
    assert!(poll(&mut f.state) == Act::None && f.click_intent(req) == Act::None);
    let mut act = f.run();
    super::super::register_application_launches(&mut f.state, &mut act);
    let Act::LaunchApplication {
        application_id,
        image_declaration,
        service_context,
        launch_context,
        ..
    } = wrapped(&act).unwrap()
    else {
        panic!()
    };
    assert!(
        application_id == DESKTOP_ENTRY_APPLICATION_ID
            && image_declaration.is_some()
            && *launch_context != 0
    );
    assert!(service_context.contains_key(super::super::portal_notification_clicks::CONTEXT_KEY));

    // Locked or invalidated clicks refuse launch.
    let r = f.begin_click();
    super::super::establish_lock_curtain(&mut f.state);
    assert_eq!(f.click_intent(r), Act::None);
    update_generation_state(&mut f.state, |g| g.lock = None);
    let r = f.begin_click();
    f.click_intent(r);
    let ans = read_source(f.next_job());
    program::invalidate_catalog();
    f.answers.send(ans).unwrap();
    assert!(wrapped(&poll(&mut f.state)).is_none());

    // Registered custody holds lease across dispatch until exact launch_ended.
    let (mut f, _cat, adm, path) = Fix::reg_setup();
    let prep = f.add(1, adm, "id");
    f.state
        .prepared_executables
        .push(receipt_for(prep, &path, 1));
    assert_eq!(f.run_r(), vec![(1, Out::Applied)]);
    let req = f.begin_click();
    let rec = receipt_for(f.click_intent(req), &path, 2);
    let lease = rec.reference.clone();
    f.state.prepared_executables.push(rec.clone());
    let mut act = f.run();
    assert!(!released(&act, &lease));
    super::super::register_application_launches(&mut f.state, &mut act);
    let Act::LaunchApplication {
        required_executable,
        launch_context,
        ..
    } = wrapped(&act).unwrap()
    else {
        panic!()
    };
    assert_eq!(required_executable.as_ref(), Some(&lease));
    let ctx = *launch_context;
    f.state
        .prepared_executables
        .iter_mut()
        .find(|c| c.request == rec.request)
        .unwrap()
        .result = seeddesk_core::desktop_protocol::PreparedExecutableState::Dispatched;
    use super::super::portal_notification_clicks as clicks;
    clicks::poll(&mut f.state);
    clicks::launch_ended(ctx + 1);
    assert!(!released(&poll(&mut f.state), &lease));
    f.state.prepared_executables.clear();
    clicks::poll(&mut f.state);
    f.state.prepared_executables.push(rec);
    clicks::launch_ended(ctx);
    assert!(released(&poll(&mut f.state), &lease));

    // DBus activation & directed-signal one-use preflight bind exact operation and live watch.
    drop(f);
    let mut f = Fix::new();
    write_desktop_entry(
        f.root.path(),
        "Org.Reader",
        "Reader",
        "/usr/bin/true",
        "DBusActivatable=true\n",
    );
    publish_catalog(&f.catalog, f.root.path());
    let mut adm = f.admission("Org.Reader", 1);
    f.add(1, adm.clone(), "id");
    f.run();
    let act = f.click_and_run();
    let Act::LaunchApplication {
        application_id,
        service_context,
        ..
    } = wrapped(&act).unwrap()
    else {
        panic!()
    };
    assert_eq!(application_id, DESKTOP_ENTRY_DBUS_PAYLOAD_APPLICATION_ID);
    (adm.application, adm.origin.service_context) =
        (application_id.clone(), service_context.clone());
    let SourceSnapshot::Installed(sel, specs) =
        SourceSnapshot::for_scope(&RetainedScope::Installed("Org.Reader".into())).unwrap()
    else {
        panic!()
    };
    let prep =
        super::super::portal_notification_sources::prepare_installed_source(*sel, specs).unwrap();
    adm.image.as_mut().unwrap().launch_recipe =
        prep.current_source().launch_recipe(application_id).cloned();
    let mut foreign = adm.clone();
    foreign.application = "unrelated".into();
    let req_bytes = seeddesk_core::application_activation::REQUEST;
    assert!(
        !f.preflight(7, &foreign, req_bytes)
            && f.preflight(8, &adm, req_bytes)
            && !f.preflight(9, &adm, req_bytes)
    );

    drop(f);
    let mut f = Fix::new();
    let adm = f.admission("Org.Reader", 1);
    f.add_note(
        1,
        adm.clone(),
        portal_note("id", "Title", "normal", Some("selected")),
    );
    f.run();
    assert!(wrapped(&f.click_and_run()).is_none());
    let mut watcher = adm.clone();
    watcher.origin.delegated = None;
    assert!(matches!(
        watch(&mut f.state, 44, &watcher, UUID.into()),
        Act::EstablishDesktopServiceSubscription { .. }
    ));
    let act = f.click_and_run();
    let Act::SendDesktopServiceEvent { request: 44, body } = wrapped(&act).unwrap() else {
        panic!()
    };
    let WatchFrame::Action { dispatch, .. } = WatchFrame::decode(body, 0).unwrap() else {
        panic!()
    };
    let query = seeddesk_core::application_activation::encode_operation_request(&dispatch).unwrap();
    let mut foreign = adm.clone();
    foreign.instance = DesktopApplicationInstance::Launch { serial: 2 };
    assert!(
        !f.preflight(51, &foreign, &query)
            && f.preflight(51, &adm, &query)
            && !f.preflight(51, &adm, &query)
    );
    request_closed(&mut f.state, 44);
    assert!(wrapped(&f.click_and_run()).is_none());

    // Disconnected reader channel fails a pending click cleanly via source_ready(..., None).
    let req = f.begin_click();
    let _ = f.click_intent(req);
    let (r, rx, _tx) = super::super::desktop_reader::DesktopReader::mailboxes();
    drop(rx);
    RUNTIME.with(|rt| rt.borrow_mut().reader = Some(r));
    assert!(wrapped(&poll(&mut f.state)).is_none());
}

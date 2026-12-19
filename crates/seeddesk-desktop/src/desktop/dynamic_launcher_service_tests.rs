//! Manual worker completions exercise the live generation controller. Broker
//! facts are injected here; this suite does not claim runtime bus attestation.
use super::super::portal_test_support::{
    copy_native, exec_lease, flat_actions, grant_launcher_approval, installed_launcher_facts,
    key_press_full, prepared_receipt, publish_catalog, publish_catalog_with, rect_center,
    registered_launcher_facts, sample_png, write_desktop_entry,
};
use super::*;
use crate::dynamic_launcher::{
    authority::{AuthenticatedCaller, Failure as AuthFail, InstallGrant},
    entry, invocation,
    store::StoreError,
};
use seeddesk_core::{
    clock::harness::HarnessClock,
    desktop_protocol::{ApplicationValue, DesktopIntentId, PreparedExecutable},
};
use std::sync::mpsc::{Receiver, SyncSender};
use wire::{BlobKind, Failure as WireFail};
use DesktopAction as Act;
use DesktopPointerButtonState as Btn;

const Q_PATH: &str = "/org/freedesktop/portal/desktop/request/1_2/launcher";
const OWNED_ID: &str = "Org.Reader.shortcut.desktop";
const ENTRY: &[u8] =
    b"[Desktop Entry]\nType=Application\nName=Unapproved\nExec=/usr/bin/true --window\n";

struct Fix {
    _clock_root: tempfile::TempDir,
    clock: &'static HarnessClock,
    root: tempfile::TempDir,
    data: tempfile::TempDir,
    catalog: program::TestCatalog,
    state: DesktopState,
    facts: RequestFacts,
    incoming: Receiver<SourceJob>,
    answers: SyncSender<SourceAnswer>,
    previous: Option<Runtime>,
    search: Vec<PathBuf>,
}

impl Fix {
    fn new() -> Self {
        let clock_root = tempfile::tempdir().unwrap();
        let clock_ref = HarnessClock::install(clock_root.path());
        let catalog = program::hold_test_catalog();
        let (root, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        fs::create_dir(data.path().join("applications")).unwrap();
        write_desktop_entry(
            root.path(),
            "Org.Reader",
            "Reader",
            "/usr/bin/true --window",
            "",
        );
        publish_catalog(&catalog, root.path());
        let search = program::cached_entry_source("Org.Reader")
            .unwrap()
            .executable_search()
            .to_vec();
        let (_, mut facts) = installed_launcher_facts("Org.Reader");
        facts.origin.bus_application_id = None;
        let mut rt = Runtime::new(None, clock().unwrap()).unwrap();
        rt.data_root = Some(data.path().into());
        rt.frontend = Some((
            "/usr/bin/true".into(),
            "/run/user/1/seeddesk/accepted-services".into(),
        ));
        let (reader, incoming, answers) = super::super::desktop_reader::DesktopReader::mailboxes();
        rt.reader = Some(reader);
        let previous = RUNTIME.with(|h| h.borrow_mut().replace(rt));
        Self {
            _clock_root: clock_root,
            clock: clock_ref,
            root,
            data,
            catalog,
            state: super::super::tests::desk_state(),
            facts,
            incoming,
            answers,
            previous,
            search,
        }
    }
    fn env(call: Call) -> Envelope {
        Envelope {
            service: wire::SERVICE.into(),
            version: wire::VERSION,
            bus_epoch: "fixture_epoch".into(),
            sender: ":1.2".into(),
            call,
        }
    }
    fn send(&mut self, req: u64, facts: RequestFacts, env: &Envelope, desc: bool) -> Act {
        handle(&mut self.state, req, facts, &env.encode().unwrap(), desc)
    }
    fn call(&mut self, req: u64, call: Call) -> Act {
        self.send(req, self.facts.clone(), &Self::env(call), false)
    }
    fn call_r(&mut self, req: u64, call: Call) -> Vec<(u64, Reply)> {
        replies(self.call(req, call))
    }
    fn fail(&mut self, req: u64, call: Call, why: WireFail) {
        assert_eq!(self.call_r(req, call), vec![refused(req, why)]);
    }
    fn drain(&mut self, store: &mut Option<worker::Worker>) {
        let _ = self.poll_r();
        while rt(|r| r.reading.is_some()) {
            let _ = self.complete(store);
        }
    }
    fn poll_r(&mut self) -> Vec<(u64, Reply)> {
        replies(poll(&mut self.state))
    }
    fn next_job(&mut self) -> SourceJob {
        let _ = poll(&mut self.state);
        self.incoming.try_recv().unwrap()
    }
    fn export(&self, id: &str) -> PathBuf {
        self.data.path().join("applications").join(id)
    }
    fn saved(&self) -> Snapshot {
        generation_state(&self.state)
            .dynamic_launcher_service
            .clone()
            .unwrap()
    }
    fn rescan(&self) {
        let dirs = [
            self.root.path().into(),
            self.data.path().join("applications"),
        ];
        publish_catalog_with(&self.catalog, &dirs, &self.search);
    }
    fn complete(&mut self, store: &mut Option<worker::Worker>) -> Act {
        let job = self.next_job();
        self.answers.send(read_source(job, store)).unwrap();
        poll(&mut self.state)
    }
    fn restart(&mut self) {
        let mut succ = Runtime::new(Some(self.saved()), clock().unwrap()).unwrap();
        succ.data_root = Some(self.data.path().into());
        let (reader, incoming, answers) = super::super::desktop_reader::DesktopReader::mailboxes();
        succ.reader = Some(reader);
        RUNTIME.with(|h| *h.borrow_mut() = Some(succ));
        (self.incoming, self.answers) = (incoming, answers);
    }
    fn store(&self) -> worker::Worker {
        let p = worker::Paths {
            data: self.data.path().into(),
            account_launcher: "/usr/bin/true".into(),
            publication: "/run/user/1/seeddesk/accepted-services".into(),
        };
        worker::Worker::open(p).unwrap()
    }
    fn watch(&mut self) {
        assert_eq!(self.call(10, Call::WatchOwner), Act::None);
        assert_eq!(
            replies(self.complete(&mut None)),
            vec![(10, Reply::OwnerWatching)]
        );
    }
    fn upload(&mut self, req: u64, kind: BlobKind, bytes: &[u8]) -> String {
        let r = self.call_r(
            req,
            Call::BeginUpload {
                kind,
                bytes: bytes.len() as u32,
            },
        );
        let Reply::UploadReady { transfer } = &r[0].1 else {
            panic!("{r:?}")
        };
        let t = transfer.clone();
        for (i, chunk) in bytes.chunks(wire::MAX_CHUNK_BYTES).enumerate() {
            let off = (i * wire::MAX_CHUNK_BYTES) as u32;
            let c = Call::Upload {
                transfer: t.clone(),
                offset: off,
                bytes: chunk.to_vec(),
            };
            assert!(matches!(
                self.call_r(req + 1, c)[0].1,
                Reply::Uploaded { .. }
            ));
        }
        t
    }
    fn install_call(&mut self, req: u64, tok: &str, id: &str, entry: &[u8]) -> Act {
        let t = self.upload(req + 200, BlobKind::DesktopEntry, entry);
        let c = Call::Install {
            token: tok.into(),
            desktop_file_id: id.into(),
            entry_transfer: t,
        };
        self.call(req, c)
    }
    fn approve(&mut self) -> (InstallGrant, worker::Worker) {
        let store = self.store();
        let rec = store
            .store()
            .stage_icon(&sample_png([47, 47, 47, 255]))
            .unwrap();
        let icon = store.restore_icon(&rec, &Cancellation::default()).unwrap();
        let now = clock().unwrap() / 1000;
        let grant = rt_mut(|r| {
            let c = r.live[&10].prepared.admitted.caller.clone();
            r.snapshot
                .watches
                .operation(now, &c, r.live[&10].prepared.admitted.helper)
                .unwrap();
            let g = grant_launcher_approval(
                &mut r.authority,
                now,
                &c,
                "Approved",
                icon.reference,
                false,
                300_000,
            );
            r.snapshot.icons.push(rec);
            r.dirty = true;
            r.persist(&mut self.state);
            g
        });
        (grant, store)
    }
    fn installed(&mut self) -> (InstallGrant, Option<worker::Worker>) {
        self.watch();
        let (grant, store) = self.approve();
        self.rescan();
        assert_eq!(
            self.install_call(60, grant.token.as_str(), OWNED_ID, ENTRY),
            Act::None
        );
        let mut store = Some(store);
        assert!(replies(self.complete(&mut store))
            .iter()
            .any(|(i, r)| *i == 60 && matches!(r, Reply::Installed { .. })));
        if rt(|r| r.reading == Some(JobKey::Source(0))) {
            let _ = self.complete(&mut store);
        }
        self.rescan();
        self.watch();
        (grant, store)
    }
    fn prep_call(path: &str, name: &str, tr: String) -> Call {
        Call::PrepareInstall {
            request_handle: path.into(),
            parent_window: String::new(),
            name: name.into(),
            icon_transfer: tr,
            launcher_type: 1,
            target: None,
            editable_name: true,
            editable_icon: true,
            modal: true,
        }
    }
    fn question(
        &mut self,
        req: u64,
        path: &str,
        store: &mut Option<worker::Worker>,
    ) -> ConsentView {
        (
            self.state.power.session_active,
            self.state.power.preparing,
            self.state.power.lock_required,
        ) = (true, false, false);
        let t = self.upload(req + 1000, BlobKind::Icon, &sample_png([47, 47, 47, 255]));
        assert_eq!(
            self.call(req, Self::prep_call(path, "Untrusted caption {open}", t)),
            Act::None
        );
        assert!(replies(self.complete(store)).is_empty());
        consent_views()
            .into_iter()
            .find(|v| v.prompt.request.presentation.name == "Untrusted caption {open}")
            .unwrap()
    }
    fn edge(&mut self, edge: Btn) {
        launcher_consent_pointer(&mut self.state, PRIMARY_POINTER_BUTTON, edge);
    }
    fn click(&mut self) {
        self.edge(Btn::Pressed);
        self.edge(Btn::Released);
    }
    fn finish_ring(&mut self) {
        let resp = DesktopResponse::Updated {
            state: self.state.clone(),
            action: Act::None,
            samples: Vec::new(),
        };
        let DesktopResponse::Updated { state, .. } = finish_ring_press(resp, &desktop_policy())
        else {
            unreachable!()
        };
        self.state = state;
    }
}

impl Drop for Fix {
    fn drop(&mut self) {
        RUNTIME.with(|h| {
            if let Some(rt) = h.borrow_mut().take() {
                for p in rt.pending {
                    p.cancellation.cancel();
                }
            }
            *h.borrow_mut() = self.previous.take();
        });
    }
}

fn rt<R>(f: impl FnOnce(&Runtime) -> R) -> R {
    RUNTIME.with(|h| f(h.borrow().as_ref().unwrap()))
}
fn rt_mut<R>(f: impl FnOnce(&mut Runtime) -> R) -> R {
    RUNTIME.with(|h| f(h.borrow_mut().as_mut().unwrap()))
}
fn consume(c: &AuthenticatedCaller, tok: &str) -> std::result::Result<(), AuthFail> {
    rt_mut(|r| r.authority.consume_install(clock().unwrap() / 1000, c, tok)).map(|_| ())
}
fn refused(req: u64, reason: WireFail) -> (u64, Reply) {
    (req, Reply::Refused { reason })
}
fn replies(action: Act) -> Vec<(u64, Reply)> {
    match action {
        Act::AnswerDesktopServiceRequest { request, body }
        | Act::EstablishDesktopServiceSubscription { request, body }
        | Act::SendDesktopServiceEvent { request, body } => {
            vec![(request, Reply::decode(&body).unwrap())]
        }
        Act::Batch { actions } => actions.into_iter().flat_map(replies).collect(),
        Act::None | Act::ReleaseExecutable { .. } => Vec::new(),
        other => panic!("unexpected action: {other:?}"),
    }
}
fn aim(state: &mut DesktopState, target: LauncherConsentTarget) {
    let r = launcher_consent_layout(state)
        .unwrap()
        .buttons
        .iter()
        .find(|b| b.target == target)
        .unwrap()
        .rectangle;
    state.pointer = rect_center(r);
}
fn broker_receipt(f: &mut Fix, action: Act, path: &Path) -> PreparedExecutable {
    let req = flat_actions(action)
        .into_iter()
        .find_map(|a| match a {
            Act::PrepareExecutable {
                request,
                application_id,
                expires_monotonic_micros,
            } => Some((request, application_id, expires_monotonic_micros)),
            _ => None,
        })
        .unwrap();
    let serial = f.state.prepared_executables.len() as u64 + 1;
    let rec = prepared_receipt(path, req.0, exec_lease('1', serial), &req.1, req.2);
    f.state.prepared_executables.push(rec.clone());
    rec
}

#[test]
fn launcher_ingress_auth_watch_fencing_and_bounds() {
    let mut f = Fix::new();
    let watch = Fix::env(Call::WatchOwner);
    for v in 0..5 {
        let mut facts = f.facts.clone();
        match v {
            0 => facts.relay = false,
            1 => facts.image = None,
            2 => facts.image.as_mut().unwrap().launch_recipe = None,
            3 => facts.origin.delegated.as_mut().unwrap().start_ticks += 1,
            _ => facts.source = DesktopServiceRequestSource::ActiveDesktop,
        }
        assert_eq!(
            replies(f.send(1, facts, &watch, false)),
            vec![refused(1, WireFail::NotAllowed)]
        );
    }
    assert_eq!(
        replies(f.send(2, f.facts.clone(), &watch, true)),
        vec![refused(2, WireFail::InvalidArgument)]
    );
    f.fail(3, Call::OwnerLost, WireFail::NotAllowed);
    assert_eq!(
        f.call_r(4, Call::Capabilities),
        vec![(
            4,
            Reply::Capabilities {
                supported_launcher_types: 1
            }
        )]
    );

    f.watch();
    request_closed(&mut f.state, 999);
    assert_eq!(rt(|r| r.live.len()), 1);
    request_closed(&mut f.state, 10);
    assert!(rt(|r| r.live.is_empty() && r.snapshot.routes.is_empty()));

    // Canceled or changed source drops late answers; snapshot validation holds.
    for cancel in [true, false] {
        f.call(10, Call::WatchOwner);
        let ans = read_source(f.next_job(), &mut None);
        if cancel {
            request_closed(&mut f.state, 10);
        } else {
            write_desktop_entry(
                f.root.path(),
                "Org.Reader",
                "Changed",
                "/usr/bin/true --window",
                "",
            );
            publish_catalog(&f.catalog, f.root.path());
        }
        f.answers.send(ans).unwrap();
        assert!(!f.poll_r().iter().any(|(_, r)| *r == Reply::OwnerWatching));
    }
    let mut gen = owned_generation_state(&f.state);
    let mut bad = rt(|r| r.snapshot.clone());
    bad.routes.push(Route {
        request: 400,
        facts: f.facts.clone(),
        envelope: Fix::env(Call::WatchOwner),
    });
    gen.dynamic_launcher_service = Some(bad);
    assert!(validate(&gen).is_err());
}

#[test]
fn launcher_reload_revalidation_and_warming() {
    let mut f = Fix::new();
    f.watch();
    let (grant, mut store) = {
        let (g, s) = f.approve();
        (g, Some(s))
    };
    let _ = f.question(30, Q_PATH, &mut store);
    f.restart();
    assert_eq!(
        consume(&grant.caller, grant.token.as_str()),
        Err(AuthFail::RevalidationRequired)
    );
    assert_eq!(subscription_restored(&mut f.state, 999), Act::None);
    assert_eq!(
        replies(subscription_restored(&mut f.state, 10)),
        vec![(10, Reply::OwnerRevalidating)]
    );
    assert_eq!(
        replies(f.complete(&mut store)),
        vec![(10, Reply::OwnerWatching)]
    );
    assert!(rt(|r| r.authority.install_grants()[0].deadline_ms
        == grant.deadline_ms
        && r.pictures.len() == 1));
    assert!(
        consume(&grant.caller, grant.token.as_str()).is_ok()
            && consume(&grant.caller, grant.token.as_str()) == Err(AuthFail::UnknownToken)
    );
    RUNTIME.with(|h| *h.borrow_mut() = None);
    request_closed(&mut f.state, 30);
    request_closed(&mut f.state, 10);
    assert!(f.saved().questions.is_empty() && f.saved().routes.is_empty());

    // Missing icon revokes on reload; warming catalog defers until publish or expires.
    drop(f);
    let mut f = Fix::new();
    f.watch();
    let (_, store) = f.approve();
    store.store().discard_icon(&f.saved().icons[0]).unwrap();
    f.restart();
    let _ = subscription_restored(&mut f.state, 10);
    let _ = f.complete(&mut Some(store));
    assert!(rt(|r| r.authority.install_grants().is_empty()));

    for publish in [true, false] {
        drop(f);
        f = Fix::new();
        f.watch();
        let (grant, store) = f.approve();
        f.restart();
        let warming = f.catalog.pending_refresh(f.root.path());
        assert_eq!(
            replies(subscription_restored(&mut f.state, 10)),
            vec![(10, Reply::OwnerRevalidating)]
        );
        if publish {
            f.fail(10, Call::WatchOwner, WireFail::NotAllowed);
            assert_eq!(f.call(11, Call::WatchOwner), Act::None);
            request_closed(&mut f.state, 11);
            f.clock.advance(Duration::from_millis(500));
            assert!(f.poll_r().is_empty() && rt(|r| r.deferred.len() == 1));
            warming.publish();
            assert!(!program::poll_catalog_prefetch());
            assert_eq!(
                replies(f.complete(&mut Some(store))),
                vec![(10, Reply::OwnerWatching)]
            );
            assert!(consume(&grant.caller, grant.token.as_str()).is_ok());
        } else {
            f.clock.advance(Duration::from_micros(SOURCE_MICROS));
            assert!(f.poll_r().contains(&refused(10, WireFail::SourceChanged)));
            drop(warming);
        }
    }
}

#[test]
fn launcher_consent_prepare_ui_cancel_and_expiry() {
    const TRANSLATIONS: &[(&str, &str)] = &[
        ("fr", include_str!("../dynamic_launcher_locale/fr.json")),
        ("es", include_str!("../dynamic_launcher_locale/es.json")),
        (
            "pt_BR",
            include_str!("../dynamic_launcher_locale/pt_BR.json"),
        ),
        ("it", include_str!("../dynamic_launcher_locale/it.json")),
        ("nl", include_str!("../dynamic_launcher_locale/nl.json")),
        ("pl", include_str!("../dynamic_launcher_locale/pl.json")),
        ("ru", include_str!("../dynamic_launcher_locale/ru.json")),
        ("uk", include_str!("../dynamic_launcher_locale/uk.json")),
        ("tr", include_str!("../dynamic_launcher_locale/tr.json")),
        (
            "zh_CN",
            include_str!("../dynamic_launcher_locale/zh_CN.json"),
        ),
        ("ko", include_str!("../dynamic_launcher_locale/ko.json")),
        ("ja", include_str!("../dynamic_launcher_locale/ja.json")),
    ];
    seeddesk_locale::messages::Catalog::new(
        "launcher-fixture",
        include_str!("../dynamic_launcher_locale/en.json"),
        include_str!("../dynamic_launcher_locale/de.json"),
    )
    .with_translations(TRANSLATIONS)
    .validate()
    .unwrap();

    // Protected route, settle guard, changed-name press & retire, closed inventory, local approval & single-use token.
    let mut f = Fix::new();
    f.watch();
    let mut store = Some(f.store());
    let view = f.question(30, Q_PATH, &mut store);
    let route = InteractionRoute::of(&f.state);
    assert_eq!(
        (route.keyboard(), route.scanout_plane()),
        (InteractionOwner::PortalConsent, ScenePlane::Exclusive)
    );
    assert!(route.local_only() && consent_settling(&f.state));
    refresh_scene(&mut f.state);
    assert_eq!(f.state.appearance.scene_plane, ScenePlane::Exclusive);
    assert_ne!(f.state.capture_scene_plane, ScenePlane::Exclusive);
    assert!(
        f.state
            .capture_scene
            .iter()
            .all(|element| element.rgba != portal_veil_rgba()),
        "launcher consent without a running share must stay out of capture_scene"
    );
    aim(&mut f.state, LauncherConsentTarget::Create);
    f.click();
    assert!(f.incoming.try_recv().is_err());
    let inv = shell_ui_inventory(&f.state);
    seeddesk_core::widget_inspection::validate_widget_inventory_payload(&inv).unwrap();
    assert!(inv.nodes_complete);
    let orig_h = f.state.outputs[0].height;
    f.state.outputs[0].height = 240;
    refresh_scene(&mut f.state);
    assert!(
        launcher_consent_layout(&f.state).is_some() && launcher_consent_layout(&f.state).is_some()
    );
    assert!(launcher_consent_scroll(&f.state, 1.0));
    assert!(shell_ui_inventory(&f.state).nodes_complete);
    assert!(launcher_consent_scroll(&f.state, -1.0));
    f.state.outputs[0].height = orig_h;
    refresh_scene(&mut f.state);
    f.clock.advance(BAR_SETTLE);
    f.edge(Btn::Pressed);
    update_launcher_name(|ed| {
        ed.select_all();
        ed.insert_str("Changed %u {name}");
    });
    f.edge(Btn::Released);
    assert_eq!(
        decide_consent(&mut f.state, &view, "Edited".into(), true, false),
        Act::None
    );
    assert!(f.incoming.try_recv().is_err());
    f.click();
    let res = replies(f.complete(&mut store));
    let [(30, Reply::Prepared { name, token })] = &res[..] else {
        panic!("{res:?}")
    };
    assert_eq!(name, "Changed %u {name}");
    assert!(
        consume(&view.prompt.caller, token).is_ok() && consume(&view.prompt.caller, token).is_err()
    );

    // Keyboard ring physical 1s hold + text composition limit + cancel during approval + reload/expiry cleanup.
    drop(f);
    let mut f = Fix::new();
    f.watch();
    let mut store = Some(f.store());
    let _ = f.question(
        31,
        "/org/freedesktop/portal/desktop/request/1_2/launcher2",
        &mut store,
    );
    let _ = settle_shell_text_input(&f.state);
    let t1 = shell_text_input_target(&f.state).unwrap();
    assert!(insert_shell_text(&mut f.state, t1, " Über").is_some());
    let t2 = shell_text_input_target(&f.state).unwrap();
    assert!(insert_shell_text(&mut f.state, t2, &"X".repeat(257)).is_none());
    refresh_scene(&mut f.state);
    assert!(consent_settling(&f.state));
    f.clock.advance(BAR_SETTLE);
    assert!(!consent_settling(&f.state));
    refresh_scene(&mut f.state);
    begin_shell_focus(&mut f.state);
    let stops = ring_stops(&f.state);
    let idx = stops
        .iter()
        .position(|n| n.control_id.as_deref() == Some("launcher.create"))
        .unwrap();
    assert!(grants_permission(&stops[idx]));
    let send_key = |f: &mut Fix, code, phys| {
        let _ = handle_shell_focus_key(&mut f.state, key_press_full(code, phys, false));
    };
    while generation_state(&f.state)
        .shell_focus
        .as_ref()
        .unwrap()
        .index
        != idx
    {
        send_key(&mut f, TAB_EVDEV_CODE, true);
    }
    send_key(&mut f, RETURN_EVDEV_CODE, false);
    f.clock.advance(Duration::from_secs(1));
    f.finish_ring();
    assert!(rt(|r| r.pending.is_empty()));
    let mut rel = key_press_full(RETURN_EVDEV_CODE, true, false);
    rel.state = ShortcutKeyState::Released;
    let _ = handle_shell_focus_key(&mut f.state, rel);
    send_key(&mut f, RETURN_EVDEV_CODE, true);
    f.clock.advance(Duration::from_millis(999));
    f.finish_ring();
    assert!(rt(|r| r.pending.is_empty()));
    f.clock.advance(Duration::from_millis(1));
    f.finish_ring();
    assert!(matches!(
        replies(f.complete(&mut store))[0].1,
        Reply::Prepared { .. }
    ));
    end_shell_focus(&mut f.state);

    // CancelRequest cancels both in-flight PrepareInstall and open prompt; prompt limit & watch close cancel pending.
    let qpath = |s: &str| format!("/org/freedesktop/portal/desktop/request/1_2/{s}");
    let (p_in, p_open) = (qpath("c_in"), qpath("c_open"));
    let t = f.upload(1040, BlobKind::Icon, &sample_png([47; 4]));
    assert_eq!(
        f.call(40, Fix::prep_call(&p_in, "Cancelable", t)),
        Act::None
    );
    let cr = f.call_r(
        41,
        Call::CancelRequest {
            request_handle: p_in,
        },
    );
    assert!(cr.contains(&refused(40, WireFail::Cancelled)) && cr.contains(&(41, Reply::Released)));

    let _ = f.question(42, &p_open, &mut store);
    let t0 = f.upload(1050, BlobKind::Icon, &sample_png([47; 4]));
    assert_eq!(f.call(50, Fix::prep_call(&qpath("l0"), "L", t0)), Act::None);
    f.fail(
        50,
        Call::GetIcon {
            desktop_file_id: OWNED_ID.into(),
        },
        WireFail::Limit,
    );
    let t1 = f.upload(1052, BlobKind::Icon, &sample_png([47; 4]));
    f.fail(
        52,
        Call::BeginUpload {
            kind: BlobKind::Icon,
            bytes: 8,
        },
        WireFail::Limit,
    );
    f.fail(51, Fix::prep_call(&qpath("l1"), "L", t1), WireFail::Limit);
    let cr2 = f.call_r(
        43,
        Call::CancelRequest {
            request_handle: p_open,
        },
    );
    assert!(
        cr2.contains(&refused(42, WireFail::Cancelled)) && cr2.contains(&(43, Reply::Released))
    );
    request_closed(&mut f.state, 10);
    assert!(rt(|r| r.pending.is_empty()));
    f.drain(&mut store);

    // Closing prompt request directly cancels open prompt; consent expiry discards only its staged icon.
    f.watch();
    let _ = f.question(45, &qpath("direct_close"), &mut store);
    request_closed(&mut f.state, 45);
    f.drain(&mut store);
    f.watch();
    let _ = f.question(32, &qpath("launcher3"), &mut store);
    let rec = rt(|r| r.snapshot.icons.last().unwrap().clone());
    let keep = store
        .as_ref()
        .unwrap()
        .store()
        .stage_icon(&sample_png([91; 4]))
        .unwrap();
    f.clock.advance(Duration::from_millis(CONSENT_MILLIS));
    assert!(f.poll_r().contains(&refused(32, WireFail::Cancelled)));
    f.drain(&mut store);
    let st = store.as_ref().unwrap().store();
    assert!(matches!(st.read_icon(&rec), Err(StoreError::NotFound)) && st.read_icon(&keep).is_ok());
}

#[test]
fn launcher_install_timeout_owned_ops_and_icons() {
    let mut f = Fix::new();
    let (grant, mut store) = f.installed();
    assert_eq!(
        program::cached_entry_launch(OWNED_ID).unwrap().name,
        "Approved"
    );
    assert_eq!(
        replies(f.install_call(61, grant.token.as_str(), OWNED_ID, ENTRY)),
        vec![refused(61, WireFail::NotFound)]
    );

    let icon_call = |id: &str| Call::GetIcon {
        desktop_file_id: id.into(),
    };
    f.call(
        69,
        Call::GetDesktopEntry {
            desktop_file_id: OWNED_ID.into(),
        },
    );
    assert!(replies(f.complete(&mut store)).is_empty());
    let Reply::DesktopEntry {
        transfer: de_tr, ..
    } = &replies(f.complete(&mut store))[0].1
    else {
        panic!()
    };
    f.fail(
        68,
        Call::ReadBlob {
            transfer: de_tr.clone(),
            offset: u32::MAX,
        },
        WireFail::InvalidArgument,
    );
    for (req, tr) in [
        (67, de_tr.as_str()),
        (66, "00000000-0000-0000-0000-0000000000ff"),
    ] {
        assert_eq!(
            f.call_r(
                req,
                Call::ReleaseBlob {
                    transfer: tr.into()
                }
            )[0]
            .1,
            Reply::Released
        );
    }
    let Reply::UploadReady { transfer: ab_tr } = &f.call_r(
        65,
        Call::BeginUpload {
            kind: BlobKind::Icon,
            bytes: 16,
        },
    )[0]
    .1
    else {
        panic!()
    };
    for req in [64, 63] {
        assert_eq!(
            f.call_r(
                req,
                Call::AbortUpload {
                    transfer: ab_tr.clone()
                }
            )[0]
            .1,
            Reply::Released
        );
    }
    let mut unwatched = f.facts.clone();
    unwatched.origin.delegated.as_mut().unwrap().pid += 99;
    let rel_env = Fix::env(Call::ReleaseBlob {
        transfer: ab_tr.clone(),
    });
    assert_eq!(
        replies(f.send(62, unwatched, &rel_env, false)),
        vec![refused(62, WireFail::NotAllowed)]
    );
    f.call(77, icon_call("Org.Reader.missing.desktop"));
    assert!(replies(f.complete(&mut store)).contains(&refused(77, WireFail::NotFound)));

    f.call(70, icon_call(OWNED_ID));
    assert!(replies(f.complete(&mut store)).is_empty());
    let Reply::Icon {
        transfer,
        bytes,
        size: 2,
        ..
    } = &replies(f.complete(&mut store))[0].1
    else {
        panic!()
    };
    assert!(matches!(
        &f.call_r(72, Call::ReadBlob { transfer: transfer.clone(), offset: 0 })[0].1,
        Reply::Blob { bytes: b, done: true, .. } if b.len() == *bytes as usize
    ));

    let app = program::cached_entry_launch(OWNED_ID).unwrap();
    let mark = WindowMark::Owned {
        desktop_id: Rc::from(app.desktop_id.as_str()),
        icon: Rc::from(app.icon.as_str()),
    };
    assert!(mark_picture(&mark, 24).is_none());
    reset_menu_session();
    update_menu_query(|ed| ed.insert_str("Approved"));
    update_generation_state(&mut f.state, |g| g.menu_output = Some(0));
    let job = f.next_job();
    assert!(matches!(job.request, JobKey::Icon(_)));
    f.answers.send(read_source(job, &mut store)).unwrap();
    let _ = poll(&mut f.state);
    let pic = mark_picture(&mark, 24).unwrap();
    assert!(!pic.runs.is_empty() && Rc::ptr_eq(&pic, &mark_picture(&mark, 24).unwrap()));
    reset_menu_session();

    // Uninstall refuses foreign overwrite and removes intact export without touching app data.
    let uninst = || Call::Uninstall {
        desktop_file_id: OWNED_ID.into(),
    };
    let backup = f.root.path().join("owned.bak");
    fs::rename(f.export(OWNED_ID), &backup).unwrap();
    seeddesk_atomic_file::write(f.export(OWNED_ID), b"foreign").unwrap();
    f.call(74, uninst());
    assert!(replies(f.complete(&mut store)).contains(&refused(74, WireFail::Conflict)));
    fs::rename(&backup, f.export(OWNED_ID)).unwrap();

    let app_data = f.data.path().join("app-data");
    seeddesk_atomic_file::write(&app_data, b"keep").unwrap();
    f.call(75, uninst());
    assert!(replies(f.complete(&mut store))
        .iter()
        .any(|(i, r)| *i == 75 && matches!(r, Reply::Uninstalled { .. })));
    assert!(fs::read(app_data).unwrap() == b"keep" && !f.export(OWNED_ID).exists());
    drop(f);

    // Stale icon completion is ignored; tampered icon is discarded; source change before dispatch fails closed.
    {
        let mut f = Fix::new();
        let (_, mut store) = f.installed();
        let app = program::cached_entry_launch(OWNED_ID).unwrap();
        let dispatch = |f: &mut Fix| {
            rt_mut(|r| r.dispatch_icon(&mut f.state, std::slice::from_ref(&app), clock().unwrap()));
            f.incoming.try_recv().unwrap()
        };
        let stale_job = dispatch(&mut f);
        f.rescan();
        f.answers.send(read_source(stale_job, &mut store)).unwrap();
        let _ = poll(&mut f.state);

        let job = dispatch(&mut f);
        seeddesk_atomic_file::write(&app.icon, b"tampered").unwrap();
        f.answers.send(read_source(job, &mut store)).unwrap();
        let _ = poll(&mut f.state);
        assert!(owned_icon_picture(&app.desktop_id, &app.icon, 24).is_none());
        f.call(76, icon_call(OWNED_ID));
        write_desktop_entry(
            f.root.path(),
            "Org.Reader",
            "Changed",
            "/usr/bin/true --window",
            "",
        );
        f.rescan();
        assert!(f.poll_r().contains(&refused(76, WireFail::SourceChanged)));
    }

    // Non-mutating timeout reports SourceChanged; dispatched install timeout reports Unconfirmed.
    let mut f = Fix::new();
    f.call(11, Call::WatchOwner);
    f.fail(11, Call::WatchOwner, WireFail::NotAllowed);
    let wjob = f.next_job();
    f.clock.advance(Duration::from_micros(SOURCE_MICROS));
    assert!(f.poll_r().contains(&refused(11, WireFail::SourceChanged)));
    f.answers.send(read_source(wjob, &mut None)).unwrap();
    let _ = poll(&mut f.state);
    f.watch();
    let (grant, store) = f.approve();
    f.rescan();
    f.install_call(60, grant.token.as_str(), OWNED_ID, ENTRY);
    let job = f.next_job();
    let mut store = Some(store);
    f.clock.advance(Duration::from_micros(SOURCE_MICROS));
    assert!(f.poll_r().contains(&refused(60, WireFail::Unconfirmed)));
    f.answers.send(read_source(job, &mut store)).unwrap();
    let _ = poll(&mut f.state);
    assert!(!f.export(OWNED_ID).exists());
}

#[test]
fn launcher_public_ordinary_and_registered_activation() {
    let has_launch = |acts: &[Act], req: u64, tok: Option<&str>| {
        acts.iter().any(|a| match a {
            Act::LaunchApplication {
                activation_source: LaunchActivationSource::DesktopServiceRequest { request },
                ..
            } => tok.is_none() && *request == req,
            Act::LaunchApplication {
                activation_source:
                    LaunchActivationSource::DesktopServiceRequestWithToken { request, token },
                ..
            } => tok == Some(token.as_str()) && *request == req,
            _ => false,
        })
    };
    let mut f = Fix::new();
    let app = program::cached_entry_launch(OWNED_ID);
    assert!(app.is_none());
    write_desktop_entry(
        f.root.path(),
        "Org.Reader.shadow",
        "Shadow",
        "/usr/bin/true",
        "",
    );
    let (grant, mut store) = f.installed();
    let launch_req = |f: &mut Fix, req, id: &str, tok: Option<&str>| {
        let c = Call::Launch {
            desktop_file_id: id.into(),
            activation_token: tok.map(str::to_owned),
        };
        f.call(req, c)
    };
    launch_req(&mut f, 70, OWNED_ID, Some("bearer"));
    assert!(has_launch(
        &flat_actions(f.complete(&mut store)),
        70,
        Some("bearer")
    ));
    f.watch();
    assert_eq!(
        replies(launch_req(&mut f, 71, "Org.Reader.shadow.desktop", None)),
        vec![refused(71, WireFail::SourceChanged)]
    );
    launch_req(&mut f, 72, OWNED_ID, None);
    assert!(has_launch(&flat_actions(f.complete(&mut store)), 72, None));
    f.watch();
    launch_req(&mut f, 73, OWNED_ID, None);
    let ljob = f.next_job();
    f.rescan();
    f.answers.send(read_source(ljob, &mut store)).unwrap();
    assert!(f.poll_r().contains(&refused(73, WireFail::SourceChanged)));

    // Ordinary menu launch retains/cancels desktop intent; frontend launches without owner & handles cancel/expiry.
    let app = program::cached_entry_launch(OWNED_ID).unwrap();
    f.state.power.session_active = true;
    let out = shell_outputs(&f.state)[0];
    let retain_menu = |s: &mut DesktopState| match launch_desktop_entry(s, &app, out) {
        Act::RetainDesktopIntent { request } => request,
        other => panic!("{other:?}"),
    };
    let req = retain_menu(&mut f.state);
    let intent = DesktopIntentId::allocate();
    assert_eq!(
        intent_ready(&mut f.state, req, Some(intent)),
        Some(Act::None)
    );
    assert!(flat_actions(f.complete(&mut store)).is_empty());
    let acts = flat_actions(f.complete(&mut store));
    assert!(
        matches!(acts.as_slice(), [Act::WithDesktopIntent { intent: h, operation }] if *h == intent && matches!(operation.as_ref(), Act::LaunchApplication { .. }))
    );
    let stale_req = retain_menu(&mut f.state);
    assert_eq!(
        intent_ready(&mut f.state, stale_req, Some(DesktopIntentId::allocate())),
        Some(Act::None)
    );
    assert!(flat_actions(f.complete(&mut store)).is_empty());
    let mjob = f.next_job();
    f.rescan();
    f.answers.send(read_source(mjob, &mut store)).unwrap();
    assert!(flat_actions(poll(&mut f.state)).is_empty());
    let cancel_req = retain_menu(&mut f.state);
    assert_eq!(
        intent_ready(&mut f.state, cancel_req, None),
        Some(Act::None)
    );

    let sel = invocation::Selector::for_caller(&grant.caller, OWNED_ID).unwrap();
    let enc_req = |tok: Option<&str>| {
        invocation::Request::new(sel.clone(), tok.map(str::to_owned))
            .unwrap()
            .encode()
            .unwrap()
    };
    let body_no_tok = enc_req(None);
    assert_eq!(frontend(&mut f.state, 79, &body_no_tok, false), Act::None);
    assert!(
        flat_actions(f.complete(&mut store)).is_empty()
            && has_launch(&flat_actions(f.complete(&mut store)), 79, None)
    );
    assert_eq!(frontend(&mut f.state, 81, &body_no_tok, false), Act::None);
    request_closed(&mut f.state, 81);
    assert_eq!(frontend(&mut f.state, 82, &body_no_tok, false), Act::None);
    f.clock.advance(Duration::from_micros(SOURCE_MICROS));
    assert!(flat_actions(poll(&mut f.state))
        .iter()
        .any(|a| matches!(a, Act::AnswerDesktopServiceRequest { request: 82, .. })));
    let body = enc_req(Some("bearer"));
    assert_eq!(frontend(&mut f.state, 80, &body, false), Act::None);
    request_closed(&mut f.state, 10);
    assert!(
        flat_actions(f.complete(&mut store)).is_empty()
            && has_launch(&flat_actions(f.complete(&mut store)), 80, Some("bearer"))
    );

    // Registered watch + install + activation keeps full registry recipe & exact lease custody.
    drop(f);
    const REG_ID: &str = "reader.launcher.desktop";
    let app = super::super::tests::catalog_app("reader", 640, 480);
    let _apps = super::super::tests::hold_catalog(vec![app.clone()]);
    let mut f = Fix::new();
    let native = copy_native(f.root.path(), "native");
    let (spec, mut facts) = registered_launcher_facts(&app, &native);
    facts.origin.bus_application_id = None;
    f.facts = facts;
    let act = f.call(10, Call::WatchOwner);
    broker_receipt(&mut f, act, &native);
    assert!(replies(f.complete(&mut None)).contains(&(10, Reply::OwnerWatching)));
    let (grant, worker) = f.approve();
    f.rescan();
    let argv: Vec<_> = std::iter::once(native.to_str().unwrap().to_owned())
        .chain(spec.arguments.iter().filter_map(|a| match a {
            ApplicationValue::Literal { text } => Some(text.clone()),
            _ => None,
        }))
        .collect();
    let raw = entry::parse(b"[Desktop Entry]\nType=Application\nName=X\nExec=/usr/bin/true\n")
        .unwrap()
        .with_literal_command(&argv)
        .unwrap()
        .render("X", Path::new("/x.png"))
        .unwrap();
    let act = f.install_call(60, grant.token.as_str(), REG_ID, raw.as_bytes());
    broker_receipt(&mut f, act, &native);
    let mut store = Some(worker);
    assert!(replies(f.complete(&mut store))
        .iter()
        .any(|(i, r)| *i == 60 && matches!(r, Reply::Installed { .. })));
    if rt(|r| r.reading == Some(JobKey::Source(0))) {
        let _ = f.complete(&mut store);
    }
    f.rescan();
    let sel = invocation::Selector::for_caller(&grant.caller, REG_ID).unwrap();
    let input = invocation::Request::new(sel, Some("reg-bearer".into()))
        .unwrap()
        .encode()
        .unwrap();
    frontend(&mut f.state, 71, &input, false);
    let prep_act = f.complete(&mut store);
    let rec = broker_receipt(&mut f, prep_act, &native);
    let acts = flat_actions(f.complete(&mut store));
    let Some(Act::LaunchApplication {
        application_id,
        required_executable,
        parameters,
        ..
    }) = acts
        .iter()
        .find(|a| matches!(a, Act::LaunchApplication { .. }))
    else {
        unreachable!()
    };
    assert_eq!(
        (application_id.as_str(), required_executable.as_ref()),
        ("reader", Some(&rec.reference))
    );
    assert!(validate_launch_parameters(&spec, parameters).is_ok());
    assert!(!acts
        .iter()
        .any(|a| matches!(a, Act::ReleaseExecutable { reference } if *reference == rec.reference)));
}

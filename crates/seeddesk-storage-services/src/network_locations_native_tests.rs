//! The real dispatcher and custody boundary, driven synchronously by an owned
//! common-service double. No clock, thread schedule or network participates.
use super::*;
use std::collections::VecDeque;

#[derive(Clone)]
enum Mode {
    Ready,
    Challenge,
    Failed(gv::Failure),
}
struct Backend {
    snapshot: gv::Snapshot,
    attempts: BTreeMap<gv::Handle, (gv::Request, gv::MountHandle)>,
    mode: Mode,
    lost_mount_replies: usize,
    lost_unmount_replies: usize,
    unavailable: bool,
    busy: bool,
    serial: u64,
}
struct Fake {
    path: PathBuf,
    backend: Mutex<Backend>,
    calls: Mutex<Vec<gv::Request>>,
    workers: Mutex<VecDeque<Box<dyn FnOnce() + Send>>>,
}
impl Fake {
    fn new(root: &Path) -> Arc<Self> {
        Arc::new(Self {
            path: root.join("runtime/custody.json"),
            calls: Mutex::new(Vec::new()),
            workers: Mutex::new(VecDeque::new()),
            backend: Mutex::new(Backend {
                snapshot: gv::Snapshot {
                    service: "a".repeat(32),
                    revision: 1,
                    readiness: gv::Readiness::Ready,
                    bridge: Some(gv::Bridge {
                        identity: 78,
                        actual_root: "/run/seeddesk-filesystems/1000/common".into(),
                        read_only: false,
                        owner: None,
                    }),
                    devices: vec![],
                    discovery: gv::Completeness::Complete,
                    mounts: vec![],
                    imports: vec![],
                },
                attempts: BTreeMap::new(),
                mode: Mode::Ready,
                lost_mount_replies: 0,
                lost_unmount_replies: 0,
                unavailable: false,
                busy: false,
                serial: 0,
            }),
        })
    }
    fn run(&self) {
        assert_eq!(self.workers.lock().unwrap().len(), 1);
        let work = self.workers.lock().unwrap().pop_front().unwrap();
        work();
        assert!(self.workers.lock().unwrap().is_empty());
    }
    fn count_mounts(&self) -> usize {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|r| matches!(r, gv::Request::MountUri { .. }))
            .count()
    }
}
impl Host for Fake {
    fn native_custody_path(&self) -> Option<PathBuf> {
        Some(self.path.clone())
    }
    fn spawn(&self, work: Box<dyn FnOnce() + Send>) {
        self.workers.lock().unwrap().push_back(work);
    }
    fn native_call(&self, request: &gv::Request) -> std::result::Result<gv::Reply, gv::Failure> {
        self.calls.lock().unwrap().push(request.clone());
        let mut b = self.backend.lock().unwrap();
        if b.unavailable {
            return Err(unreachable());
        }
        let mut result = gv::Reply {
            snapshot: b.snapshot.clone(),
            failure: None,
            mount: None,
            enumeration: None,
            import: None,
        };
        match request {
            gv::Request::Snapshot => {}
            gv::Request::MountUri {
                service,
                attempt,
                transport,
                uri,
                title,
                interactive,
            } => {
                // Custody must precede any potentially successful admission.
                let journal = fs::read_to_string(&self.path).unwrap();
                assert!(journal.contains(&attempt.id));
                assert!(journal.contains(uri));
                if service != &b.snapshot.service {
                    result.failure = Some(failure(gv::FailureKind::Stale));
                } else if let Some((original, handle)) = b.attempts.get(attempt) {
                    assert_eq!(
                        serde_json::to_value(original).unwrap(),
                        serde_json::to_value(request).unwrap()
                    );
                    if b.snapshot.mounts.iter().any(|m| &m.handle == handle) {
                        result.mount = Some(handle.clone());
                    } else {
                        result.failure = Some(failure(gv::FailureKind::Stale));
                    }
                } else {
                    let handle = gv::Handle {
                        service: service.clone(),
                        id: format!("{:032x}", b.attempts.len() + 1),
                        epoch: b.attempts.len() as u64 + 9,
                    };
                    b.serial += 1;
                    let serial = b.serial;
                    let challenge = matches!(b.mode, Mode::Challenge) && *interactive;
                    let readiness = match &b.mode {
                        Mode::Failed(f) => gv::Readiness::Failed { failure: f.clone() },
                        Mode::Challenge if !interactive => gv::Readiness::Failed {
                            failure: failure(gv::FailureKind::Permission),
                        },
                        _ if challenge => gv::Readiness::Starting,
                        _ => gv::Readiness::Ready,
                    };
                    let actual_root = matches!(readiness, gv::Readiness::Ready).then(|| {
                        b.snapshot
                            .bridge
                            .as_ref()
                            .unwrap()
                            .actual_root
                            .join("selected/root")
                    });
                    b.snapshot.mounts.push(gv::Mount {
                        handle: handle.clone(),
                        device: None,
                        title: title.clone(),
                        transport: *transport,
                        readiness,
                        actual_root,
                        challenge: challenge.then(|| gv::AuthChallenge {
                            serial,
                            message: "reflected private-password and private-user".into(),
                            default_username: "private-user".into(),
                            default_domain: "private-domain".into(),
                            need_username: true,
                            need_domain: true,
                            need_password: true,
                            anonymous_supported: true,
                        }),
                        capabilities: gv::Capabilities {
                            native_list: true,
                            native_pull: true,
                            stream_read: Some(true),
                            read_only_projection: true,
                        },
                    });
                    b.attempts
                        .insert(attempt.clone(), (request.clone(), handle.clone()));
                    result.mount = Some(handle);
                }
                if b.lost_mount_replies > 0 {
                    b.lost_mount_replies -= 1;
                    return Err(unreachable());
                }
            }
            gv::Request::Answer {
                mount,
                serial,
                answer,
            } => {
                let base = b.snapshot.bridge.as_ref().unwrap().actual_root.clone();
                let m = b
                    .snapshot
                    .mounts
                    .iter_mut()
                    .find(|m| &m.handle == mount)
                    .unwrap();
                assert_eq!(m.challenge.as_ref().unwrap().serial, *serial);
                m.challenge = None;
                if matches!(answer, gv::AuthAnswer::Cancel) {
                    m.readiness = gv::Readiness::Failed {
                        failure: failure(gv::FailureKind::Cancelled),
                    };
                } else {
                    m.readiness = gv::Readiness::Ready;
                    m.actual_root = Some(base.join("selected/root"));
                }
            }
            gv::Request::Unmount { mount } => {
                if b.busy {
                    result.failure = Some(failure(gv::FailureKind::Busy));
                } else {
                    b.snapshot.mounts.retain(|m| &m.handle != mount);
                }
                if b.lost_unmount_replies > 0 {
                    b.lost_unmount_replies -= 1;
                    return Err(unreachable());
                }
            }
            _ => panic!("network policy requested a non-policy operation"),
        }
        b.snapshot.revision += 1;
        result.snapshot = b.snapshot.clone();
        Ok(result)
    }
}
fn location(c: char, server: &str) -> Location {
    Location {
        id: c.to_string().repeat(32),
        name: "Test share".into(),
        server: server.into(),
        folder: String::new(),
        read_only: false,
        on_session_start: true,
    }
}
fn service(root: &Path, host: Arc<Fake>, locations: Vec<Location>) -> Shared {
    Arc::new(Mutex::new(Service {
        host,
        incarnation: uuid::Uuid::new_v4(),
        next_attempt: 0,
        changed: Arc::new(Condvar::new()),
        locations: locations
            .into_iter()
            .map(|l| (l.id.clone(), entry(l, 1000)))
            .collect(),
        next_question: 0,
        home: root.into(),
        native_worker: false,
        native_refresh: false,
        native_owner: None,
        native_revision: 0,
        native_retired: Vec::new(),
        native_custody: None,
    }))
}
#[track_caller]
fn setup(server: &str) -> (tempfile::TempDir, Arc<Fake>, Shared, Location) {
    let root = tempfile::tempdir().unwrap();
    let host = Fake::new(root.path());
    let l = location('b', server);
    let s = service(root.path(), Arc::clone(&host), vec![l.clone()]);
    (root, host, s, l)
}
#[track_caller]
fn connect_and_run(s: &Shared, host: &Fake, id: &str, interactive: bool) {
    super::super::connect(s, id, interactive).unwrap();
    host.run();
}
#[track_caller]
fn disconnect_and_run(s: &Shared, host: &Fake, id: &str) {
    super::super::disconnect(s, id).unwrap();
    host.run();
}
#[track_caller]
fn restart_service(root: &Path, host: &Arc<Fake>, l: &Location) -> Shared {
    let restarted = service(root, Arc::clone(host), vec![l.clone()]);
    restore(&mut restarted.lock().unwrap()).unwrap();
    kick(&restarted, true);
    host.run();
    restarted
}
#[track_caller]
fn view(s: &Shared, id: &str) -> Connection {
    snapshot(s)
        .connections
        .into_iter()
        .find(|c| c.location.id == id)
        .unwrap()
}
#[track_caller]
fn challenge(s: &Shared, id: &str) -> (gv::Handle, gv::MountHandle, u64) {
    let v = view(s, id).native.unwrap();
    let m = v.mount.unwrap();
    (v.attempt, m.handle, m.challenge.unwrap().serial)
}
#[test]
fn unchanged_recovery_state_keeps_its_journal_and_release_publishes_new_custody() {
    use std::os::unix::fs::MetadataExt;
    let (_root, host, shared, saved) = setup("smb://server/share");
    connect_and_run(&shared, &host, &saved.id, true);
    // Retain the old inode so replacement cannot recycle its identity.
    let previous = fs::File::open(&host.path).unwrap();
    let identity = |metadata: fs::Metadata| (metadata.dev(), metadata.ino());
    let original = identity(previous.metadata().unwrap());
    persist_custody(&mut shared.lock().unwrap()).unwrap();
    assert_eq!(identity(fs::metadata(&host.path).unwrap()), original);

    disconnect(&shared, &saved.id).unwrap();
    assert_ne!(identity(fs::metadata(&host.path).unwrap()), original);
    let records: Vec<Custody> = serde_json::from_slice(&fs::read(&host.path).unwrap()).unwrap();
    assert!(records[0].release);
    host.run();
    let records: Vec<Custody> = serde_json::from_slice(&fs::read(&host.path).unwrap()).unwrap();
    assert!(records.is_empty());
}

#[test]
fn startup_is_silent_and_https_uses_only_davs() {
    let (_root, host, s, l) = setup("https://host.test:8443/dav/root");
    host.backend.lock().unwrap().mode = Mode::Challenge;
    super::super::connect(&s, &l.id, false).unwrap();
    assert_eq!(
        host.count_mounts(),
        0,
        "request admission never waits for the owner"
    );
    host.run();
    let v = view(&s, &l.id);
    assert_eq!(v.state, State::NeedsAuthentication);
    assert!(v.question.is_none());
    assert!(v.native.unwrap().mount.unwrap().challenge.is_none());
    assert!(host.calls.lock().unwrap().iter().any(|r|matches!(r,gv::Request::MountUri {interactive:false,transport:gv::Transport::Davs,uri,..} if uri=="davs://host.test:8443/dav/root")));
}
#[test]
fn native_auth_is_exact_transient_and_public_prompts_are_blank() {
    let (root, host, s, l) = setup("smb://server/share/root");
    host.backend.lock().unwrap().mode = Mode::Challenge;
    connect_and_run(&s, &host, &l.id, true);
    let (attempt, mount, serial) = challenge(&s, &l.id);
    let public = serde_json::to_string(&view(&s, &l.id)).unwrap();
    for secret in ["private-user", "private-domain", "private-password"] {
        assert!(!public.contains(secret));
    }
    let answer = gv::AuthAnswer::Credentials {
        username: "private-user".into(),
        domain: "private-domain".into(),
        password: "private-password".into(),
        anonymous: false,
    };
    let wrong = gv::Handle {
        epoch: attempt.epoch + 1,
        ..attempt.clone()
    };
    for (id, a, ser) in [
        (l.id.as_str(), wrong, serial),
        (l.id.as_str(), attempt.clone(), serial + 1),
        (&"c".repeat(32), attempt.clone(), serial),
    ] {
        assert!(super::answer(&s, id, a, mount.clone(), ser, answer.clone()).is_err());
    }
    let request = Request::NativeAnswer {
        id: l.id.clone(),
        attempt: attempt.clone(),
        mount: mount.clone(),
        serial,
        answer,
    };
    assert!(!format!("{request:?}").contains("private"));
    assert!(handle(&s, request).error.is_none());
    assert_eq!(view(&s, &l.id).state, State::Connecting);
    host.run();
    assert_eq!(view(&s, &l.id).state, State::Connected);
    let disk = fs::read_to_string(&host.path).unwrap()
        + &fs::read_to_string(saved_path(root.path())).unwrap_or_default();
    let public = serde_json::to_string(&snapshot(&s)).unwrap();
    for secret in ["private-user", "private-domain", "private-password"] {
        assert!(!disk.contains(secret));
        assert!(!public.contains(secret));
    }
    assert!(super::answer(&s, &l.id, attempt, mount, serial, gv::AuthAnswer::Cancel).is_err());
}
#[test]
fn lost_reply_reuses_immutable_attempt_and_aliases_release_independently() {
    let root = tempfile::tempdir().unwrap();
    let host = Fake::new(root.path());
    host.backend.lock().unwrap().lost_mount_replies = 1;
    let a = location('b', "smb://server/share");
    let b = location('c', "smb://server/share");
    let s = service(root.path(), host.clone(), vec![a.clone(), b.clone()]);
    connect_and_run(&s, &host, &a.id, true);
    assert_eq!(host.count_mounts(), 2);
    connect_and_run(&s, &host, &b.id, true);
    let av = view(&s, &a.id).native.unwrap();
    let bv = view(&s, &b.id).native.unwrap();
    assert_ne!(av.attempt, bv.attempt);
    assert_ne!(
        av.mount.as_ref().unwrap().handle,
        bv.mount.as_ref().unwrap().handle
    );
    host.backend.lock().unwrap().lost_unmount_replies = 1;
    disconnect_and_run(&s, &host, &a.id);
    assert_eq!(view(&s, &a.id).state, State::Disconnected);
    assert!(view(&s, &a.id).native.unwrap().mount.is_none());
    assert_eq!(view(&s, &b.id).state, State::Connected);
    assert_eq!(host.backend.lock().unwrap().snapshot.mounts.len(), 1);
    assert!(host.backend.lock().unwrap().snapshot.bridge.is_some());
}
#[test]
fn cancel_and_busy_release_keep_custody_until_exact_absence() {
    let (_root, host, s, l) = setup("smb://server/share");
    host.backend.lock().unwrap().mode = Mode::Challenge;
    connect_and_run(&s, &host, &l.id, true);
    let (a, m, serial) = challenge(&s, &l.id);
    host.backend.lock().unwrap().busy = true;
    super::answer(
        &s,
        &l.id,
        a.clone(),
        m.clone(),
        serial,
        gv::AuthAnswer::Cancel,
    )
    .unwrap();
    host.run();
    assert!(view(&s, &l.id).native.unwrap().mount.is_some());
    assert!(handle(&s, Request::Forget { id: l.id.clone() })
        .error
        .is_some());
    assert!(save(&s, l.clone()).is_err());
    host.backend.lock().unwrap().busy = false;
    handle(&s, Request::List);
    host.run();
    let v = view(&s, &l.id);
    assert_eq!(v.state, State::Disconnected);
    assert_eq!(v.native.as_ref().unwrap().attempt, a);
    assert!(v.native.as_ref().unwrap().mount.is_none());
    assert_eq!(
        v.native.unwrap().failure.unwrap().kind,
        gv::FailureKind::Cancelled
    );
    assert!(!fs::read_to_string(&host.path).unwrap().contains(&m.id));
}
#[test]
fn owner_restart_and_reconnect_refuse_old_answers_and_replies() {
    let (_root, host, s, l) = setup("smb://server/share");
    host.backend.lock().unwrap().mode = Mode::Challenge;
    connect_and_run(&s, &host, &l.id, true);
    let (a, m, serial) = challenge(&s, &l.id);
    let old = host.backend.lock().unwrap().snapshot.clone();
    {
        let mut b = host.backend.lock().unwrap();
        b.snapshot.service = "d".repeat(32);
        b.snapshot.mounts.clear();
        b.attempts.clear();
    }
    handle(&s, Request::List);
    host.run();
    assert!(view(&s, &l.id).native.unwrap().mount.is_none());
    connect_and_run(&s, &host, &l.id, true);
    let fresh = view(&s, &l.id).native.unwrap().attempt;
    assert_ne!(a, fresh);
    assert!(super::answer(&s, &l.id, a.clone(), m, serial, gv::AuthAnswer::Cancel).is_err());
    // The exact old attempt cannot mutate the replacement, even when a delayed
    // completion carries an otherwise coherent old Ready snapshot.
    let mut service = s.lock().unwrap();
    assert!(current(&mut service, &l.id, &a).is_none());
    assert!(current(&mut service, &l.id, &fresh).is_some());
    drop(service);
    assert_ne!(old.service, fresh.service);
    let mut service = s.lock().unwrap();
    assert!(
        !accept_snapshot(&mut service, &old),
        "retired owner reply must be refused"
    );
    assert_eq!(service.native_owner.as_ref(), Some(&fresh.service));
}
#[test]
fn uncertain_interactive_restart_never_replays_until_explicit_cleanup() {
    let (root, host, s, l) = setup("smb://server/share");
    host.backend.lock().unwrap().lost_mount_replies = 2;
    connect_and_run(&s, &host, &l.id, true);
    assert_eq!(host.count_mounts(), 2);
    assert!(held(s.lock().unwrap().locations.get(&l.id).unwrap()));
    let restarted = restart_service(root.path(), &host, &l);
    assert_eq!(
        host.count_mounts(),
        2,
        "startup never replays an interactive request"
    );
    assert_eq!(view(&restarted, &l.id).state, State::Unavailable);
    disconnect_and_run(&restarted, &host, &l.id);
    assert_eq!(host.count_mounts(), 3);
    assert_eq!(host.backend.lock().unwrap().attempts.len(), 1);
    assert!(view(&restarted, &l.id).native.unwrap().mount.is_none());
}
#[test]
fn crash_before_dispatch_keeps_intent_and_requires_explicit_recovery() {
    let (root, host, s, l) = setup("https://host.test/dav");
    {
        let mut service = s.lock().unwrap();
        let r = service.locations.get_mut(&l.id).unwrap();
        let attempt = gv::Handle {
            service: "a".repeat(32),
            id: "e".repeat(32),
            epoch: 1,
        };
        r.view.native = Some(wire::NativeConnection {
            attempt: attempt.clone(),
            mount: None,
            bridge: None,
            failure: None,
        });
        r.native = Some(Lease {
            intent: Some(Intent {
                attempt,
                interactive: true,
                transport: gv::Transport::Davs,
                uri: "davs://host.test/dav".into(),
                title: l.name.clone(),
            }),
            pending: None,
            busy: false,
            release: false,
            uncertain: true,
            revision: 0,
        });
        persist_custody(&mut service).unwrap();
    }
    let restarted = restart_service(root.path(), &host, &l);
    assert_eq!(host.count_mounts(), 0);
    disconnect_and_run(&restarted, &host, &l.id);
    assert_eq!(host.count_mounts(), 1);
    assert!(host.backend.lock().unwrap().snapshot.mounts.is_empty());
    assert_eq!(view(&restarted, &l.id).state, State::Disconnected);
}
#[test]
fn native_validation_refuses_unsupported_addresses_without_dispatch() {
    let (_root, host, s, l) = setup("smb://server/share");
    for server in [
        "http://host.test/dav",
        "smb://user:secret@host/share",
        "smb://host/share/../escape",
    ] {
        let mut changed = l.clone();
        changed.server = server.into();
        s.lock()
            .unwrap()
            .locations
            .get_mut(&l.id)
            .unwrap()
            .view
            .location = changed;
        assert!(super::super::connect(&s, &l.id, true).is_err());
    }
    assert!(host.calls.lock().unwrap().is_empty());
    assert!(host.workers.lock().unwrap().is_empty());
}
#[test]
fn refusal_and_missing_service_return_without_blocking_or_inventing_tls_evidence() {
    let (_root, host, s, l) = setup("https://host.test/dav");
    host.backend.lock().unwrap().unavailable = true;
    super::super::connect(&s, &l.id, true).unwrap();
    assert_eq!(view(&s, &l.id).state, State::Connecting);
    host.run();
    assert_eq!(view(&s, &l.id).state, State::Unavailable);
    assert_eq!(
        view(&s, &l.id).native.unwrap().failure.unwrap().kind,
        gv::FailureKind::Disconnected
    );
    {
        let mut b = host.backend.lock().unwrap();
        b.unavailable = false;
        b.mode = Mode::Failed(gv::Failure {
            kind: gv::FailureKind::TlsCertificate,
            message: "private-password".into(),
            native: Some(gv::NativeFailure {
                domain: "g-tls-error-quark".into(),
                code: 2,
            }),
        });
    }
    connect_and_run(&s, &host, &l.id, true);
    let native = view(&s, &l.id).native.unwrap();
    assert!(native.mount.is_some());
    assert_eq!(
        native
            .failure
            .as_ref()
            .unwrap()
            .native
            .as_ref()
            .unwrap()
            .code,
        2
    );
    assert!(!serde_json::to_string(&native)
        .unwrap()
        .contains("private-password"));
    disconnect_and_run(&s, &host, &l.id);
    let terminal = view(&s, &l.id).native.unwrap();
    assert!(terminal.mount.is_none());
    assert_eq!(terminal.failure, native.failure);
}
#[test]
fn ready_requires_current_owner_selected_root_mapping_and_browse_capabilities() {
    let (_root, host, s, l) = setup("smb://server/share/root");
    connect_and_run(&s, &host, &l.id, true);
    assert_eq!(view(&s, &l.id).state, State::Connected);
    let mut stale = host.backend.lock().unwrap().snapshot.clone();
    stale.mounts.clear();
    stale.revision -= 1;
    {
        let mut service = s.lock().unwrap();
        assert!(!accept_snapshot(&mut service, &stale));
        let r = service.locations.get_mut(&l.id).unwrap();
        reconcile(r, &stale);
        assert!(r.view.native.as_ref().unwrap().mount.is_some());
        stale.revision += 1;
        reconcile(r, &stale);
        assert!(
            r.view.native.as_ref().unwrap().mount.is_some(),
            "equal revision absence cannot retire an observed lease"
        );
    }
    host.backend.lock().unwrap().snapshot.mounts[0]
        .capabilities
        .native_list = false;
    for _ in 0..4 {
        handle(&s, Request::List);
    }
    assert_eq!(
        host.workers.lock().unwrap().len(),
        1,
        "status requests share one bounded refresh"
    );
    host.run();
    assert_ne!(view(&s, &l.id).state, State::Connected);
    {
        let mut b = host.backend.lock().unwrap();
        b.snapshot.mounts[0].capabilities.native_list = true;
        b.snapshot.mounts[0].actual_root = Some("/elsewhere".into());
    }
    handle(&s, Request::List);
    host.run();
    assert_ne!(view(&s, &l.id).state, State::Connected);
    assert!(view(&s, &l.id).local_path.as_os_str().is_empty());
}

#[test]
fn cancelling_before_dispatch_starts_no_native_lease_and_allows_forget() {
    let (_root, host, s, l) = setup("smb://server/share");
    super::super::connect(&s, &l.id, true).unwrap();
    assert!(save(&s, l.clone()).is_err());
    disconnect_and_run(&s, &host, &l.id);
    assert_eq!(view(&s, &l.id).state, State::Disconnected);
    assert_eq!(host.count_mounts(), 0);
    assert!(handle(&s, Request::Forget { id: l.id }).error.is_none());
}
#[test]
fn restart_reconciles_known_handle_without_title_or_path_adoption() {
    let (root, host, s, l) = setup("smb://server/share/root");
    connect_and_run(&s, &host, &l.id, true);
    let before = view(&s, &l.id).native.unwrap();
    let restarted = restart_service(root.path(), &host, &l);
    assert_eq!(host.count_mounts(), 1);
    assert_eq!(view(&restarted, &l.id).state, State::Connected);
    assert_eq!(
        view(&restarted, &l.id)
            .native
            .unwrap()
            .mount
            .unwrap()
            .handle,
        before.mount.unwrap().handle
    );
    // A same-title, same-path alias does not stand in for that exact lease.
    {
        let mut b = host.backend.lock().unwrap();
        b.snapshot.mounts[0].handle.id = "f".repeat(32);
    }
    handle(&restarted, Request::List);
    host.run();
    assert_eq!(view(&restarted, &l.id).state, State::Unavailable);
    assert!(view(&restarted, &l.id).native.unwrap().mount.is_none());
}

#[test]
fn explicit_connect_after_silent_auth_failure_releases_then_opens_a_fresh_prompt() {
    let (_root, host, s, l) = setup("smb://server/share");
    host.backend.lock().unwrap().mode = Mode::Challenge;
    connect_and_run(&s, &host, &l.id, false);
    let old = view(&s, &l.id).native.unwrap();
    assert_eq!(view(&s, &l.id).state, State::NeedsAuthentication);
    connect_and_run(&s, &host, &l.id, true);
    assert_eq!(view(&s, &l.id).state, State::NeedsAuthentication);
    let (attempt, mount, _) = challenge(&s, &l.id);
    assert_ne!(attempt, old.attempt);
    assert_ne!(mount, old.mount.unwrap().handle);
    assert_eq!(host.backend.lock().unwrap().snapshot.mounts.len(), 1);
}

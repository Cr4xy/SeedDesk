//! Deterministic injected-host model tests; no GLib, USB or scheduling oracle.
use super::*;
pub(super) struct Fake {
    pub(super) commands: Mutex<Vec<Command>>,
    model: Mutex<Option<std::sync::Weak<Mutex<Service>>>>,
    strict_custody: bool,
}
impl Fake {
    #[track_caller]
    pub(super) fn mounts(&self) -> usize {
        self.commands
            .lock()
            .unwrap()
            .iter()
            .filter(|command| matches!(command, Command::Mount { .. }))
            .count()
    }
}
impl Host for Fake {
    fn send(&self, c: Command) -> Result<(), Failure> {
        self.commands.lock().unwrap().push(c);
        Ok(())
    }
    fn send_sink(&self, c: Command, _sink: &std::os::fd::OwnedFd) -> Result<(), Failure> {
        if self.strict_custody {
            unreachable!("custody tests never import");
        }
        self.send(c)
    }
    fn confirm_root(
        &self,
        p: Option<PathBuf>,
        bridge: &Bridge,
    ) -> Result<Option<PathBuf>, Failure> {
        if self.strict_custody {
            unreachable!("custody tests never confirm a projected root");
        }
        runtime::map_root(
            p.as_deref(),
            std::path::Path::new("/runtime/gvfs"),
            &bridge.actual_root,
        )
        .map(Some)
    }
    fn prepare_import(
        &self,
        d: &std::path::Path,
        fd: std::os::fd::OwnedFd,
    ) -> Result<runtime::Sink, Failure> {
        if self.strict_custody {
            unreachable!("custody tests never import");
        }
        let model = self
            .model
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .upgrade()
            .unwrap();
        assert!(
            model.try_lock().is_ok(),
            "local destination I/O held the model mutex"
        );
        assert!(!model.lock().unwrap().preparing.is_empty());
        assert!(requests::dispatch(&model, Request::Snapshot, None)
            .failure
            .is_none());
        runtime::prepare_sink(d, fd)
    }
    fn finish_import(
        &self,
        i: &Import,
        s: &runtime::Sink,
        b: u64,
        t: Option<u64>,
    ) -> Result<(), Failure> {
        if self.strict_custody {
            unreachable!("custody tests never import");
        }
        runtime::finish_sink(i, s, b, t)
    }
}
fn shared() -> Shared {
    shared_host().0
}
fn shared_host() -> (Shared, Arc<Fake>) {
    shared_host_with(false)
}
pub(super) fn shared_custody() -> (Shared, Arc<Fake>) {
    shared_host_with(true)
}
#[track_caller]
fn shared_host_with(strict_custody: bool) -> (Shared, Arc<Fake>) {
    let host = Arc::new(Fake {
        commands: Mutex::new(Vec::new()),
        model: Mutex::new(None),
        strict_custody,
    });
    let mut s = Service::new(
        "112233445566778899aabbccddeeff01".into(),
        host.clone(),
        Some(Bridge {
            identity: 77,
            actual_root: "/shared/bridge".into(),
            read_only: true,
            owner: None,
        }),
    );
    s.readiness = Readiness::Ready;
    let model = Arc::new(Mutex::new(s));
    *host.model.lock().unwrap() = Some(Arc::downgrade(&model));
    (model, host)
}
pub(super) fn object(mount: &Handle, relative_path: &str) -> ObjectRef {
    ObjectRef {
        mount: mount.clone(),
        relative_path: relative_path.into(),
    }
}
pub(super) fn entries(count: usize) -> Vec<Entry> {
    (0..count)
        .map(|i| Entry {
            name: i.to_string(),
            display_name: i.to_string(),
            kind: ObjectKind::File,
            size: Some(1),
            modified: None,
        })
        .collect()
}
#[track_caller]
fn dispatch_failure(s: &Shared, request: Request, fd: Option<std::os::fd::OwnedFd>) -> FailureKind {
    requests::dispatch(s, request, fd).failure.unwrap().kind
}
#[track_caller]
fn start_import_at(
    s: &Shared,
    mount: &Handle,
    relative_path: &str,
    dir: &tempfile::TempDir,
    destination: PathBuf,
) -> Import {
    requests::dispatch(
        s,
        Request::Import {
            object: object(mount, relative_path),
            destination,
        },
        Some(std::fs::File::open(dir.path()).unwrap().into()),
    )
    .import
    .unwrap()
}
#[track_caller]
fn write_sink(s: &Shared, handle: &Handle, bytes: &[u8]) {
    use std::io::Write;
    s.lock()
        .unwrap()
        .sinks
        .get(handle)
        .unwrap()
        .file
        .try_clone()
        .unwrap()
        .write_all(bytes)
        .unwrap();
}
fn pulled(handle: &Handle, bytes: u64, total: Option<u64>, failure: Option<Failure>) -> Event {
    Event::Pulled {
        handle: handle.clone(),
        bytes,
        total,
        failure,
    }
}
fn discovery(s: &Shared, key: &str) {
    s.lock().unwrap().event(Event::Devices {
        devices: vec![events::DeviceFacts {
            key: key.into(),
            title: "Phone".into(),
            uri: "mtp://[usb:001,002]/".into(),
            transport: Transport::Mtp,
            can_mount: true,
            usb: Some(UsbAddress { bus: 1, device: 2 }),
            capabilities: caps(),
        }],
        completeness: Completeness::Complete,
    });
}
pub(super) fn caps() -> Capabilities {
    Capabilities {
        native_list: true,
        native_pull: true,
        stream_read: Some(true),
        read_only_projection: true,
    }
}
fn inject(s: &Shared, event: Event) {
    let effects = s.lock().unwrap().event(event);
    for effect in effects {
        let host = Arc::clone(&s.lock().unwrap().host);
        let event = match effect {
            Effect::Confirm {
                handle,
                advertised,
                bridge,
            } => runtime::projection_event(handle, host.confirm_root(advertised, &bridge)).unwrap(),
            Effect::Finish {
                handle,
                import,
                sink,
            } => Event::ImportFinished {
                handle,
                failure: host
                    .finish_import(&import, &sink, import.bytes, import.total)
                    .err(),
                published: sink.published.load(std::sync::atomic::Ordering::Acquire),
            },
        };
        inject(s, event);
    }
}
fn mounted(s: &Shared) -> Handle {
    discovery(s, "native-device");
    let device = s.lock().unwrap().snapshot().devices[0].handle.clone();
    let h = requests::dispatch(s, Request::Mount { device }, None)
        .mount
        .unwrap();
    inject(
        s,
        Event::Mounted {
            handle: h.clone(),
            advertised_root: Some("/runtime/gvfs/mtp:host=usb%3A001%2C002".into()),
            capabilities: caps(),
        },
    );
    h
}
#[test]
fn reconnect_and_stale_completions_never_adopt_a_new_device() {
    let s = shared();
    let h = mounted(&s);
    let old_device = s.lock().unwrap().snapshot().devices[0].handle.clone();
    s.lock().unwrap().event(Event::Devices {
        devices: Vec::new(),
        completeness: Completeness::Complete,
    });
    discovery(&s, "reused-address");
    let new_device = s.lock().unwrap().snapshot().devices[0].handle.clone();
    assert_ne!(old_device, new_device);
    assert_eq!(
        dispatch_failure(&s, Request::Mount { device: old_device }, None),
        FailureKind::Stale
    );
    inject(
        &s,
        Event::Mounted {
            handle: h,
            advertised_root: Some("/runtime/gvfs/fake".into()),
            capabilities: caps(),
        },
    );
    assert!(s.lock().unwrap().snapshot().mounts.is_empty());
    assert_eq!(s.lock().unwrap().snapshot().bridge.unwrap().identity, 77);
}
#[test]
fn advertised_paths_and_import_only_sources_never_become_open_paths() {
    let s = shared();
    let h = mounted(&s);
    inject(
        &s,
        Event::Mounted {
            handle: h.clone(),
            advertised_root: Some("/tmp/fake".into()),
            capabilities: caps(),
        },
    );
    assert!(s.lock().unwrap().snapshot().mounts[0].actual_root.is_none());
    let mut c = caps();
    c.stream_read = Some(false);
    c.read_only_projection = false;
    inject(
        &s,
        Event::Mounted {
            handle: h,
            advertised_root: Some("/runtime/gvfs/camera".into()),
            capabilities: c,
        },
    );
    assert!(matches!(
        s.lock().unwrap().snapshot().mounts[0].readiness,
        Readiness::Ready
    ));
    assert!(s.lock().unwrap().snapshot().mounts[0].actual_root.is_none());
    for invalid in ["/runtime/gvfs", "/runtime/gvfs/../escape", "mtp://usb/"] {
        assert!(runtime::map_root(
            Some(std::path::Path::new(invalid)),
            std::path::Path::new("/runtime/gvfs"),
            std::path::Path::new("/actual")
        )
        .is_err());
    }
}
#[test]
fn coherent_pages_keep_terminal_native_errors() {
    let s = shared();
    let h = mounted(&s);
    let object = object(&h, "");
    let entries = entries(PAGE_SIZE + 1);
    let failure = Failure::new(FailureKind::Io, "terminal native error");
    let first = s.lock().unwrap().retain_listing(Enumeration {
        object: object.clone(),
        entries,
        cursor: None,
        completeness: Completeness::Partial {
            failure: Some(failure.clone()),
        },
    });
    assert_eq!(first.entries.len(), PAGE_SIZE);
    let cursor = first.cursor.unwrap();
    let final_page = requests::dispatch(
        &s,
        Request::Enumerate {
            object: object.clone(),
            cursor: Some(cursor.clone()),
        },
        None,
    )
    .enumeration
    .unwrap();
    assert_eq!(final_page.entries[0].name, PAGE_SIZE.to_string());
    assert!(final_page.cursor.is_none());
    assert_eq!(
        final_page.completeness,
        Completeness::Partial {
            failure: Some(failure)
        }
    );
    assert_eq!(
        dispatch_failure(
            &s,
            Request::Enumerate {
                object,
                cursor: Some(cursor)
            },
            None
        ),
        FailureKind::Stale
    );
}

#[test]
fn generic_attempts_are_idempotent_and_aliases_have_distinct_handles() {
    let s = shared();
    let service = s.lock().unwrap().service.clone();
    let key = Handle {
        service: service.clone(),
        id: "99999999999999999999999999999999".into(),
        epoch: 1,
    };
    let request = Request::MountUri {
        service: service.clone(),
        attempt: key.clone(),
        interactive: false,
        transport: Transport::Smb,
        uri: "smb://server/folder".into(),
        title: "Share".into(),
    };
    let first = requests::dispatch(&s, request.clone(), None).mount.unwrap();
    assert_eq!(requests::dispatch(&s, request, None).mount.unwrap(), first);
    let conflicting = Request::MountUri {
        service: service.clone(),
        attempt: key,
        interactive: false,
        transport: Transport::Smb,
        uri: "smb://other/folder".into(),
        title: "Share".into(),
    };
    assert_eq!(dispatch_failure(&s, conflicting, None), FailureKind::Stale);
    let alias = requests::dispatch(
        &s,
        Request::MountUri {
            service,
            attempt: Handle {
                service: first.service.clone(),
                id: "77777777777777777777777777777777".into(),
                epoch: 1,
            },
            interactive: true,
            transport: Transport::Smb,
            uri: "smb://server/folder".into(),
            title: "Share".into(),
        },
        None,
    )
    .mount
    .unwrap();
    assert_ne!(first, alias);
}
#[test]
fn authentication_and_failures_are_fenced_and_secret_debug_is_redacted() {
    let s = shared();
    let h = mounted(&s);
    let answer = AuthAnswer::Credentials {
        username: "account".into(),
        domain: "domain".into(),
        password: "secret-test-value".into(),
        anonymous: false,
    };
    assert!(!format!("{answer:?}").contains("secret-test-value"));
    let r = Request::Answer {
        mount: h.clone(),
        serial: 1,
        answer,
    };
    assert!(!format!("{r:?}").contains("secret-test-value"));
    assert_eq!(
        requests::dispatch(&s, r, None).failure.unwrap().kind,
        FailureKind::Stale
    );
    s.lock().unwrap().event(Event::Failed(Failure::new(
        FailureKind::MissingPackage,
        "GVfs unavailable",
    )));
    let snapshot = s.lock().unwrap().snapshot();
    assert!(snapshot.bridge.is_none());
    assert!(snapshot.mounts.is_empty());
    assert!(matches!(snapshot.discovery, Completeness::Failed { .. }));
}
#[test]
fn native_usb_evidence_decodes_without_guessing_a_label() {
    use native::discovery::usb_evidence;
    for uri in ["mtp://opaque-device-serial/", "gphoto2://opaque-camera/"] {
        assert_eq!(
            usb_evidence(uri, |kind| {
                assert_eq!(kind, c"unix-device");
                Some("/dev/bus/usb/001/004".into())
            }),
            Some(UsbAddress { bus: 1, device: 4 })
        );
    }
    assert_eq!(
        usb_evidence("mtp://[usb:001,009]/", |_| None),
        Some(UsbAddress { bus: 1, device: 9 })
    );
    assert_eq!(
        usb_evidence("gphoto2://%5Busb%3A003%2C005%5D/", |_| None),
        Some(UsbAddress { bus: 3, device: 5 })
    );
    assert!(usb_evidence("camera called usb", |_| panic!("not a native volume URI")).is_none());
    // Independent native facts must agree; a URI cannot override the node.
    assert!(usb_evidence("mtp://[usb:001,009]/", |_| Some(
        "/dev/bus/usb/001/004".into()
    ))
    .is_none());
    for node in [
        "/dev/sda",
        "/dev/bus/usb/001/004/extra",
        "/dev/bus/usb/../004",
        "/dev/bus/usb/+1/004",
        "/dev/bus/usb/000/004",
        "/dev/bus/usb/001/000",
        "/dev/bus/usb/001/128",
        "/dev/bus/usb/65536/004",
    ] {
        assert!(
            usb_evidence("mtp://[usb:001,009]/", |_| Some(node.into())).is_none(),
            "{node}"
        );
    }
    for uri in [
        "camera called usb:001,004]",
        "smb://[usb:001,004]/",
        "mtp://opaque/usb:001,004]",
        "mtp://[usb:001,004]/nested",
        "mtp://[usb:000,004]/",
    ] {
        assert!(usb_evidence(uri, |_| None).is_none(), "{uri}");
    }
}

#[test]
fn failed_unexported_mount_can_release_and_retry_without_replug() {
    let s = shared();
    discovery(&s, "arrival");
    let device = s.lock().unwrap().snapshot().devices[0].handle.clone();
    let request = Request::Mount { device };
    let first = requests::dispatch(&s, request.clone(), None).mount.unwrap();
    inject(
        &s,
        Event::MountFailed {
            handle: first.clone(),
            retained: false,
            failure: Failure::new(FailureKind::LockedOrNotOffering, "Unlock the phone."),
        },
    );
    let bridge = s.lock().unwrap().snapshot().bridge.unwrap();
    assert!(requests::dispatch(
        &s,
        Request::Unmount {
            mount: first.clone()
        },
        None
    )
    .failure
    .is_none());
    assert!(requests::dispatch(
        &s,
        Request::Unmount {
            mount: first.clone()
        },
        None
    )
    .failure
    .is_none());
    let retry = requests::dispatch(&s, request.clone(), None).mount.unwrap();
    assert_ne!(first, retry);
    assert!(retry.epoch > first.epoch);
    inject(
        &s,
        Event::MountFailed {
            handle: first.clone(),
            retained: false,
            failure: stale(),
        },
    );
    inject(
        &s,
        Event::Mounted {
            handle: first,
            advertised_root: Some("/runtime/gvfs/retired".into()),
            capabilities: caps(),
        },
    );
    assert!(matches!(
        s.lock().unwrap().snapshot().mounts[0].readiness,
        Readiness::Starting
    ));
    inject(
        &s,
        Event::MountFailed {
            handle: retry.clone(),
            retained: false,
            failure: stale(),
        },
    );
    let automatic_retry = requests::dispatch(&s, request, None).mount.unwrap();
    assert_ne!(retry, automatic_retry);
    assert_eq!(s.lock().unwrap().snapshot().mounts.len(), 1);
    assert_eq!(s.lock().unwrap().snapshot().bridge.unwrap(), bridge);
    assert_eq!(
        dispatch_failure(
            &s,
            Request::Enumerate {
                object: object(&retry, ""),
                cursor: None
            },
            None
        ),
        FailureKind::Stale
    );
}
#[test]
fn failed_exported_mount_retains_its_native_disconnect_lease() {
    let s = shared();
    let handle = mounted(&s);
    let device = s.lock().unwrap().snapshot().devices[0].handle.clone();
    inject(
        &s,
        Event::MountFailed {
            handle: handle.clone(),
            retained: true,
            failure: stale(),
        },
    );
    assert_eq!(
        requests::dispatch(&s, Request::Mount { device }, None)
            .mount
            .unwrap(),
        handle
    );
    let mut model = s.lock().unwrap();
    let ticket = model.ticket();
    let (tx, rx) = mpsc::sync_channel(1).unwrap();
    model.pending.insert(
        ticket,
        Pending::Unmount {
            handle: handle.clone(),
            reply: Some(tx),
        },
    );
    model.event(Event::Unmounted {
        ticket,
        handle: handle.clone(),
        failure: Some(busy()),
        receipt: None,
    });
    drop(model);
    assert_eq!(rx.recv().unwrap().unwrap().kind, FailureKind::Busy);
    assert_eq!(s.lock().unwrap().snapshot().mounts[0].handle, handle);
    inject(&s, Event::Gone { handle });
    assert!(s.lock().unwrap().snapshot().mounts.is_empty());
    assert_eq!(s.lock().unwrap().snapshot().bridge.unwrap().identity, 77);
}

#[test]
fn native_removal_retires_aliases_but_stale_observation_preserves_reconnect() {
    let s = shared();
    let first = s.lock().unwrap().identity();
    let alias = s.lock().unwrap().identity();
    let replacement = s.lock().unwrap().identity();
    let root = "/runtime/gvfs/source";
    let record = tracker_protocol::Record {
        key: tracker_protocol::Key {
            owner: ":1.10".into(),
            path: "/mount/1".into(),
        },
        advertised: root.into(),
        prefix: "/".into(),
        family: "dav".into(),
    };
    let mut registry = lease_registry::Registry::new();
    registry.reconcile(vec![record.clone()]).unwrap();
    let empty = std::collections::BTreeSet::new();
    registry
        .claim(first.clone(), root, Transport::Davs, None, &empty)
        .unwrap();
    registry
        .claim(alias.clone(), root, Transport::Davs, None, &empty)
        .unwrap();
    assert_eq!(registry.members(&first).len(), 2);
    registry.detach(&alias);
    assert!(registry.current(&first));
    registry
        .claim(alias.clone(), root, Transport::Davs, None, &empty)
        .unwrap();
    let retired = registry.remove(&record.key).unwrap();
    assert_eq!(retired.len(), 2);
    assert!(retired.contains(&first) && retired.contains(&alias));
    let mut next = record.clone();
    next.key.path = "/mount/2".into();
    registry.add(next.clone()).unwrap();
    registry
        .claim(replacement.clone(), root, Transport::Davs, None, &empty)
        .unwrap();
    assert!(registry.remove(&record.key).unwrap().is_empty());
    assert!(registry.current(&replacement));
    assert!(!registry.current(&first));
    assert_eq!(
        registry.remove(&next.key).unwrap(),
        vec![replacement.clone()]
    );
    assert!(!registry.current(&replacement));
    assert_eq!(s.lock().unwrap().snapshot().bridge.unwrap().identity, 77);
}

#[test]
fn projection_pending_preserves_handle_and_bridge_until_positive_readiness() {
    let s = shared();
    discovery(&s, "arrival");
    let device = s.lock().unwrap().snapshot().devices[0].handle.clone();
    let handle = requests::dispatch(&s, Request::Mount { device }, None)
        .mount
        .unwrap();
    let effects = s.lock().unwrap().event(Event::Mounted {
        handle: handle.clone(),
        advertised_root: Some("/runtime/gvfs/source".into()),
        capabilities: caps(),
    });
    assert_eq!(effects.len(), 1);
    assert!(runtime::projection_event(handle.clone(), Ok(None)).is_none());
    let pending = s.lock().unwrap().snapshot();
    assert!(matches!(pending.mounts[0].readiness, Readiness::Starting));
    assert_eq!(pending.mounts[0].handle, handle);
    assert!(pending.mounts[0].actual_root.is_none());
    inject(
        &s,
        runtime::projection_event(handle.clone(), Ok(Some("/shared/bridge/source".into())))
            .unwrap(),
    );
    let ready = s.lock().unwrap().snapshot();
    assert_eq!(ready.mounts[0].handle, handle);
    assert!(matches!(ready.mounts[0].readiness, Readiness::Ready));
    assert_eq!(ready.bridge, pending.bridge);
    inject(
        &s,
        Event::Gone {
            handle: handle.clone(),
        },
    );
    inject(
        &s,
        runtime::projection_event(handle, Ok(Some("/shared/bridge/replacement".into()))).unwrap(),
    );
    assert!(s.lock().unwrap().snapshot().mounts.is_empty());
}

#[path = "test_transfers.rs"]
mod transfers;

#[path = "test_startup.rs"]
mod startup;

#[path = "test_lifecycle.rs"]
pub mod lifecycle;

#[path = "test_daemon_owner.rs"]
pub mod daemon_owner;

#[path = "test_exit_receipt.rs"]
mod exit_receipt;

#[path = "test_unmount_receipt.rs"]
mod unmount_receipt;

#[path = "test_local_pull.rs"]
mod local_pull;

#[test]
fn failed_discovery_accepts_recovery_without_claiming_native_readiness() {
    let (s, host) = shared_host();
    inject(
        &s,
        Event::Failed(Failure::new(
            FailureKind::MissingPackage,
            "Discovery did not start.",
        )),
    );
    let before = host.commands.lock().unwrap().len();
    let reply = requests::dispatch(&s, Request::Discover, None);
    assert!(reply.failure.is_none());
    assert!(matches!(reply.snapshot.readiness, Readiness::Failed { .. }));
    assert!(reply.snapshot.bridge.is_none());
    assert_eq!(host.commands.lock().unwrap().len(), before);
}

#[test]
fn unmounted_before_original_terminal_keeps_failure_pending_and_bridge_alive() {
    for failure in [
        None,
        Some(Failure {
            kind: FailureKind::Permission,
            message: "Source access denied.".into(),
            native: Some(NativeFailure {
                domain: "g-io-error-quark".into(),
                code: 14,
            }),
        }),
    ] {
        let service = shared();
        let handle = mounted(&service);
        let bridge = service.lock().unwrap().snapshot().bridge;
        let (reply, received) = mpsc::sync_channel(1).unwrap();
        service.lock().unwrap().pending.insert(
            41,
            Pending::Unmount {
                handle: handle.clone(),
                reply: Some(reply),
            },
        );
        inject(
            &service,
            Event::Gone {
                handle: handle.clone(),
            },
        );
        assert!(service.lock().unwrap().pending.contains_key(&41));
        assert!(service.lock().unwrap().snapshot().mounts.is_empty());
        inject(
            &service,
            Event::Unmounted {
                ticket: 41,
                handle: handle.clone(),
                failure: failure.clone(),
                receipt: Some(crate::gvfs::unmount_receipt::NativeResult::at(
                    crate::gvfs::unmount_receipt::Boundary::EndpointReply,
                )),
            },
        );
        assert_eq!(received.recv().unwrap(), failure);
        let snapshot = service.lock().unwrap().snapshot();
        assert!(snapshot.mounts.is_empty());
        assert_eq!(snapshot.bridge, bridge);
    }
}

#[test]
fn ptp_uses_advertised_tuple_selector_without_open_or_posix_projection() {
    let service = shared();
    discovery(&service, "camera");
    let device = service.lock().unwrap().snapshot().devices[0].handle.clone();
    let handle = requests::dispatch(&service, Request::Mount { device }, None)
        .mount
        .unwrap();
    let record = test_native_binding::record(":1.5", "/mount/1", "gphoto2");
    assert_eq!(
        record.selected(&record.advertised, Transport::Gphoto),
        Some("/".into())
    );
    assert_eq!(record.selected(&record.advertised, Transport::Mtp), None);
    let capabilities = native_info::capabilities_with(Transport::Gphoto, || {
        panic!("camera must never open a stream")
    });
    let effects = service.lock().unwrap().event(Event::Mounted {
        handle,
        advertised_root: Some(record.advertised.into()),
        capabilities,
    });
    assert!(
        effects.is_empty(),
        "native-only camera must never call POSIX projection confirmation"
    );
    let snapshot = service.lock().unwrap().snapshot();
    assert!(matches!(snapshot.mounts[0].readiness, Readiness::Ready));
    assert!(snapshot.mounts[0].actual_root.is_none());
}

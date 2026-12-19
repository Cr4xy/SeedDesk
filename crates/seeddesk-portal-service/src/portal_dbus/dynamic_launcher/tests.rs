use super::*;
use crate::portal_dbus::contract_test_support::{
    assert_error_reply, assert_introspection, assert_owner_only_close, assert_properties_contract,
    assert_rejected_calls, PropertiesContract,
};

const OWNER: &str = ":1.50";
const OTHER: &str = ":1.51";
const PID: u32 = 1234;
const TOKEN: &str = "0000000000000001.abcdefghijklmnop";
const ID: &str = "org.example.App.launcher.desktop";
const HANDLE: &str = "/org/freedesktop/portal/desktop/request/1_50/prepare";

#[derive(Clone, Copy, Default)]
enum Fault {
    #[default]
    None,
    UploadOffset,
    BlobOffset,
    EmptyBlob,
    EarlyDone,
    LongBlob,
    Malformed,
    BadToken,
    WrongReply,
    InstallUncertain,
    CleanupRefused,
}

#[derive(Default)]
struct Server {
    calls: Vec<(Envelope, u32)>,
    closed_watches: Vec<(String, String)>,
    uploads: BTreeMap<(String, String, String), Vec<u8>>,
    downloads: BTreeMap<(String, String, String), Vec<u8>>,
    approvals: BTreeMap<(String, String, String), String>,
    installed: BTreeSet<String>,
    serial: u32,
    fault: Fault,
    cancel_prepare: Option<Arc<AtomicBool>>,
    cancel_upload: Option<Arc<AtomicBool>>,
}

#[derive(Default)]
struct FakePolicy(Mutex<Server>);
impl FakePolicy {
    fn calls(&self) -> Vec<(Envelope, u32)> {
        self.0.lock().unwrap().calls.clone()
    }
    fn fault(&self, fault: Fault) {
        self.0.lock().unwrap().fault = fault;
    }
}

impl Transport for FakePolicy {
    fn watch(
        &self,
        _: &[u8],
        _: u32,
        _: &seeddesk_wait::Flag,
        _: &mut dyn FnMut(Vec<u8>) -> Result<()>,
    ) -> Outcome<()> {
        unreachable!("the fake watch is progressed manually");
    }
    fn owner_closed(&self, epoch: &str, owner: &str) {
        let mut s = self.0.lock().unwrap();
        s.closed_watches.push((epoch.into(), owner.into()));
        s.approvals.retain(|(e, o, _), _| e != epoch || o != owner);
        s.uploads.retain(|(e, o, _), _| e != epoch || o != owner);
        s.downloads.retain(|(e, o, _), _| e != epoch || o != owner);
    }
    fn exchange(&self, bytes: &[u8], pid: u32, _: &AtomicBool, _: bool) -> Outcome<Vec<u8>> {
        assert!(bytes.len() <= 64 * 1024);
        let env = Envelope::decode(bytes).unwrap();
        let mut s = self.0.lock().unwrap();
        s.calls.push((env.clone(), pid));
        let ns = |t: &str| (env.bus_epoch.clone(), env.sender.clone(), t.to_owned());
        let fault = s.fault;
        if matches!(fault, Fault::CleanupRefused)
            && matches!(
                env.call,
                Call::CancelRequest { .. } | Call::AbortUpload { .. } | Call::ReleaseBlob { .. }
            )
        {
            return Reply::Refused {
                reason: Failure::NotAllowed,
            }
            .encode()
            .map_err(|_| Failure::Transport);
        }
        let reply = match env.call {
            Call::WatchOwner => {
                return Reply::OwnerWatching
                    .encode()
                    .map_err(|_| Failure::Transport)
            }
            Call::BeginUpload { .. } => {
                s.serial += 1;
                let transfer = format!("upload_{}", s.serial);
                s.uploads.insert(ns(&transfer), Vec::new());
                Reply::UploadReady { transfer }
            }
            Call::Upload {
                transfer,
                offset,
                bytes,
            } => {
                let stored = s.uploads.get_mut(&ns(&transfer)).unwrap();
                assert_eq!(offset as usize, stored.len());
                assert!(!bytes.is_empty() && bytes.len() <= wire::MAX_CHUNK_BYTES);
                stored.extend(bytes);
                let next_offset = stored.len() as u32;
                if let Some(c) = &s.cancel_upload {
                    c.store(true, Ordering::Release);
                }
                Reply::Uploaded {
                    next_offset: next_offset + u32::from(matches!(fault, Fault::UploadOffset)),
                }
            }
            Call::PrepareInstall {
                request_handle,
                icon_transfer,
                editable_icon,
                ..
            } => {
                assert!(!editable_icon && s.uploads.contains_key(&ns(&icon_transfer)));
                s.approvals.insert(ns(TOKEN), request_handle);
                if let Some(c) = &s.cancel_prepare {
                    c.store(true, Ordering::Release);
                }
                if matches!(fault, Fault::BadToken) {
                    return Ok(
                        br#"{"outcome":"prepared","name":"Approved","token":"unvalidated"}"#
                            .to_vec(),
                    );
                }
                Reply::Prepared {
                    name: "Approved".into(),
                    token: TOKEN.into(),
                }
            }
            Call::Install {
                token,
                desktop_file_id,
                entry_transfer,
            } => {
                assert!(s.uploads.contains_key(&ns(&entry_transfer)));
                if s.approvals.remove(&ns(&token)).is_none() {
                    Reply::Refused {
                        reason: Failure::NotAllowed,
                    }
                } else {
                    s.installed.insert(desktop_file_id);
                    if matches!(fault, Fault::InstallUncertain) {
                        return Err(Failure::Transport);
                    }
                    Reply::Installed {
                        receipt: "owned_receipt".into(),
                    }
                }
            }
            Call::AbortUpload { transfer } => {
                s.uploads.remove(&ns(&transfer));
                Reply::Released
            }
            Call::CancelRequest { request_handle } => {
                s.approvals.retain(|(e, o, _), req| {
                    e != &env.bus_epoch || o != &env.sender || req != &request_handle
                });
                Reply::Released
            }
            Call::OwnerLost => {
                s.approvals
                    .retain(|(e, o, _), _| e != &env.bus_epoch || o != &env.sender);
                Reply::Released
            }
            Call::GetDesktopEntry { .. } | Call::GetIcon { .. } => {
                let icon = matches!(env.call, Call::GetIcon { .. });
                let blob = if icon {
                    png(wire::MAX_CHUNK_BYTES + 41)
                } else {
                    entry()
                };
                let bytes = blob.len() as u32;
                let transfer = "download_1".to_owned();
                s.downloads.insert(ns(&transfer), blob);
                if icon {
                    Reply::Icon {
                        transfer,
                        bytes,
                        format: "png".into(),
                        size: 32,
                    }
                } else {
                    Reply::DesktopEntry { transfer, bytes }
                }
            }
            Call::ReadBlob { transfer, offset } => {
                let blob = &s.downloads[&ns(&transfer)];
                let start = offset as usize;
                let end = (start + wire::MAX_CHUNK_BYTES).min(blob.len());
                if matches!(fault, Fault::LongBlob) {
                    return Ok(serde_json::to_vec(&Reply::Blob {
                        offset,
                        bytes: vec![1; wire::MAX_CHUNK_BYTES + 1],
                        done: false,
                    })
                    .unwrap());
                }
                Reply::Blob {
                    offset: offset + u32::from(matches!(fault, Fault::BlobOffset)),
                    bytes: if matches!(fault, Fault::EmptyBlob) {
                        Vec::new()
                    } else {
                        blob[start..end].to_vec()
                    },
                    done: matches!(fault, Fault::EarlyDone) || end == blob.len(),
                }
            }
            Call::ReleaseBlob { transfer } => {
                s.downloads.remove(&ns(&transfer));
                Reply::Released
            }
            Call::Uninstall { desktop_file_id } => {
                s.installed.remove(&desktop_file_id);
                Reply::Uninstalled {
                    receipt: "uninstall_receipt".into(),
                }
            }
            Call::Launch { .. } => Reply::Launched,
            Call::Capabilities => panic!("adapter uses constructor mask"),
        };
        if matches!(fault, Fault::Malformed) && !matches!(reply, Reply::Released) {
            return Ok(b"not json".to_vec());
        }
        if matches!(fault, Fault::WrongReply) && !matches!(reply, Reply::Released) {
            return Reply::Launched.encode().map_err(|_| Failure::Transport);
        }
        if matches!(fault, Fault::EmptyBlob) {
            return Ok(serde_json::to_vec(&reply).unwrap());
        }
        reply.encode().map_err(|_| Failure::Transport)
    }
}

fn fixture() -> (DynamicLaunchers, Arc<FakePolicy>, BTreeSet<String>) {
    let fake = Arc::new(FakePolicy::default());
    (
        DynamicLaunchers::with_transport(fake.clone(), 3, true),
        fake,
        BTreeSet::new(),
    )
}
fn method(member: &str, body: Vec<Value>, owner: &str) -> Message {
    let call = crate::test_dbus::portal_call(owner, 7, INTERFACE, member, body);
    call.encode(7).unwrap();
    call
}
fn prepare(options: Value, owner: &str, icon: Vec<u8>) -> Message {
    method(
        "PrepareInstall",
        vec![
            Value::Str("wayland:parent".into()),
            Value::Str("Original".into()),
            icon_value(icon),
            options,
        ],
        owner,
    )
}
fn prepare_default(owner: &str) -> Message {
    prepare(
        dictionary(vec![("handle_token", Value::Str("prepare".into()))]),
        owner,
        png(33),
    )
}
fn install(owner: &str) -> Message {
    method(
        "Install",
        vec![
            Value::Str(TOKEN.into()),
            Value::Str(ID.into()),
            Value::Str(String::from_utf8(entry()).unwrap()),
            empty_dictionary(),
        ],
        owner,
    )
}
fn dispatch(
    service: &mut DynamicLaunchers,
    call: &Message,
    used: &mut BTreeSet<String>,
) -> Vec<Message> {
    service
        .handle(call, Some(PID), used, &BTreeSet::new())
        .unwrap()
}
fn finish(service: &mut DynamicLaunchers) -> Vec<Message> {
    service.advance();
    service.poll()
}
#[track_caller]
fn completion_ready(service: &DynamicLaunchers) -> bool {
    crate::test_dbus::poll_fd_readable(service.wake_fd().expect("lazy launcher wake"))
}
fn grant(service: &mut DynamicLaunchers, used: &mut BTreeSet<String>, owner: &str) {
    assert_eq!(dispatch(service, &prepare_default(owner), used).len(), 1);
    let result = finish(service);
    assert_eq!((result.len(), &result[0].body[0]), (1, &Value::Uint32(0)));
    service.messages_flushed();
}
fn png(length: usize) -> Vec<u8> {
    let mut b = vec![0; length];
    b[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
    b[8..12].copy_from_slice(&13u32.to_be_bytes());
    b[12..16].copy_from_slice(b"IHDR");
    b[16..20].copy_from_slice(&32u32.to_be_bytes());
    b[20..24].copy_from_slice(&32u32.to_be_bytes());
    b[24] = 8;
    b[25] = 6;
    b
}
fn entry() -> Vec<u8> {
    format!(
        "[Desktop Entry]\nType=Application\nExec=example\n#{}\n",
        "a".repeat(wire::MAX_CHUNK_BYTES)
    )
    .into_bytes()
}

#[test]
fn dynamic_launcher_properties_signatures_validation_and_option_bounds() {
    let (mut service, fake, mut used) = fixture();
    let props = PropertiesContract {
        check_read_only: true,
        ..PropertiesContract::new(
            OWNER,
            PORTAL_PATH,
            INTERFACE,
            &[
                ("version", Value::Uint32(1)),
                ("SupportedLauncherTypes", Value::Uint32(3)),
            ],
        )
    };
    assert_properties_contract(
        |m| service.handle(m, Some(PID), &mut used, &BTreeSet::new()),
        &props,
    );
    assert_rejected_calls(
        |m| service.handle(m, Some(PID), &mut used, &BTreeSet::new()),
        [
            (
                method(
                    "RequestInstallToken",
                    vec![
                        Value::Str("Trusted app".into()),
                        icon_value(png(33)),
                        dictionary(vec![("app_id", Value::Str("org.example.Trusted".into()))]),
                    ],
                    OWNER,
                ),
                NOT_ALLOWED,
            ),
            (
                method("RequestInstallToken", Vec::new(), OWNER),
                NOT_ALLOWED,
            ),
        ],
    );
    for (member, sig) in [
        ("PrepareInstall", "ssva{sv}"),
        ("Install", "sssa{sv}"),
        ("Uninstall", "sa{sv}"),
        ("GetDesktopEntry", "s"),
        ("GetIcon", "s"),
        ("Launch", "sa{sv}"),
    ] {
        assert_introspection(
            INTROSPECTION,
            &[&format!("<method name=\"{member}\"")],
            &[],
            None,
        );
        let body = match member {
            "PrepareInstall" => prepare_default(OWNER).body,
            "Install" => install(OWNER).body,
            "Uninstall" | "Launch" => vec![Value::Str(ID.into()), empty_dictionary()],
            _ => vec![Value::Str(ID.into())],
        };
        let call = method(member, body, OWNER);
        assert!(has_signature(&call, sig) && requires_caller_pid(&call));
        assert_error_reply(
            &service
                .handle(&call, None, &mut used, &BTreeSet::new())
                .unwrap(),
            NOT_ALLOWED,
        );
    }

    let mut unsupported = DynamicLaunchers::with_transport(fake.clone(), 0, true);
    assert_error_reply(
        &dispatch(&mut unsupported, &prepare_default(OWNER), &mut used),
        INVALID_ARGUMENT,
    );
    assert!(
        unsupported.pending.is_empty()
            && unsupported.manual.as_ref().unwrap().is_empty()
            && unsupported.cleanup.jobs.get().is_none()
            && unsupported.wake_fd().is_none()
    );
    let mut exhausted = DynamicLaunchers::with_transport(fake.clone(), 1, true);
    exhausted.issued_handles = MAX_ISSUED_HANDLES;
    assert_error_reply(
        &dispatch(&mut exhausted, &prepare_default(OWNER), &mut used),
        NOT_ALLOWED,
    );
    assert!(
        exhausted.pending.is_empty()
            && exhausted.wake_fd().is_none()
            && service.cleanup.jobs.get().is_none()
            && fake.calls().is_empty()
            && used.is_empty()
            && service.wait_duration().is_none()
    );

    let mut bad_calls: Vec<Message> = [
        vec![("modal", Value::Str("true".into()))],
        vec![("editable_name", Value::Uint32(1))],
        vec![("editable_icon", Value::Variant(Box::new(Value::Bool(true))))],
        vec![("launcher_type", Value::Int32(1))],
        vec![("target", Value::Uint32(1))],
        vec![
            ("handle_token", Value::Str("same".into())),
            ("handle_token", Value::Str("same".into())),
        ],
    ]
    .into_iter()
    .map(|opts| prepare(dictionary(opts), OWNER, png(33)))
    .collect();
    let mut extra = prepare_default(OWNER);
    extra.body.push(Value::Bool(true));
    let mut bad_icon = prepare_default(OWNER);
    bad_icon.body[2] = Value::Variant(Box::new(Value::Str("/tmp/user-controlled.png".into())));
    let mut nested = prepare_default(OWNER);
    nested.body[3] = dictionary(vec![(
        "extension",
        Value::Variant(Box::new(Value::Struct(vec![Value::UnixFd(0)]))),
    )]);
    let mut descriptors = prepare_default(OWNER);
    descriptors
        .attach_unix_fd(std::fs::File::open("/dev/null").unwrap().into())
        .unwrap();
    let mut bad_dict = prepare_default(OWNER);
    bad_dict.body[3] = Value::Array {
        element: "{sv}".into(),
        items: vec![Value::DictEntry(
            Box::new(Value::Str("modal".into())),
            Box::new(Value::Bool(true)),
        )],
    };
    bad_calls.extend([extra, bad_icon, nested, descriptors, bad_dict]);
    for call in bad_calls {
        assert_error_reply(&dispatch(&mut service, &call, &mut used), INVALID_ARGUMENT);
        assert!(used.is_empty());
    }
    for sender in ["org.example.Fake", ":bad", ":1."] {
        let mut c = prepare_default(OWNER);
        c.sender = Some(sender.into());
        assert_error_reply(&dispatch(&mut service, &c, &mut used), NOT_ALLOWED);
    }
    assert!(fake.calls().is_empty() && service.pending.is_empty());

    let unknown = dictionary(vec![
        ("handle_token", Value::Str("prepare".into())),
        (
            "future_option",
            Value::Struct(vec![Value::Uint32(4), Value::strings(["extension".into()])]),
        ),
    ]);
    assert_eq!(
        dispatch(&mut service, &prepare(unknown, OWNER, png(33)), &mut used).len(),
        1
    );
    finish(&mut service);
    service.messages_flushed();
    for opts in [
        dictionary(vec![("launcher_type", Value::Uint32(2))]),
        dictionary(vec![
            ("launcher_type", Value::Uint32(2)),
            ("target", Value::Str("file:///secret".into())),
        ]),
        dictionary(vec![("handle_token", Value::Str("bad/token".into()))]),
        dictionary(vec![(
            "future_option",
            Value::Bytes(vec![0; MAX_OPTION_BYTES]),
        )]),
    ] {
        assert_error_reply(
            &dispatch(&mut service, &prepare(opts, OWNER, png(33)), &mut used),
            INVALID_ARGUMENT,
        );
    }
    for parent in [
        "file:///tmp/icon",
        "x11:",
        "x11:xyz",
        "wayland:",
        "wayland:has space",
    ] {
        let mut c = prepare_default(OWNER);
        c.body[0] = Value::Str(parent.into());
        assert_error_reply(&dispatch(&mut service, &c, &mut used), INVALID_ARGUMENT);
    }
    let web = prepare(
        dictionary(vec![
            ("handle_token", Value::Str("web".into())),
            ("launcher_type", Value::Uint32(2)),
            ("target", Value::Str("https://example.test/app".into())),
        ]),
        OWNER,
        png(33),
    );
    assert_eq!(dispatch(&mut service, &web, &mut used).len(), 1);
    finish(&mut service);
    service.messages_flushed();
    assert!(fake.calls().iter().any(|(e, _)| matches!(&e.call, Call::PrepareInstall { launcher_type: 2, target: Some(t), .. } if t == "https://example.test/app")));
}

#[test]
fn dynamic_launcher_prepare_install_readbacks_and_transfer_faults() {
    let (mut service, fake, mut used) = fixture();
    used.extend((0..2048).map(|id| handle_path(REQUEST_PREFIX, OWNER, &format!("retired_{id}"))));
    let original = png(2 * wire::MAX_CHUNK_BYTES + 33);
    let call = prepare(
        dictionary(vec![
            ("handle_token", Value::Str("prepare".into())),
            ("editable_icon", Value::Bool(true)),
        ]),
        OWNER,
        original.clone(),
    );
    let initial = dispatch(&mut service, &call, &mut used);
    assert_eq!(initial[0].body, [Value::ObjectPath(HANDLE.into())]);
    assert!(has_signature(&initial[0], "o"));
    assert_eq!(service.request_handles().collect::<Vec<_>>(), [HANDLE]);
    assert!(completion_ready(&service) && service.poll().is_empty() && !completion_ready(&service));
    service.advance();
    assert!(completion_ready(&service));
    let messages = service.poll();
    assert!(
        !completion_ready(&service)
            && messages.len() == 1
            && messages[0].destination.as_deref() == Some(OWNER)
            && has_signature(&messages[0], "ua{sv}")
            && messages[0].body[0] == Value::Uint32(0)
    );
    let res = &messages[0].body[1];
    assert_eq!(
        (res.entry("name"), res.entry("token"), res.entry("icon")),
        (
            Some(&Value::Str("Approved".into())),
            Some(&Value::Str(TOKEN.into())),
            Some(&icon_value(original.clone()))
        )
    );
    let calls = fake.calls();
    assert!(
        matches!(calls[0].0.call, Call::WatchOwner)
            && calls
                .iter()
                .all(|(e, p)| e.sender == OWNER && *p == PID && e.bus_epoch == service.epoch)
    );
    let chunks: Vec<_> = calls
        .iter()
        .filter_map(|(e, _)| {
            if let Call::Upload {
                offset,
                bytes,
                transfer,
            } = &e.call
            {
                Some((*offset, bytes.clone(), transfer.clone()))
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        chunks.iter().map(|v| v.0).collect::<Vec<_>>(),
        vec![0, 8192, 16384]
    );
    assert_eq!(
        chunks.iter().flat_map(|v| v.1.clone()).collect::<Vec<_>>(),
        original
    );
    assert!(chunks.iter().all(|v| v.2 == "upload_1"));
    assert!(calls.iter().any(|(e, _)| matches!(&e.call, Call::PrepareInstall { icon_transfer, editable_icon: false, editable_name: true, modal: true, .. } if icon_transfer == "upload_1")));
    assert!(
        fake.0.lock().unwrap().uploads.is_empty() && service.workers.load(Ordering::Acquire) == 1
    );
    service.messages_flushed();
    assert_eq!(service.wait_duration(), None);
    assert_error_reply(&dispatch(&mut service, &call, &mut used), NOT_ALLOWED);
    let mut blocked = prepare_default(OTHER);
    blocked.body[3] = dictionary(vec![("handle_token", Value::Str("external".into()))]);
    let external = BTreeSet::from([handle_path(REQUEST_PREFIX, OTHER, "external")]);
    assert_error_reply(
        &service
            .handle(&blocked, Some(PID), &mut used, &external)
            .unwrap(),
        NOT_ALLOWED,
    );

    let (mut svc, fake, mut used) = fixture();
    grant(&mut svc, &mut used, OWNER);
    let icall = install(OWNER);
    assert!(
        dispatch(&mut svc, &icall, &mut used).is_empty()
            && svc.manual.as_ref().unwrap()[0].header.body.is_empty()
    );
    let reply = finish(&mut svc);
    assert!(reply.len() == 1 && has_signature(&reply[0], "") && reply[0].error_name.is_none());
    assert_eq!(reply[0].reply_serial, Some(icall.serial));
    svc.messages_flushed();
    assert!(
        fake.0.lock().unwrap().installed.contains(ID) && fake.0.lock().unwrap().uploads.is_empty()
    );
    for member in ["GetDesktopEntry", "GetIcon"] {
        assert!(dispatch(
            &mut svc,
            &method(member, vec![Value::Str(ID.into())], OWNER),
            &mut used
        )
        .is_empty());
        let r = finish(&mut svc);
        assert_eq!((r.len(), r[0].error_name.as_ref()), (1, None));
        if member == "GetDesktopEntry" {
            assert!(
                has_signature(&r[0], "s")
                    && r[0].body[0] == Value::Str(String::from_utf8(entry()).unwrap())
            );
        } else {
            assert!(
                has_signature(&r[0], "vsu")
                    && r[0].body
                        == vec![
                            icon_value(png(wire::MAX_CHUNK_BYTES + 41)),
                            Value::Str("png".into()),
                            Value::Uint32(32)
                        ]
            );
        }
        assert!(fake.0.lock().unwrap().downloads.is_empty());
        svc.messages_flushed();
    }
    let offsets: Vec<_> = fake
        .calls()
        .iter()
        .filter_map(|(e, _)| {
            if let Call::ReadBlob { offset, .. } = e.call {
                Some(offset)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(offsets, vec![0, 8192, 0, 8192]);

    for fault in [
        Fault::UploadOffset,
        Fault::Malformed,
        Fault::BadToken,
        Fault::WrongReply,
    ] {
        let (mut svc, fake, mut used) = fixture();
        fake.fault(fault);
        dispatch(&mut svc, &prepare_default(OWNER), &mut used);
        let msgs = finish(&mut svc);
        assert_eq!((msgs.len(), &msgs[0].body[0]), (1, &Value::Uint32(2)));
        svc.cleanup.advance();
        assert!(fake.0.lock().unwrap().approvals.is_empty());
        if matches!(fault, Fault::UploadOffset | Fault::BadToken) {
            assert!(fake.0.lock().unwrap().uploads.is_empty());
        }
    }
    for fault in [
        Fault::BlobOffset,
        Fault::EmptyBlob,
        Fault::EarlyDone,
        Fault::LongBlob,
    ] {
        let (mut svc, fake, mut used) = fixture();
        fake.fault(fault);
        dispatch(
            &mut svc,
            &method("GetDesktopEntry", vec![Value::Str(ID.into())], OWNER),
            &mut used,
        );
        let msgs = finish(&mut svc);
        assert!(
            msgs.len() == 1
                && msgs[0].error_name.is_some()
                && fake.0.lock().unwrap().downloads.is_empty()
        );
        assert!(fake
            .calls()
            .iter()
            .any(|(e, _)| matches!(e.call, Call::ReleaseBlob { .. })));
    }
}

#[test]
fn dynamic_launcher_cancel_owner_loss_watches_and_worker_permits() {
    // Cancel/Close across queued, completed, prepare-race, and upload-race phases.
    for phase in 0..3 {
        let (mut svc, fake, mut used) = fixture();
        dispatch(&mut svc, &prepare_default(OWNER), &mut used);
        let key = svc.requests[HANDLE];
        if phase == 1 {
            svc.advance();
        }
        if phase == 2 {
            fake.0.lock().unwrap().cancel_prepare = Some(svc.pending[&key].cancelled.clone());
        } else {
            let reply = assert_owner_only_close(
                |m| svc.handle(m, Some(PID), &mut used, &BTreeSet::new()),
                HANDLE,
                REQUEST_INTERFACE,
                OWNER,
                OTHER,
                NOT_ALLOWED,
            );
            assert!(has_signature(&reply[0], ""));
        }
        svc.advance();
        assert!(svc.poll().is_empty());
        svc.cleanup.advance();
        assert!(
            fake.0.lock().unwrap().approvals.is_empty()
                && fake.0.lock().unwrap().uploads.is_empty()
        );
        assert!(fake.calls().iter().any(|(e, _)| matches!(&e.call, Call::CancelRequest { request_handle } if request_handle == HANDLE)));
        if phase == 0 {
            assert!(!fake
                .calls()
                .iter()
                .any(|(e, _)| matches!(e.call, Call::PrepareInstall { .. })));
        }
    }
    let (mut svc, fake, mut used) = fixture();
    dispatch(&mut svc, &prepare_default(OWNER), &mut used);
    let key = svc.requests[HANDLE];
    fake.0.lock().unwrap().cancel_upload = Some(svc.pending[&key].cancelled.clone());
    svc.advance();
    assert!(svc.poll().is_empty());
    svc.cleanup.advance();
    assert!(
        fake.0.lock().unwrap().uploads.is_empty()
            && !fake
                .calls()
                .iter()
                .any(|(e, _)| matches!(e.call, Call::PrepareInstall { .. }))
    );

    // Owner loss isolates senders, preserves committed installs, and withdraws unflushed approvals.
    let (mut svc, fake, mut used) = fixture();
    dispatch(&mut svc, &prepare_default(OWNER), &mut used);
    dispatch(&mut svc, &prepare_default(OTHER), &mut used);
    svc.sender_disconnected(OWNER);
    let msgs = finish(&mut svc);
    assert_eq!(
        (msgs.len(), msgs[0].destination.as_deref()),
        (1, Some(OTHER))
    );
    svc.messages_flushed();
    assert!(fake
        .0
        .lock()
        .unwrap()
        .closed_watches
        .contains(&(svc.epoch.clone(), OWNER.into())));
    assert!(
        !fake
            .calls()
            .iter()
            .any(|(e, _)| matches!(e.call, Call::OwnerLost))
            && fake.0.lock().unwrap().approvals.len() == 1
    );
    dispatch(&mut svc, &install(OWNER), &mut used);
    assert_error_reply(&finish(&mut svc), NOT_ALLOWED);
    svc.messages_flushed();
    fake.fault(Fault::InstallUncertain);
    dispatch(&mut svc, &install(OTHER), &mut used);
    svc.advance();
    let res = svc.poll();
    assert!(
        res.len() == 1
            && res[0].body[0]
                .as_str()
                .unwrap()
                .contains("could not be confirmed")
    );
    svc.sender_disconnected(OTHER);
    svc.cleanup.advance();
    assert!(
        fake.0.lock().unwrap().installed.contains(ID)
            && !fake
                .calls()
                .iter()
                .any(|(e, _)| matches!(e.call, Call::Uninstall { .. }))
    );

    // Worker permits cover completed & unflushed answers; watch budget & protocol transitions.
    let (mut svc, fake, mut used) = fixture();
    for _ in 0..portal::MAX_PORTAL_REQUESTS {
        assert!(dispatch(
            &mut svc,
            &method("GetIcon", vec![Value::Str(ID.into())], OWNER),
            &mut used
        )
        .is_empty());
    }
    let overflow = method("GetIcon", vec![Value::Str(ID.into())], OWNER);
    assert_error_reply(&dispatch(&mut svc, &overflow, &mut used), NOT_ALLOWED);
    svc.advance();
    assert_eq!(
        (svc.workers.load(Ordering::Acquire), svc.poll().len()),
        (portal::MAX_PORTAL_REQUESTS, portal::MAX_PORTAL_REQUESTS)
    );
    assert_error_reply(&dispatch(&mut svc, &overflow, &mut used), NOT_ALLOWED);
    svc.messages_flushed();
    assert_eq!(svc.workers.load(Ordering::Acquire), 0);
    assert!(svc.owners[OWNER]
        .watch
        .receive(&Reply::Released.encode().unwrap())
        .is_err());
    assert!(
        svc.poll().is_empty()
            && svc.wait_duration().is_none()
            && dispatch(&mut svc, &overflow, &mut used).is_empty()
    );
    finish(&mut svc);
    svc.messages_flushed();
    svc.disconnect();
    svc.cleanup.advance();
    assert!(svc.wait_duration().is_none() && fake.0.lock().unwrap().downloads.is_empty());

    // Refused cleanup revokes revalidating watch; retired watch refusal preserves reason; stopped watch cancels.
    let (mut svc, fake, mut used) = fixture();
    grant(&mut svc, &mut used, OWNER);
    let watch = svc.owners[OWNER].watch.clone();
    watch
        .receive(&Reply::OwnerRevalidating.encode().unwrap())
        .unwrap();
    let mut ctx = watch.context.clone();
    ctx.watch = Some(watch.clone());
    fake.0.lock().unwrap().installed.insert(ID.into());
    fake.fault(Fault::CleanupRefused);
    ctx.cleanup(Call::CancelRequest {
        request_handle: HANDLE.into(),
    });
    assert!(watch.cancelled.load(Ordering::Acquire) && watch.stop.is_raised());
    let server = fake.0.lock().unwrap();
    assert!(
        server.approvals.is_empty()
            && server.closed_watches.len() == 1
            && server.installed.contains(ID)
            && !server
                .calls
                .iter()
                .any(|(e, _)| matches!(e.call, Call::OwnerLost))
    );
    drop(server);

    let (mut svc, fake, mut used) = fixture();
    assert!(dispatch(
        &mut svc,
        &method("GetDesktopEntry", vec![Value::Str(ID.into())], OWNER),
        &mut used
    )
    .is_empty());
    let watch = svc.owners[OWNER].watch.clone();
    watch.set(WatchStatus::Pending);
    assert!(watch
        .receive(
            &Reply::Refused {
                reason: Failure::NotAllowed
            }
            .encode()
            .unwrap()
        )
        .is_err());
    assert!(
        svc.poll().is_empty() && svc.owners.is_empty() && watch.cancelled.load(Ordering::Acquire)
    );
    assert_error_reply(&finish(&mut svc), NOT_ALLOWED);
    assert_eq!(fake.calls().len(), 1);
    assert!(matches!(
        watch.wait(&AtomicBool::new(true)),
        Err(Failure::Cancelled)
    ));
    svc.messages_flushed();

    let (mut svc, fake, mut used) = fixture();
    dispatch(
        &mut svc,
        &method("GetDesktopEntry", vec![Value::Str(ID.into())], OWNER),
        &mut used,
    );
    svc.owners[OWNER].watch.stop();
    assert!(matches!(
        svc.owners[OWNER].watch.wait(&AtomicBool::new(false)),
        Err(Failure::Cancelled)
    ));
    assert!(finish(&mut svc)[0].error_name.is_some() && fake.calls().len() == 1);

    // Unflushed approval cleanup, cross-epoch isolation, revalidation ready/duplicate/malformed packets, and MAX_OWNER_WATCHES.
    let (mut svc, fake, mut used) = fixture();
    dispatch(&mut svc, &prepare_default(OWNER), &mut used);
    assert_eq!(finish(&mut svc).len(), 1);
    assert!(fake.0.lock().unwrap().approvals.len() == 1 && svc.cleanup.jobs.get().is_none());
    svc.sender_disconnected(OWNER);
    assert!(svc.cleanup.jobs.get().is_some() && svc.cleanup.pending.load(Ordering::Acquire) == 1);
    svc.cleanup.advance();
    assert!(
        svc.cleanup.pending.load(Ordering::Acquire) == 0
            && fake.0.lock().unwrap().approvals.is_empty()
            && svc.workers.load(Ordering::Acquire) == 0
            && svc.wait_duration().is_none()
    );

    let (mut first, fake, mut used) = fixture();
    grant(&mut first, &mut used, OWNER);
    let mut second = DynamicLaunchers::with_transport(fake.clone(), 3, true);
    second.epoch = "second_epoch".into();
    assert!(dispatch(&mut second, &install(OWNER), &mut BTreeSet::new()).is_empty());
    assert_error_reply(&finish(&mut second), NOT_ALLOWED);
    assert_eq!(fake.0.lock().unwrap().approvals.len(), 1);
    first.disconnect();
    first.cleanup.advance();

    let (mut svc, fake, mut used) = fixture();
    dispatch(&mut svc, &prepare_default(OWNER), &mut used);
    let watch = svc.owners[OWNER].watch.clone();
    assert!(
        watch
            .receive(&Reply::OwnerRevalidating.encode().unwrap())
            .is_ok()
            && matches!(watch.status(), WatchStatus::Pending)
            && completion_ready(&svc)
    );
    assert!(!fake
        .calls()
        .iter()
        .any(|(e, _)| matches!(e.call, Call::PrepareInstall { .. })));
    assert!(
        watch
            .receive(&Reply::OwnerWatching.encode().unwrap())
            .is_ok()
            && matches!(watch.status(), WatchStatus::Ready)
    );
    assert_eq!(finish(&mut svc).len(), 1);
    svc.messages_flushed();
    svc.disconnect();
    svc.cleanup.advance();

    for bad_packet in [
        Reply::OwnerWatching.encode().unwrap(),
        b"malformed watch packet".to_vec(),
    ] {
        let (mut svc, fake, mut used) = fixture();
        dispatch(&mut svc, &prepare_default(OWNER), &mut used);
        assert!(svc.owners[OWNER].watch.receive(&bad_packet).is_err());
        assert_eq!(finish(&mut svc)[0].body[0], Value::Uint32(2));
        svc.messages_flushed();
        svc.cleanup.advance();
        assert!(svc.owners.is_empty() && fake.0.lock().unwrap().approvals.is_empty());
    }

    let (mut svc, _fake, mut used) = fixture();
    for sender in [":1.60", ":1.61", ":1.62", ":1.63"] {
        assert!(dispatch(
            &mut svc,
            &method("GetIcon", vec![Value::Str(ID.into())], sender),
            &mut used
        )
        .is_empty());
    }
    assert!(dispatch(
        &mut svc,
        &method("GetIcon", vec![Value::Str(ID.into())], ":1.64"),
        &mut used
    )[0]
    .error_name
    .is_some());
    assert_eq!(svc.watches.load(Ordering::Acquire), MAX_OWNER_WATCHES);
    assert_eq!(svc.workers.load(Ordering::Acquire), MAX_OWNER_WATCHES);
    svc.disconnect();
    finish(&mut svc);
    svc.cleanup.advance();
    assert_eq!(svc.wait_duration(), None);
}

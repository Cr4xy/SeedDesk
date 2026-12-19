//! Synthetic broker facts exercise generation policy only. Native socket,
//! image and file-view authentication have their controlled peer fixtures.
use super::super::super::portal_test_support::{auth_image, proc_ref, service_origin};
use super::*;
use crate::portal_dbus::email_compose::{
    custody::SessionTemporary,
    publication::{Fence, Result as Delivery},
};
use std::{
    fs::{self, File},
    os::unix::ffi::OsStrExt,
};

fn source(tok: &str) -> Source {
    Source {
        application: "test-caller".into(),
        principal: None,
        instance: DesktopApplicationInstance::Launch { serial: 7 },
        origin: service_origin(
            (20, 200),
            Some((30, 300)),
            Some("test-caller"),
            Default::default(),
        ),
        bus: DelegatedProcessIdentity {
            pid: 40,
            start_ticks: 400,
        },
        sender: ":1.9".into(),
        handle: format!("/org/freedesktop/portal/desktop/request/1_9/{tok}"),
    }
}
fn req() -> Request {
    Request {
        fields: Fields {
            subject: Some("Opaque {subject}".into()),
            body: Some("Body: % & Grüße\n$(literal)".into()),
            ..Default::default()
        },
        attachments: 0,
        parent_name: "wayland:parent".into(),
        parent_window: Some(10),
        activation_token: Some("opaque-token".into()),
    }
}
fn target() -> Target {
    Target {
        desktop_id: "Org.Composer".into(),
        launcher_id: super::super::super::constants::DESKTOP_ENTRY_NATIVE_PAYLOAD_APPLICATION_ID
            .into(),
        declaration: seeddesk_core::launch_image::LaunchImageDeclaration {
            source_key: "compose-test:Org.Composer".into(),
            expected: ExpectedImage::System {
                executable: "/usr/bin/true".into(),
                revision: Some("1".repeat(64).parse().unwrap()),
            },
        },
        recipe: "2".repeat(64).parse().unwrap(),
        device: 9,
        inode: 10,
    }
}
fn env(r: &Request, d: &Draft) -> Envelope {
    let uris: Vec<_> = d
        .staged
        .as_ref()
        .map(|m| {
            m.paths()
                .iter()
                .map(|p| crate::program::file_uri(p.as_os_str().as_bytes()))
                .collect()
        })
        .unwrap_or_default();
    let uri = r.fields.mailto_for_transport(&uris, 32 * 1024).unwrap();
    let parameters = crate::native_application_payload::Payload::new(vec![
        b"--compose".to_vec(),
        uri.into_bytes(),
    ])
    .unwrap()
    .parameters()
    .unwrap();
    let mut e = Envelope {
        target: d.target.clone(),
        parameters,
    };
    e.bind_view(None).unwrap();
    e
}
fn draft() -> Draft {
    let base = Draft {
        target: target(),
        staged: None,
        envelope_digest: [0; 32],
    };
    Draft::from_envelope(&env(&req(), &base), None).unwrap()
}
fn image() -> AuthenticatedImage {
    let t = target();
    auth_image(
        t.declaration.source_key,
        "1".repeat(64).parse().unwrap(),
        Some(t.recipe),
        9,
        10,
        (60, 600),
    )
}
fn restored(a: &Authority) -> Authority {
    let r: Authority = serde_json::from_slice(&serde_json::to_vec(a).unwrap()).unwrap();
    r.validate().unwrap();
    r
}

#[test]
fn composition_authority_binding_bounds_and_dispatch() {
    use crate::application_handoff::Outcome as HO;

    let (owner, r, d) = (source("scope"), req(), draft());
    let mut a = Authority::default();
    assert_eq!(a.begin(owner.clone(), r.clone(), [1; 16]).unwrap(), [1; 16]);
    assert_eq!(a.begin(owner.clone(), r.clone(), [2; 16]).unwrap(), [1; 16]);
    let b = a.binding(&owner, [1; 16], &d).unwrap();
    let (mut oo, mut od) = (owner.clone(), d.clone());
    oo.bus.start_ticks += 1;
    od.target.recipe = "3".repeat(64).parse().unwrap();
    let mut o = Authority::default();
    o.begin(oo.clone(), r.clone(), [1; 16]).unwrap();
    assert!(
        o.binding(&oo, [1; 16], &od).unwrap() != b
            && !a.cancel(&oo, [1; 16])
            && a.receipt(&oo, [1; 16]).is_none()
    );
    let mut foreign = owner;
    foreign.sender = ":1.10".into();
    assert!(
        Authority::default().begin(foreign, r, [3; 16]).is_err()
            && !format!("{a:?}").contains("subject")
    );

    // Cancelled workers keep admission slots across reload until worker_finished/helper_ended.
    let mut a = Authority::default();
    for i in 0..MAX_OPERATIONS {
        let o = source(&format!("r_{i}"));
        let id = ((i + 1) as u128).to_be_bytes();
        a.begin(o.clone(), req(), id).unwrap();
        assert!(a.cancel(&o, id) && matches!(a.dispatch(&o, id), Dispatch::Refused));
    }
    assert!(a.begin(source("over"), req(), [99; 16]).is_err());
    let mut a = restored(&a);
    let mut wrong = source("r_0").helper();
    wrong.start_ticks += 1;
    a.helper_ended(wrong);
    assert!(a.begin(source("over"), req(), [99; 16]).is_err());
    assert!(a.worker_finished(&source("r_0"), 1u128.to_be_bytes()));
    a.begin(source("over"), req(), [99; 16]).unwrap();
    a.helper_ended(source("r_0").helper());
    assert!(a.operations.is_empty());

    // Prepared freeze, dispatch checkpoint, single-launch, preflight, observe, and >64 KiB JSON payload.
    let (owner, r, e) = (source("dispatch"), req(), env(&req(), &d));
    let mut a = Authority::default();
    a.begin(owner.clone(), r.clone(), [5; 16]).unwrap();
    let pb = a.prepared(&owner, [5; 16], d.clone(), e.clone()).unwrap();
    assert_eq!(
        a.prepared(&owner, [5; 16], d.clone(), e.clone()).unwrap(),
        pb
    );
    a = restored(&a);
    assert_eq!(a.prepared_binding(&owner, [5; 16]), Some(pb));
    let mut bad_e = e.clone();
    bad_e.target.inode += 1;
    assert!(a.prepared(&owner, [5; 16], d.clone(), bad_e).is_err());
    assert!(matches!(a.dispatch(&owner, [5; 16]), Dispatch::Refused));
    a.ready(&owner, [5; 16], d.clone(), e.clone(), None)
        .unwrap();
    let cp = a.clone();
    assert!(matches!(a.dispatch(&owner, [5; 16]), Dispatch::First(_)));
    a = cp;
    let (inst, h, img) = (
        DesktopApplicationInstance::Launch { serial: 80 },
        proc_ref(50, 500),
        image(),
    );
    assert!(!a.admit_recipient([5; 16], inst, h, &img));
    assert!(matches!(a.dispatch(&owner, [5; 16]), Dispatch::First(x) if x.as_ref() == &e));
    assert!(a.admit_recipient([5; 16], inst, h, &img));
    let mut a = restored(&a);
    assert!(matches!(
        a.dispatch(&owner, [5; 16]),
        Dispatch::Receipt(None)
    ));
    assert!(!a.admit_recipient([5; 16], inst, proc_ref(50, 501), &img));
    assert!(!a.observe(&owner, [5; 16], inst, h, &img, HO::Acknowledged));
    a.cancel(&owner, [5; 16]);
    assert!(a.observe(&owner, [5; 16], inst, h, &img, HO::ExecAccepted));
    assert_eq!(
        a.receipt(&owner, [5; 16]),
        Some(Some(Outcome::Acknowledged))
    );
    let mut a = restored(&a);
    assert!(matches!(
        a.dispatch(&owner, [5; 16]),
        Dispatch::Receipt(Some(Outcome::Acknowledged))
    ));
    assert!(!a.observe(
        &owner,
        [5; 16],
        DesktopApplicationInstance::Launch { serial: 99 },
        h,
        &img,
        HO::ExecAccepted
    ));
    assert!(!a.observe(&owner, [5; 16], inst, h, &img, HO::Unconfirmed));
    assert!(
        !a.worker_finished(&owner, [9; 16])
            && a.worker_finished(&owner, [5; 16])
            && a.issued.is_empty()
    );

    let mut dt = target();
    dt.launcher_id = super::super::super::constants::DESKTOP_ENTRY_DBUS_OPEN_APPLICATION_ID.into();
    let uri = req().fields.mailto_for_transport(&[], 32 * 1024).unwrap();
    let mut dp = crate::dbus_activation_payload::launch_parameters(
        &crate::dbus_activation_payload::ActivationPayload {
            call: crate::dbus_activation_payload::ActivationCall::Open { uris: vec![uri] },
        },
    )
    .unwrap();
    dp.insert(
        crate::application_open::PARAMETER.into(),
        crate::application_open::Identity::new("Org.Composer", None)
            .unwrap()
            .encode()
            .unwrap(),
    );
    let de = Envelope {
        target: dt,
        parameters: dp,
    };
    let dd = Draft::from_envelope(&de, None).unwrap();
    validate_envelope(&de, &req(), &dd).unwrap();
}

#[test]
fn ended_compositions_leave_no_history() {
    let mut a = Authority::default();
    for (i, tok) in ["h_0", "h_1", "h_2"].into_iter().enumerate() {
        a.begin(source(tok), req(), [i as u8 + 1; 16]).unwrap();
    }
    let mut other = source("other");
    other.origin.peer.start_ticks += 1;
    a.begin(other.clone(), req(), [9; 16]).unwrap();
    assert!(a.worker_finished(&source("h_0"), [1; 16]));
    assert_eq!(a.issued.len(), 3);
    a.helper_ended(source("x").helper());
    assert_eq!(a.issued.len(), 1);
    assert!(a.worker_finished(&other, [9; 16]));
    assert!(a.issued.is_empty() && a.operations.is_empty());

    for i in 0..1_000u32 {
        let o = source(&format!("round_{i}"));
        let id = (u128::from(i) + 1).to_be_bytes();
        a.begin(o.clone(), req(), id).unwrap();
        assert!(a.worker_finished(&o, id));
    }
    assert!(a.operations.is_empty() && a.issued.is_empty());

    // A leftover digest handed over by an older generation is accepted and
    // dropped at the next operation end.
    let live = source("live");
    let mut a = Authority::default();
    a.begin(live.clone(), req(), [3; 16]).unwrap();
    a.begin(source("ending"), req(), [4; 16]).unwrap();
    a.issued.insert([7; 32]);
    let mut a = restored(&a);
    assert!(a.issued.contains(&[7; 32]));
    assert!(a.worker_finished(&source("ending"), [4; 16]));
    assert_eq!(a.issued.len(), 1);
    assert!(!a.issued.contains(&[7; 32]));

    let value = serde_json::to_value(&a).unwrap();
    let mut keys: Vec<&str> = value
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    assert_eq!(keys, ["issued", "operations"]);
    assert!(a.operations.len() == 1 && a.operations[0].source == live);
}

#[test]
fn composition_custody_binds_staged_objects_and_survives_close() {
    let (root, inputs) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let input = inputs
        .path()
        .join(std::ffi::OsStr::from_bytes(b"raw\xff &%.bin"));
    let content = b"exact bytes\0\xff";
    seeddesk_atomic_file::write(&input, content).unwrap();
    let owner = source("attachments");
    let mut r = req();
    r.attachments = 2;
    let helper = SessionTemporary::for_fixture(root.path()).unwrap();
    let fd: std::os::fd::OwnedFd = File::open(&input).unwrap().into();
    let batch = helper
        .stage(vec![fd.try_clone().unwrap(), fd], || false)
        .unwrap();
    let base = Draft {
        target: target(),
        staged: batch.manifest().unwrap(),
        envelope_digest: [0; 32],
    };
    let d = Draft::from_envelope(&env(&r, &base), base.staged.clone()).unwrap();
    let mut a = Authority::default();
    a.begin(owner.clone(), r.clone(), [1; 16]).unwrap();
    let binding = a.binding(&owner, [1; 16], &d).unwrap();
    let fence = Fence::default();
    let custody = helper.prepare(batch, binding, fence.clone()).unwrap();
    let paths = helper.verify(custody.receipt()).unwrap();
    assert!(a
        .ready(&owner, [1; 16], d.clone(), env(&r, &d), None)
        .is_err());
    a.begin(owner.clone(), r.clone(), [2; 16]).unwrap();
    assert!(a
        .ready(
            &owner,
            [2; 16],
            d.clone(),
            env(&r, &d),
            Some(custody.receipt().clone()),
        )
        .is_err());
    a.cancel(&owner, [2; 16]);
    a.ready(
        &owner,
        [1; 16],
        d.clone(),
        env(&r, &d),
        Some(custody.receipt().clone()),
    )
    .unwrap();
    let _ = restored(&a);
    let Dispatch::First(actual) = a.dispatch(&owner, [1; 16]) else {
        panic!()
    };
    let key = super::super::super::constants::NATIVE_IDENTITY_PARAMETER;
    let view: serde_json::Value = serde_json::from_slice(&actual.parameters[key]).unwrap();
    assert_eq!(
        view["file_view"],
        serde_json::to_value(custody.receipt().file_view().unwrap()).unwrap()
    );
    fence.begin().unwrap().finish(Delivery::Unconfirmed);
    a.cancel(&owner, [1; 16]);
    fence.close();
    drop((custody, inputs, helper));
    let mut a = restored(&a);
    assert!(
        matches!(a.dispatch(&owner, [1; 16]), Dispatch::Receipt(None))
            && a.worker_finished(&owner, [1; 16])
    );
    for path in &paths {
        assert_eq!(fs::read(path).unwrap(), content);
    }
}

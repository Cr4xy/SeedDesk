use super::super::portal_test_support::{
    auth_image, bundled_spec, copy_native, exec_lease, exec_request, portal_action,
    prepared_receipt,
};
use super::*;
use crate::notification_portal::lifetime::ActivationBinding;
use seeddesk_core::{
    dbus::Value,
    desktop_protocol::{ApplicationLauncher, ApplicationValue, MAX_EXECUTABLE_LEASE_MICROS},
    launch_image::{AuthenticatedImage, MAX_IMAGE_BYTES},
};
use std::{
    io::Write,
    os::{
        fd::AsRawFd,
        unix::fs::{FileExt, PermissionsExt},
    },
    path::PathBuf,
};

const NOW: u64 = 100;

fn spec() -> ApplicationSpec {
    bundled_spec("reader", Vec::new())
}

fn receipt(path: &std::path::Path) -> PreparedExecutable {
    prepared_receipt(
        path,
        exec_request('1'),
        exec_lease('1', 1),
        "reader",
        NOW + 1000,
    )
}

fn prepare(spec: ApplicationSpec, rec: PreparedExecutable) -> Result<PreparedRegisteredSource> {
    let (req, lease) = (rec.request, rec.reference.clone());
    prepare_registered_source(spec, rec, req, &lease, NOW)
}

fn image(p: &PreparedRegisteredSource) -> AuthenticatedImage {
    let m = p.file().metadata().unwrap();
    auth_image(
        p.declaration().source_key.clone(),
        p.revision().clone(),
        Some(application_recipe_revision(p.spec()).unwrap()),
        m.dev(),
        m.ino(),
        (1, 1),
    )
}

fn binding(p: &PreparedRegisteredSource) -> ActivationBinding {
    p.current_source().binding(&image(p)).unwrap()
}

fn fixture(name: &str) -> (tempfile::TempDir, PathBuf, PreparedExecutable) {
    let root = tempfile::tempdir().unwrap();
    let path = copy_native(root.path(), name);
    let rec = receipt(&path);
    (root, path, rec)
}

#[test]
fn registered_source_retention_fingerprint_and_activation_invariants() {
    let (root, path, rec) = fixture("image");
    let prep = prepare(spec(), rec.clone()).unwrap();
    let meta = prep.file().metadata().unwrap();
    assert_eq!(
        (meta.dev(), meta.ino()),
        (rec.source.device, rec.source.inode)
    );
    unsafe {
        let fd = prep.file().as_raw_fd();
        assert_ne!(libc::fcntl(fd, libc::F_GETFD) & libc::FD_CLOEXEC, 0);
        let fl = libc::fcntl(fd, libc::F_GETFL);
        assert_eq!(fl & libc::O_ACCMODE, libc::O_RDONLY);
        assert_ne!(fl & libc::O_NONBLOCK, 0);
    }
    assert_eq!(prep.current_source().source_key(), "catalog:reader");
    assert_eq!(
        prep.declaration().expected,
        ExpectedImage::Registered {
            application_id: "reader".into(),
            revision: Some(prep.revision().clone())
        }
    );
    let orig = binding(&prep);
    let (mut before, mut after) = ([0; 64], [0; 64]);
    prep.file().read_exact_at(&mut before, 0).unwrap();
    let copy = copy_native(root.path(), "copy");
    fs::remove_file(&path).unwrap();
    prep.file().read_exact_at(&mut after, 0).unwrap();
    assert_eq!(before, after);

    // Stable across copy/lease/build_id; sensitive to appended bytes & wrapper edits.
    let mut new_rec = receipt(&copy);
    (new_rec.request, new_rec.reference, new_rec.source.build_id) =
        (exec_request('2'), exec_lease('2', 9), "rebuild".into());
    let copied = prepare(spec(), new_rec).unwrap();
    assert!(copied.current_source().accepts_retained_binding(&orig));
    OpenOptions::new()
        .append(true)
        .open(&copy)
        .unwrap()
        .write_all(&[0x5a])
        .unwrap();
    assert!(!prepare(spec(), receipt(&copy))
        .unwrap()
        .current_source()
        .accepts_retained_binding(&orig));

    let base = prepare(spec(), receipt(&copy)).unwrap();
    let mut alt_spec = spec();
    alt_spec.launcher = Some(ApplicationLauncher {
        source: ApplicationSource::Bundled {
            artifact: "wrapper".into(),
        },
        arguments: vec!["--one".into()],
    });
    let wrapped = prepare(alt_spec, receipt(&copy)).unwrap();
    assert!(
        !wrapped
            .current_source()
            .accepts_retained_binding(&binding(&base))
            && wrapped.current_source().binding(&image(&base)).is_none()
    );

    // Activation classification: default, directed signals, and rejected app./invalid names.
    assert_eq!(
        prep.activation(None).unwrap(),
        RegisteredActivation::PlainRegisteredDefault
    );
    assert_eq!(
        prep.activation(Some(&portal_action("win.open", Some(Value::Uint32(0)))))
            .unwrap(),
        RegisteredActivation::DirectedSignal
    );
    for bad in ["app.open", "app.", "", "bad\nname"] {
        assert!(prep.activation(Some(&portal_action(bad, None))).is_err());
    }
}

#[test]
fn registered_source_receipt_image_recipe_and_error_refusals() {
    let (root, path, rec) = fixture("private-image-name");
    for field in 0..9 {
        let mut bad = rec.clone();
        match field {
            0 => bad.request = exec_request('2'),
            1 => bad.reference.serial += 1,
            2 => bad.reference.session = "2".repeat(32),
            3 => bad.application_id = "other".into(),
            4 => bad.source.device += 1,
            5 => bad.source.inode += 1,
            6 => bad.result = PreparedExecutableState::Dispatched,
            7 => bad.expires_monotonic_micros = NOW,
            _ => bad.expires_monotonic_micros = NOW + MAX_EXECUTABLE_LEASE_MICROS + 1,
        }
        assert!(prepare_registered_source(spec(), bad, rec.request, &rec.reference, NOW).is_err());
    }

    // Path, symlink, dir, script, non-exec, oversized, and renamed-inode images fail.
    let bad_path = |p: &std::path::Path| {
        let mut bad = rec.clone();
        bad.result = PreparedExecutableState::Prepared {
            path: p.to_str().unwrap().into(),
        };
        if p.is_absolute() {
            let m = fs::metadata(p).unwrap();
            (bad.source.device, bad.source.inode) = (m.dev(), m.ino());
        }
        assert!(prepare(spec(), bad).is_err());
    };
    let link = root.path().join("symlink");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    let script = root.path().join("script");
    seeddesk_atomic_file::write(&script, b"#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    for p in [
        PathBuf::from("relative"),
        link,
        root.path().to_owned(),
        script,
    ] {
        bad_path(&p);
    }
    let non_exec = copy_native(root.path(), "non-exec");
    let mode = fs::metadata(&non_exec).unwrap().mode();
    fs::set_permissions(&non_exec, fs::Permissions::from_mode(mode & !0o111)).unwrap();
    bad_path(&non_exec);
    let oversized = copy_native(root.path(), "oversized");
    OpenOptions::new()
        .write(true)
        .open(&oversized)
        .unwrap()
        .set_len(MAX_IMAGE_BYTES + 1)
        .unwrap();
    bad_path(&oversized);

    // System, generic, oversized, and invalid specs fail; errors stay bounded and content-free.
    let _: &ExecutableSourceIdentity = &rec.source;
    let generic = [
        DESKTOP_ENTRY_APPLICATION_ID,
        DESKTOP_ENTRY_DBUS_APPLICATION_ID,
        DESKTOP_ENTRY_DBUS_PAYLOAD_APPLICATION_ID,
        AUTOSTART_APPLICATION_ID,
        FILE_OPENER_APPLICATION_ID,
        SEEDTERM_APPLICATION_ID,
    ];
    let (mut sys, mut gen_s, mut gen_r) = (spec(), spec(), rec.clone());
    sys.source = ApplicationSource::System {
        executable: "/usr/bin/true".into(),
    };
    (gen_s.id, gen_r.application_id) = (generic[0].into(), generic[0].into());
    assert!(prepare(sys, rec.clone()).is_err() && prepare(gen_s, gen_r).is_err());
    let mut big = spec();
    for i in 0..64 {
        big.environment.insert(
            format!("R_{i}"),
            ApplicationValue::Literal {
                text: "x".repeat(4096),
            },
        );
    }
    validate_application_spec(&big).unwrap();
    let mut bad_id = spec();
    bad_id.id = "private-invalid\n".repeat(500);
    let err1 = format!("{:#}", prepare(bad_id, rec.clone()).err().unwrap());
    let repl = copy_native(root.path(), "repl");
    fs::rename(repl, &path).unwrap();
    assert!(
        prepare(big, rec.clone()).is_err()
            && err1.len() < 128
            && !err1.contains("private-invalid")
            && prepare(spec(), rec.clone()).is_err()
    );
    fs::remove_file(&path).unwrap();
    let err2 = format!("{:#}", prepare(spec(), rec).err().unwrap());
    let mut bytes = BoundedBytes::new(3);
    bytes.write_all(b"123").unwrap();
    assert!(
        err2.len() < 128 && !err2.contains("private-image-name") && bytes.write_all(b"4").is_err()
    );
}

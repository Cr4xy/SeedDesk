use super::*;
use crate::portal_dbus::email_compose::publication::Result as Delivery;
use std::{ffi::OsString, os::unix::ffi::OsStringExt};

fn temporary(path: &Path) -> SessionTemporary {
    // Fixture ownership is our TempDir, not a claim about a host session/mount.
    // Native disk policy is independently exercised by the shared GVfs tests.
    SessionTemporary::open_with(path, |_| Ok(())).unwrap()
}
fn binding() -> Binding {
    Binding {
        operation: [7; 16],
        context: [41; 32],
    }
}
fn source(root: &Path, name: &[u8], bytes: &[u8]) -> OwnedFd {
    let path = root.join(OsString::from_vec(name.to_vec()));
    seeddesk_atomic_file::write(&path, bytes).unwrap();
    File::open(path).unwrap().into()
}
fn empty(path: &Path) -> bool {
    fs::read_dir(path).unwrap().next().is_none()
}

#[test]
fn email_custody_lifecycle_delivery_retention_and_probe_contracts() {
    // Published custody survives source, helper, response, and close until session cleanup.
    let inputs = tempfile::tempdir().unwrap();
    let session = tempfile::tempdir().unwrap();
    let helper = temporary(session.path());
    let bytes = b"opaque\0attachment\xFF";
    let file = source(inputs.path(), b"raw &%\xFF.txt", bytes);
    let batch = helper
        .stage(vec![file.try_clone().unwrap(), file], || false)
        .unwrap();
    let fence = Fence::default();
    let custody = helper.prepare(batch, binding(), fence.clone()).unwrap();
    let receipt = custody.receipt().clone();
    assert_eq!(
        (receipt.bytes(), receipt.binding()),
        (2 * bytes.len() as u64, binding())
    );
    let paths = helper.verify(&receipt).unwrap();
    assert_eq!(paths.len(), 2);
    assert_ne!(paths[0], paths[1]);
    assert!(custody.uris()[0].ends_with("raw%20%26%25%FF.txt"));
    custody.revalidate().unwrap();
    drop(inputs);
    fence.begin().unwrap().finish(Delivery::Acknowledged);
    assert_eq!(fence.take_response(), Some(0));
    fence.close();
    drop(custody);
    drop(helper);
    let restored: Receipt = serde_json::from_slice(&serde_json::to_vec(&receipt).unwrap()).unwrap();
    let later = temporary(session.path());
    assert_eq!(later.verify(&restored).unwrap(), paths);
    for path in &paths {
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
    drop(later);
    drop(session);
    for path in paths {
        assert!(!path.exists());
    }

    // Only definite non-delivery removes custody; pending/unknown delivery retains it.
    for (delivery, retained) in [
        (None, false),
        (Some(Delivery::RefusedBeforeDelivery), false),
        (Some(Delivery::Acknowledged), true),
        (Some(Delivery::Unconfirmed), true),
    ] {
        let inputs = tempfile::tempdir().unwrap();
        let session = tempfile::tempdir().unwrap();
        let helper = temporary(session.path());
        let batch = helper
            .stage(vec![source(inputs.path(), b"file", b"bytes")], || false)
            .unwrap();
        let fence = Fence::default();
        let custody = helper.prepare(batch, binding(), fence.clone()).unwrap();
        let receipt = custody.receipt().clone();
        if let Some(result) = delivery {
            fence.begin().unwrap().finish(result);
        }
        fence.close();
        drop(custody);
        assert_eq!(
            (!empty(session.path()), helper.verify(&receipt).is_ok()),
            (retained, retained)
        );
        assert!(fence.begin().is_none());
    }
    let inputs = tempfile::tempdir().unwrap();
    let session = tempfile::tempdir().unwrap();
    let helper = temporary(session.path());
    let batch = helper
        .stage(vec![source(inputs.path(), b"file", b"bytes")], || false)
        .unwrap();
    let fence = Fence::default();
    let custody = helper.prepare(batch, binding(), fence.clone()).unwrap();
    let receipt = custody.receipt().clone();
    let ticket = fence.begin().unwrap();
    drop(custody);
    drop(ticket);
    assert_eq!(helper.verify(&receipt).unwrap().len(), 1);
    assert!(!fence.claim_rollback());

    // Custody probe requires exact binding, manifest, order, objects, and bytes.
    let inputs = tempfile::tempdir().unwrap();
    let session = tempfile::tempdir().unwrap();
    let helper = temporary(session.path());
    let batch = helper
        .stage(
            vec![
                source(inputs.path(), b"first", b"first bytes"),
                source(inputs.path(), b"second", b"second bytes"),
            ],
            || false,
        )
        .unwrap();
    let fence = Fence::default();
    let custody = helper.prepare(batch, binding(), fence.clone()).unwrap();
    let expected = custody.receipt().clone();
    let paths = helper.verify(&expected).unwrap();
    let mutations: [fn(&mut Receipt); 6] = [
        |r| r.binding.operation[0] ^= 1,
        |r| r.binding.context[0] ^= 1,
        |r| r.bytes += 1,
        |r| r.attachments.reverse(),
        |r| r.attachments[0].relative = b"0/../first".to_vec(),
        |r| {
            r.attachments.pop();
        },
    ];
    for mutate in mutations {
        let mut wrong = expected.clone();
        mutate(&mut wrong);
        assert!(matches!(helper.verify(&wrong), Err(Error::Changed)));
    }
    assert_eq!(helper.verify(&expected).unwrap(), paths);
    let manifest = session
        .path()
        .join(&expected.component)
        .join("receipt.json");
    fs::set_permissions(&manifest, fs::Permissions::from_mode(0o600)).unwrap();
    seeddesk_atomic_file::write(&manifest, vec![b' '; MAX_RECEIPT_BYTES as usize + 1]).unwrap();
    assert!(matches!(helper.verify(&expected), Err(Error::Changed)));
    assert_eq!(
        (fs::read(&paths[0]).unwrap(), fs::read(&paths[1]).unwrap()),
        (b"first bytes".to_vec(), b"second bytes".to_vec())
    );
    assert!(fence.begin().is_some());
}

#[test]
fn email_custody_rollback_changed_roots_and_inode_mutation_contracts() {
    // Rollback never walks replaced directories or unrecorded entries.
    let inputs = tempfile::tempdir().unwrap();
    let session = tempfile::tempdir().unwrap();
    let helper = temporary(session.path());
    let batch = helper
        .stage(
            vec![source(inputs.path(), b"owned", b"owned bytes")],
            || false,
        )
        .unwrap();
    let original = batch.directory.path().to_owned();
    let moved = session.path().join("moved");
    fs::rename(&original, &moved).unwrap();
    fs::create_dir(&original).unwrap();
    seeddesk_atomic_file::write(original.join("foreign"), b"leave alone").unwrap();
    drop(batch);
    assert_eq!(fs::read(original.join("foreign")).unwrap(), b"leave alone");
    assert_eq!(fs::read(moved.join("0/owned")).unwrap(), b"owned bytes");

    let batch = helper
        .stage(vec![source(inputs.path(), b"next", b"next bytes")], || {
            false
        })
        .unwrap();
    let attachment = batch.paths()[0].clone();
    let foreign = batch.directory.path().join("unrecorded");
    seeddesk_atomic_file::write(&foreign, b"also leave alone").unwrap();
    drop(batch);
    assert!(!attachment.exists());
    assert_eq!(fs::read(foreign).unwrap(), b"also leave alone");

    let root = tempfile::tempdir().unwrap();
    let session_dir = root.path().join("session");
    fs::create_dir(&session_dir).unwrap();
    let helper = temporary(&session_dir);
    let moved = root.path().join("moved");
    fs::rename(&session_dir, &moved).unwrap();
    fs::create_dir(&session_dir).unwrap();
    assert!(matches!(
        helper.stage(vec![source(inputs.path(), b"file", b"data")], || false),
        Err(Error::Changed)
    ));
    assert!(empty(&session_dir) && empty(&moved));
    assert!(matches!(
        SessionTemporary::open_with(&session_dir, |_| Err(Error::StorageUnavailable)),
        Err(Error::StorageUnavailable)
    ));
    assert!(empty(&session_dir));
    let other = temporary(&session_dir);
    let batch = other
        .stage(vec![source(inputs.path(), b"file", b"data")], || false)
        .unwrap();
    assert!(matches!(
        helper.prepare(batch, binding(), Fence::default()),
        Err(Error::Changed)
    ));
    assert!(empty(&session_dir));

    // Custody detects same-inode mutation before handoff.
    let session = tempfile::tempdir().unwrap();
    let helper = temporary(session.path());
    let batch = helper
        .stage(vec![source(inputs.path(), b"file", b"original")], || false)
        .unwrap();
    let custody = helper.prepare(batch, binding(), Fence::default()).unwrap();
    let receipt = custody.receipt().clone();
    let paths = helper.verify(&receipt).unwrap();
    let path = &paths[0];
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .write_all(b"modified")
        .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o400)).unwrap();
    let modified = u64::try_from(receipt.attachments[0].modified.0).unwrap() + 1;
    File::open(path)
        .unwrap()
        .set_times(
            std::fs::FileTimes::new()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(modified)),
        )
        .unwrap();
    assert!(matches!(custody.revalidate(), Err(Error::Changed)));
    assert!(matches!(helper.verify(&receipt), Err(Error::Changed)));
}

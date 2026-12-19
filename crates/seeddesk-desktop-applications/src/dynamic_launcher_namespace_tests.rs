use super::*;
use crate::dynamic_launcher::store::{InstallRequest, StoreError};
use std::fs;

const ID: &str = "org.example.Reader.shortcut.desktop";
const PNG: &[u8] = b"\x89PNG\r\n\x1a\nopaque snapshot";
fn id() -> InstallationId<'static> {
    InstallationId {
        owner: "owner",
        installation_key: "installation",
        app_id: "org.example.Reader",
        desktop_file_id: ID,
    }
}
fn install(
    store: &OwnedStore,
    expected: Option<&Revision>,
) -> Result<crate::dynamic_launcher::store::MutationReceipt, StoreError> {
    store.install(
        InstallRequest {
            id: id(),
            metadata: b"owned fixture",
            png: PNG,
            expected_revision: expected,
        },
        |_| {
            Ok::<_, std::io::Error>(
                "[Desktop Entry]\nType=Application\nName=Fixture\nExec=/usr/bin/true\n".into(),
            )
        },
    )
}
fn adopt(catalog: &program::TestCatalog, root: &Path) {
    catalog.publish(&root.join("applications"));
    assert!(!program::poll_catalog_prefetch());
}

#[test]
fn publication_requires_a_fresh_complete_same_scanner_snapshot() {
    let catalog = program::hold_test_catalog();
    let root = tempfile::tempdir().unwrap();
    let store = OwnedStore::open(root.path()).unwrap();
    adopt(&catalog, root.path());
    let snapshot = NamespaceSnapshot::capture(root.path(), ID, false).unwrap();
    assert!(snapshot.current());
    snapshot.verify_owned(&store, id(), None).unwrap();
    let pending = catalog.pending_refresh(&root.path().join("applications"));
    assert!(!snapshot.current());
    assert!(matches!(
        NamespaceSnapshot::capture(root.path(), ID, false),
        Err(Failure::Unavailable)
    ));
    pending.publish();
    assert!(!program::poll_catalog_prefetch());
    assert!(
        !snapshot.current(),
        "a later publication is not the captured scan"
    );
    assert!(NamespaceSnapshot::capture(root.path(), ID, false)
        .unwrap()
        .current());
}

#[test]
fn hidden_malformed_and_flattened_aliases_are_preserved_as_collisions() {
    let catalog = program::hold_test_catalog();
    let root = tempfile::tempdir().unwrap();
    let store = OwnedStore::open(root.path()).unwrap();
    let destination = root.path().join("applications").join(ID);
    for contents in [
        "not a desktop entry",
        "[Desktop Entry]\nType=Application\nName=Hidden\nExec=/usr/bin/true\nHidden=true\n",
        "[Desktop Entry]\nType=Application\nName=Unlisted\nExec=/usr/bin/true\nNoDisplay=true\n",
    ] {
        seeddesk_atomic_file::write(&destination, contents).unwrap();
        adopt(&catalog, root.path());
        assert!(matches!(
            NamespaceSnapshot::capture(root.path(), ID, false),
            Err(Failure::Conflict)
        ));
        assert_eq!(fs::read_to_string(&destination).unwrap(), contents);
    }
    fs::remove_file(&destination).unwrap();
    fs::create_dir(root.path().join("applications/org.example.Reader")).unwrap();
    seeddesk_atomic_file::write(
        root.path()
            .join("applications/org.example.Reader/shortcut.desktop"),
        "not parsed",
    )
    .unwrap();
    adopt(&catalog, root.path());
    assert!(matches!(
        NamespaceSnapshot::capture(root.path(), "org.example.Reader-shortcut.desktop", false),
        Err(Failure::Conflict)
    ));
    assert!(NamespaceSnapshot::capture(root.path(), ID, false).is_ok());
    let owned = install(&store, None).unwrap();
    let lower = tempfile::tempdir().unwrap();
    fs::create_dir(lower.path().join("applications")).unwrap();
    let lower_path = lower.path().join("applications").join(ID);
    let lower_bytes =
        "[Desktop Entry]\nType=Application\nName=Lower\nExec=/usr/bin/true\nNoDisplay=true\n";
    seeddesk_atomic_file::write(&lower_path, lower_bytes).unwrap();
    let roots = [
        root.path().join("applications"),
        lower.path().join("applications"),
    ];
    catalog.publish_with_context(&roots, &[PathBuf::from("/usr/bin")]);
    assert!(!program::poll_catalog_prefetch());
    assert!(
        matches!(
            NamespaceSnapshot::capture(root.path(), ID, true),
            Err(Failure::Conflict)
        ),
        "a losing lower entry is still collision evidence"
    );
    store.remove(id(), &owned.revision).unwrap();
    catalog.publish_with_context(&roots, &[PathBuf::from("/usr/bin")]);
    assert!(!program::poll_catalog_prefetch());
    assert_eq!(program::cached_entry_launch(ID).unwrap().name, "Lower");
    assert_eq!(fs::read_to_string(lower_path).unwrap(), lower_bytes);
}

#[test]
fn replacement_needs_exact_owned_revision_and_store_root_beyond_path_equality() {
    let catalog = program::hold_test_catalog();
    let root = tempfile::tempdir().unwrap();
    let store = OwnedStore::open(root.path()).unwrap();
    let first = install(&store, None).unwrap();
    adopt(&catalog, root.path());
    assert!(matches!(
        NamespaceSnapshot::capture(root.path(), ID, false),
        Err(Failure::Conflict)
    ));
    let snapshot = NamespaceSnapshot::capture(root.path(), ID, true).unwrap();
    snapshot
        .verify_owned(&store, id(), Some(&first.revision))
        .unwrap();
    assert!(snapshot.verify_owned(&store, id(), None).is_err());
    let other_root = tempfile::tempdir().unwrap();
    let other_store = OwnedStore::open(other_root.path()).unwrap();
    let other = install(&other_store, None).unwrap();
    assert!(snapshot
        .verify_owned(&other_store, id(), Some(&other.revision))
        .is_err());
    let next = install(&store, Some(&first.revision)).unwrap();
    assert!(snapshot
        .verify_owned(&store, id(), Some(&first.revision))
        .is_err());
    snapshot
        .verify_owned(&store, id(), Some(&next.revision))
        .unwrap();
    // An identical-path user replacement is preserved, including when the
    // scan still sees only that basename. Catalog occupancy attests no inode.
    let destination = root.path().join("applications").join(ID);
    fs::remove_file(&destination).unwrap();
    seeddesk_atomic_file::write(&destination, "user bytes").unwrap();
    adopt(&catalog, root.path());
    let user_snapshot = NamespaceSnapshot::capture(root.path(), ID, true).unwrap();
    assert!(user_snapshot
        .verify_owned(&store, id(), Some(&next.revision))
        .is_err());
    assert_eq!(fs::read(&destination).unwrap(), b"user bytes");
}

#[test]
fn unscanned_destination_races_refuse_publication_without_clobbering_user_data() {
    let catalog = program::hold_test_catalog();
    let root = tempfile::tempdir().unwrap();
    let store = OwnedStore::open(root.path()).unwrap();
    adopt(&catalog, root.path());
    let snapshot = NamespaceSnapshot::capture(root.path(), ID, false).unwrap();
    snapshot.verify_owned(&store, id(), None).unwrap();
    let destination = root.path().join("applications").join(ID);
    seeddesk_atomic_file::write(&destination, "arrived after the scan").unwrap();
    assert!(matches!(install(&store, None), Err(StoreError::Conflict)));
    assert_eq!(
        fs::read_to_string(destination).unwrap(),
        "arrived after the scan"
    );
}

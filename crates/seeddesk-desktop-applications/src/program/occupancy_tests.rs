use super::*;
use crate::program::{self, PREFETCH};
use std::{fs, os::unix::fs::symlink, sync::mpsc::sync_channel};

fn entry(root: &Path, relative: &str, text: &[u8]) {
    let path = root.join(relative);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    seeddesk_atomic_file::write(path, text).unwrap();
}

fn text(name: &str) -> Vec<u8> {
    format!("[Desktop Entry]\nType=Application\nName={name}\nExec=/usr/bin/true\n").into_bytes()
}

fn scanned(roots: &[PathBuf]) -> program::Index {
    let mut index = program::scan_with_context(roots, &[], &[]);
    index.directories.clear();
    index
}

fn adopt(roots: &[PathBuf]) {
    program::install_synchronous_index(scanned(roots));
}

#[test]
fn raw_occupancy_retains_excluded_invalid_and_unreadable_candidates() {
    let _held = program::hold_test_catalog();
    let root = tempfile::tempdir().unwrap();
    for (id, bytes) in [
        (
            "Hidden",
            [text("Hidden"), b"Hidden=true\n".to_vec()].concat(),
        ),
        (
            "Unlisted",
            [text("Unlisted"), b"NoDisplay=true\n".to_vec()].concat(),
        ),
        (
            "Other",
            [text("Other"), b"OnlyShowIn=Other;\n".to_vec()].concat(),
        ),
        ("Malformed", b"not an entry".to_vec()),
        ("InvalidUtf8", vec![0xff]),
        (
            "LinkType",
            b"[Desktop Entry]\nType=Link\nName=Link\nURL=https://example.org/\n".to_vec(),
        ),
    ] {
        entry(root.path(), &format!("{id}.desktop"), &bytes);
    }
    symlink(
        root.path().join("absent"),
        root.path().join("Dangling.desktop"),
    )
    .unwrap();
    fs::create_dir(root.path().join("Directory.desktop")).unwrap();
    adopt(&[root.path().to_owned()]);
    for id in [
        "Hidden",
        "Unlisted",
        "Other",
        "Malformed",
        "InvalidUtf8",
        "LinkType",
        "Dangling",
        "Directory",
    ] {
        let found = program::cached_entry_occupants(&format!("{id}.desktop")).unwrap();
        assert_eq!(found.len(), 1, "{id}");
        assert_eq!(found[0].desktop_id(), id);
        assert_eq!(found[0].root(), root.path());
        assert_eq!(found[0].path(), root.path().join(format!("{id}.desktop")));
    }
    assert!(program::cached_entry_occupants("Unused.desktop")
        .unwrap()
        .is_empty());
    assert!(program::cached_entry_launch("Hidden").is_none());
    assert!(program::cached_entry_source("Malformed").is_none());
}

#[test]
fn raw_occupancy_preserves_losers_case_and_flattened_path_aliases() {
    let _held = program::hold_test_catalog();
    let high = tempfile::tempdir().unwrap();
    let low = tempfile::tempdir().unwrap();
    for (root, file) in [
        (high.path(), "Tools-Org.App.desktop"),
        (high.path(), "Tools/Org.App.desktop"),
        (low.path(), "Tools-Org.App.desktop"),
        (low.path(), "tools-org.app.desktop"),
    ] {
        entry(root, file, &text(file));
    }
    adopt(&[high.path().to_owned(), low.path().to_owned()]);
    let found = program::cached_entry_occupants("Tools-Org.App.desktop").unwrap();
    assert_eq!(found.len(), 4);
    assert_eq!(
        found
            .iter()
            .filter(|entry| entry.root() == high.path())
            .count(),
        2
    );
    assert!(found
        .iter()
        .any(|entry| entry.desktop_id() == "tools-org.app"));
    assert!(found
        .iter()
        .any(|entry| entry.path() == high.path().join("Tools/Org.App.desktop")));
    assert_eq!(
        program::cached_entry_occupants("tools-org.app").unwrap(),
        found
    );
}

#[test]
fn incomplete_walks_never_prove_absence_but_keep_ordinary_rows() {
    let root = tempfile::tempdir().unwrap();
    entry(root.path(), "Org.App.desktop", &text("Present"));
    // A directory symlink is not traversed by the normal scanner.
    let target = tempfile::tempdir().unwrap();
    symlink(target.path(), root.path().join("alias")).unwrap();
    let index = scanned(&[root.path().to_owned()]);
    assert!(index.occupancy.occupants("Absent").is_none());
    assert!(index.entries.contains_key("org.app"));
    fs::remove_file(root.path().join("alias")).unwrap();
    entry(root.path(), "a/b/c/Deep.desktop", &text("Too deep"));
    assert!(scanned(&[root.path().to_owned()])
        .occupancy
        .occupants("Absent")
        .is_none());
    let mut partial = program::Scanned::default();
    program::scan_directory(root.path(), root.path(), 0, &mut 1, &mut partial);
    assert!(partial.occupancy.occupants("Absent").is_none());
    // An unreadable directory shape is deterministic even for a privileged test.
    let not_directory = root.path().join("file");
    seeddesk_atomic_file::write(&not_directory, b"not a directory").unwrap();
    assert!(scanned(&[not_directory])
        .occupancy
        .occupants("Absent")
        .is_none());
    assert!(scanned(&[root.path().join("missing")])
        .occupancy
        .occupants("Absent")
        .unwrap()
        .is_empty());
}

#[test]
fn raw_occupancy_uses_cached_metadata_without_opening_candidates() {
    let _held = program::hold_test_catalog();
    let root = tempfile::tempdir().unwrap();
    entry(root.path(), "Org.App.desktop", &text("Cached"));
    adopt(&[root.path().to_owned()]);
    let before = program::cached_entry_occupants("Org.App").unwrap();
    fs::remove_file(root.path().join("Org.App.desktop")).unwrap();
    // Snapshot evidence is deliberately not an IO reservation or ownership proof.
    assert_eq!(program::cached_entry_occupants("Org.App").unwrap(), before);
    for invalid in ["", "bad/entry", "bad\\entry", "bad\0entry", "bad\nentry"] {
        assert!(program::cached_entry_occupants(invalid).is_none());
    }
    assert!(program::cached_entry_occupants(&"a".repeat(257)).is_none());
}

#[test]
fn invalidation_fences_occupancy_until_fresh_scan_adoption() {
    let _held = program::hold_test_catalog();
    let root = tempfile::tempdir().unwrap();
    entry(root.path(), "Old.desktop", &text("Old"));
    adopt(&[root.path().to_owned()]);
    let old_index = scanned(&[root.path().to_owned()]);
    let old_catalog = program::catalog_from_index_in(&old_index, &[]);
    let (old_sender, old_receiver) = sync_channel(1);
    PREFETCH.with(|held| *held.borrow_mut() = Some(old_receiver));
    for _ in 0..4 {
        program::invalidate_catalog_with(|| panic!("invalidation started a second scan"));
        assert!(program::cached_entry_occupants("Unused").is_none());
    }
    fs::remove_file(root.path().join("Old.desktop")).unwrap();
    entry(root.path(), "New.desktop", &text("New"));
    old_sender
        .send(program::PrefetchedCatalog {
            index: old_index,
            catalog: old_catalog,
        })
        .unwrap();
    let (fresh_sender, fresh_receiver) = sync_channel(1);
    assert!(program::poll_catalog_prefetch_with(|| Some(fresh_receiver)));
    assert!(program::cached_entry_occupants("Unused").is_none());
    let index = scanned(&[root.path().to_owned()]);
    let catalog = program::catalog_from_index_in(&index, &[]);
    fresh_sender
        .send(program::PrefetchedCatalog { index, catalog })
        .unwrap();
    assert!(!program::poll_catalog_prefetch_with(|| panic!(
        "another scan started"
    )));
    assert!(program::cached_entry_occupants("Old").unwrap().is_empty());
    assert_eq!(program::cached_entry_occupants("New").unwrap().len(), 1);
}

#[test]
fn removing_one_export_exposes_existing_lower_precedence_entry() {
    let _held = program::hold_test_catalog();
    let high = tempfile::tempdir().unwrap();
    let low = tempfile::tempdir().unwrap();
    entry(high.path(), "Org.App.desktop", &text("Preferred"));
    entry(low.path(), "Org.App.desktop", &text("External"));
    let roots = [high.path().to_owned(), low.path().to_owned()];
    adopt(&roots);
    assert_eq!(
        program::cached_entry_launch("Org.App").unwrap().name,
        "Preferred"
    );
    assert_eq!(program::cached_entry_occupants("Org.App").unwrap().len(), 2);
    fs::remove_file(high.path().join("Org.App.desktop")).unwrap();
    adopt(&roots);
    assert_eq!(
        program::cached_entry_launch("Org.App").unwrap().name,
        "External"
    );
    assert_eq!(
        program::cached_entry_occupants("Org.App").unwrap()[0].root(),
        low.path()
    );
    assert_eq!(
        fs::read(low.path().join("Org.App.desktop")).unwrap(),
        text("External")
    );
}

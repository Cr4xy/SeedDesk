use super::*;
use tests::{open_adopted_store, open_store, Scratch};

#[track_caller]
fn state_has_id(store: &Store, id: &str) -> bool {
    store
        .read_state()
        .unwrap()
        .documents
        .iter()
        .any(|r| r.id == id)
}

#[track_caller]
fn open_lf_file(
    store: &mut Store,
    path: &Path,
    text: &str,
) -> (Record, Option<crate::messages::Notice>) {
    store
        .open_file(
            path,
            DiskSignature::of(text.as_bytes(), None),
            LineEnding::Lf,
            Default::default(),
            text,
        )
        .unwrap()
}

#[test]
fn damaged_list_recovers_orphan_notes_closed_and_allocates_past_their_ids() {
    let (mut first, scratch, note) = open_adopted_store("orphan-recovery");
    first
        .write_content(&note.id, "Retained title\nall the text")
        .unwrap();
    first.release();
    drop(first);
    seeddesk_atomic_file::write(
        scratch.root.join("content/d-000042.txt"),
        b"Other note\nmore text",
    )
    .unwrap();
    seeddesk_atomic_file::write(scratch.root.join("state.json"), b"{broken").unwrap();
    let mut next = Store::open(scratch.root.clone()).unwrap();
    let tabs = next.adopt().unwrap();
    assert_eq!(next.recovered_notes(), 2);
    assert!(tabs[0].sequence > 42);
    let recovered = next.library().unwrap();
    assert_eq!(recovered.len(), 2);
    assert!(recovered
        .iter()
        .all(|r| !r.open && r.backing.survives_close()));
    assert!(recovered.iter().all(|r| r.recovered));
    assert!(recovered
        .iter()
        .any(|r| r.title().contains("Retained title")));
    assert!(recovered
        .iter()
        .all(|r| r.title().starts_with("Recovered after a problem:")));
    assert_eq!(
        next.read_content(&note.id).unwrap().as_deref(),
        Some("Retained title\nall the text")
    );
}

#[test]
fn live_claim_ids_and_content_names_reserve_ids_even_when_the_list_loses_them() {
    let (mut live, scratch) = open_store("claim-id-recovery");
    live.mine.push("d-000200".into());
    live.write_claim().unwrap();
    let mut second = Store::open(scratch.root.clone()).unwrap();
    assert!(second.adopt().unwrap()[0].sequence > 200);
    // A claim whose IDs cannot be established makes allocation refuse.
    let mut file = live.claim.as_ref().unwrap().file();
    file.seek(SeekFrom::Start(0)).unwrap();
    file.set_len(0).unwrap();
    file.write_all(b"{broken").unwrap();
    assert!(second.create_local().is_err());
}

#[test]
fn allocation_refuses_uninspectable_notes_and_exhausted_numbers() {
    for mode in ["directory", "overflow"] {
        let (mut store, scratch, _) = open_adopted_store(mode);
        if mode == "directory" {
            std::fs::rename(scratch.root.join("content"), scratch.root.join("retained")).unwrap();
            seeddesk_atomic_file::write(scratch.root.join("content"), b"not a directory").unwrap();
        } else {
            seeddesk_atomic_file::write(
                scratch.root.join(format!("content/d-{}.txt", u64::MAX)),
                b"retained",
            )
            .unwrap();
        }
        assert!(store.create_local().is_err());
    }
}

#[test]
fn unreadable_and_damaged_content_never_becomes_absence_or_gets_overwritten() {
    let (mut store, _scratch, record) = open_adopted_store("content-read-refusal");
    let path = store.content_path(&record.id);
    std::fs::remove_file(&path).unwrap();
    assert_eq!(store.read_content(&record.id).unwrap(), None);
    std::fs::create_dir(&path).unwrap();
    assert!(store.read_content(&record.id).is_err());
    assert!(store.write_content(&record.id, "overwrite").is_err());
    std::fs::remove_dir(&path).unwrap();
    seeddesk_atomic_file::write(&path, b"hello\xffworld").unwrap();
    let content = store.read_content(&record.id).unwrap().unwrap();
    assert!(content.damaged);
    assert_eq!(content.text, "hello\u{fffd}world");
    assert!(store.write_content(&record.id, "overwrite").is_err());
    store.close(&record).unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"hello\xffworld");
}

#[test]
fn opened_file_text_precedes_the_record_and_failed_copy_leaves_no_record() {
    let (mut store, _scratch, _) = open_adopted_store("opened-file-copy");
    let (record, warning) = open_lf_file(&mut store, Path::new("remote.txt"), "text");
    assert!(warning.is_none());
    assert_eq!(
        store.read_content(&record.id).unwrap().as_deref(),
        Some("text")
    );
    assert!(state_has_id(&store, &record.id));
    store.content_failure = Some("disk full".into());
    let (unprotected, warning) = open_lf_file(&mut store, Path::new("second.txt"), "new");
    assert_eq!(
        warning
            .as_ref()
            .map(crate::messages::Notice::render)
            .as_deref(),
        Some("disk full")
    );
    assert!(!state_has_id(&store, &unprotected.id));
    assert!(store.mine.contains(&unprotected.id));
}

fn snapshot(record: Record) -> Recovery {
    Recovery {
        record,
        view: RecoveryState::Comparing {
            left: RecoveryText {
                text: "left draft".into(),
                ending: StoredLineEnding::Lf,
                encoding: Default::default(),
                modified: true,
            },
            right: RecoveryText {
                text: "right draft".into(),
                ending: StoredLineEnding::Crlf,
                encoding: Default::default(),
                modified: true,
            },
            right_disk: DiskSignature::of(b"disk", None),
        },
    }
}

#[test]
fn comparison_snapshots_are_private_and_closed_tabs_remove_them() {
    use std::os::unix::fs::PermissionsExt;
    let (mut store, scratch, record) = open_adopted_store("snapshot-private-close");
    store.write_recovery(&snapshot(record.clone())).unwrap();
    let path = scratch.root.join(format!("comparison/{}.json", record.id));
    assert_eq!(
        std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    store.close(&record).unwrap();
    assert!(!path.exists());
}

#[test]
fn a_snapshot_alone_reserves_its_id_and_is_recovered_in_the_library() {
    let (mut store, scratch, mut record) = open_adopted_store("snapshot-orphan");
    record.id = "d-000042".into();
    store.write_recovery(&snapshot(record)).unwrap();
    let later = store.create_local().unwrap();
    assert!(later.sequence > 42);
    store.release();
    drop(store);
    let mut store = Store::open(scratch.root.clone()).unwrap();
    store.adopt().unwrap();
    assert!(store
        .library()
        .unwrap()
        .iter()
        .any(|record| record.id == "d-000042"));
    assert!(store.read_recovery("d-000042").unwrap().is_some());
}

#[test]
fn damaged_newer_or_foreign_snapshots_are_preserved_and_cannot_be_replaced_or_removed() {
    for mode in ["damaged", "newer", "foreign", "directory"] {
        let (mut store, scratch, record) = open_adopted_store(&format!("snapshot-{mode}"));
        let saved = snapshot(record.clone());
        store.write_recovery(&saved).unwrap();
        let path = scratch.root.join(format!("comparison/{}.json", record.id));
        let bytes = match mode {
            "damaged" => b"{broken".to_vec(),
            "directory" => Vec::new(),
            _ => {
                let mut value: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
                if mode == "newer" {
                    let newer = Recovery::FORMAT.newest().unwrap().checked_add(1).unwrap();
                    value["schema"] = newer.into();
                } else {
                    value["record"]["id"] = "d-999999".into();
                }
                serde_json::to_vec(&value).unwrap()
            }
        };
        if mode == "directory" {
            std::fs::remove_file(&path).unwrap();
            std::fs::create_dir(&path).unwrap();
        } else {
            seeddesk_atomic_file::write(&path, &bytes).unwrap();
        }
        assert!(store.read_recovery(&record.id).is_err());
        assert!(store.write_recovery(&saved).is_err());
        assert!(store.remove_recovery(&record.id).is_err());
        assert!(store.close(&record).is_err());
        if mode == "directory" {
            assert!(path.is_dir());
        } else {
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        }
    }
}

fn mode(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn set_mode(path: &std::path::Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// Upgrades legacy readable stores to private (dirs at open, new/rewritten files on write, old
/// copies on first use) while leaving each opened source file's own mode unchanged.
#[test]
fn the_store_and_everything_written_into_it_are_private_to_this_account() {
    let scratch = Scratch::uncreated("private-store");
    for directory in ["", "content", "claims", "comparison"] {
        std::fs::create_dir_all(scratch.root.join(directory)).unwrap();
        set_mode(&scratch.root.join(directory), 0o755);
    }
    let legacy = scratch.root.join("content/d-000007.txt");
    seeddesk_atomic_file::write(&legacy, b"An old draft").unwrap();
    set_mode(&legacy, 0o644);
    let unused = scratch.root.join("content/d-000008.txt");
    seeddesk_atomic_file::write(&unused, b"Never opened").unwrap();
    set_mode(&unused, 0o644);
    let original = scratch.root.join("original.txt");
    seeddesk_atomic_file::write(&original, b"from disk").unwrap();
    set_mode(&original, 0o644);

    let mut store = Store::open(scratch.root.clone()).unwrap();
    for directory in ["", "content", "claims", "comparison"] {
        assert_eq!(mode(&scratch.root.join(directory)), 0o700, "{directory}");
    }
    assert_eq!(mode(&unused), 0o644, "opening does not walk every old copy");

    let tab = store.adopt().unwrap().remove(0);
    store.write_content(&tab.id, "typed").unwrap();
    assert_eq!(mode(&store.content_path(&tab.id)), 0o600);
    assert_eq!(mode(&scratch.root.join("state.json")), 0o600);
    assert_eq!(mode(&scratch.root.join("state.lock")), 0o600);
    assert_eq!(mode(&store.claim_path), 0o600);

    let (file, complaint) = store
        .open_file(
            &original,
            DiskSignature::default(),
            LineEnding::Lf,
            Default::default(),
            "from disk",
        )
        .unwrap();
    assert!(complaint.is_none());
    assert_eq!(mode(&store.content_path(&file.id)), 0o600);
    assert_eq!(mode(&original), 0o644, "the person's own file is untouched");

    assert_eq!(
        store.read_content("d-000007").unwrap().as_deref(),
        Some("An old draft")
    );
    assert_eq!(mode(&legacy), 0o600, "a used old copy is tightened");
    store.write_content("d-000007", "rewritten").unwrap();
    assert_eq!(mode(&legacy), 0o600);
}

/// A declared directory that is not a real directory is refused, never
/// followed and tightened, and nothing in the store is changed.
#[test]
fn a_store_directory_that_is_a_link_is_refused_and_left_alone() {
    let scratch = Scratch::uncreated("private-store-link");
    let elsewhere = Scratch::uncreated("private-store-link-target");
    std::fs::create_dir_all(&scratch.root).unwrap();
    std::fs::create_dir_all(&elsewhere.root).unwrap();
    set_mode(&elsewhere.root, 0o755);
    std::os::unix::fs::symlink(&elsewhere.root, scratch.root.join("content")).unwrap();
    assert!(Store::open(scratch.root.clone()).is_err());
    assert_eq!(mode(&elsewhere.root), 0o755);
}

/// Failing to store a tab's record after its text was copied keeps the
/// readable file open with a complaint. The live claim reserves its ID, and
/// the list never names a tab whose record did not reach it.
#[test]
fn a_record_that_cannot_be_stored_still_opens_the_file_unprotected() {
    let (mut store, _scratch, _) = open_adopted_store("record-publication-failure");
    store.state_failure = Some("records full".into());
    let (record, warning) = open_lf_file(&mut store, Path::new("/notes/plain.txt"), "text");
    assert_eq!(
        warning
            .as_ref()
            .map(crate::messages::Notice::render)
            .as_deref(),
        Some("records full")
    );
    store.state_failure = None;
    assert_eq!(
        store.read_content(&record.id).unwrap().as_deref(),
        Some("text")
    );
    assert!(!state_has_id(&store, &record.id));
    assert!(store.mine.contains(&record.id));
}

/// Records a newer Notepad wrote are refused and kept byte for byte: this
/// version never starts from an empty list and writes it over them.
#[test]
fn records_written_by_a_newer_notepad_are_refused_and_kept_unchanged() {
    let scratch = Scratch::uncreated("newer-state");
    std::fs::create_dir_all(&scratch.root).unwrap();
    let newer = br#"{"schema": 99, "next_sequence": 5, "documents": []}"#;
    seeddesk_atomic_file::write(scratch.root.join("state.json"), newer).unwrap();
    let mut store = Store::open(scratch.root.clone()).unwrap();
    let refusal = store.adopt().unwrap_err();
    assert!(
        refusal.render().contains("newer Notepad"),
        "{}",
        refusal.render()
    );
    assert!(store.library().is_err());
    assert!(store.create_local().is_err());
    assert!(store.set_wrap(true).is_err());
    assert_eq!(
        std::fs::read(scratch.root.join("state.json")).unwrap(),
        newer
    );
    assert!(!scratch.root.join("state.json.unreadable").exists());
}

/// A file's path keeps its exact Unix bytes in the records: valid UTF-8 as
/// the string earlier versions wrote and read, anything else as its bytes.
#[test]
fn file_paths_keep_their_exact_bytes_and_older_strings_stay_readable() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};
    for bytes in [
        b"/notes/plain.txt".to_vec(),
        b"/notes/caf\xff notes.txt".to_vec(),
        br#"/notes/"quoted" \ back.txt"#.to_vec(),
        Vec::new(),
    ] {
        let backing = Backing::File {
            path: PathBuf::from(OsString::from_vec(bytes.clone())),
        };
        let encoded = serde_json::to_value(&backing).unwrap();
        assert_eq!(
            encoded["path"].is_string(),
            std::str::from_utf8(&bytes).is_ok()
        );
        assert_eq!(serde_json::from_value::<Backing>(encoded).unwrap(), backing);
    }
    assert_eq!(
        serde_json::from_str::<Backing>(r#"{"kind":"file","path":"/notes/old.txt"}"#).unwrap(),
        Backing::File {
            path: PathBuf::from("/notes/old.txt")
        }
    );
    for malformed in [r#"[256]"#, r#"["a"]"#, r#"[-1]"#, r#"{"bytes":[1]}"#] {
        let record = format!(r#"{{"kind":"file","path":{malformed}}}"#);
        assert!(
            serde_json::from_str::<Backing>(&record).is_err(),
            "{malformed}"
        );
    }
}

#[test]
fn empty_live_claim_is_refused_instead_of_adopted() {
    let (first, scratch, original) = open_adopted_store("empty-live-claim");
    first.claim.as_ref().unwrap().file().set_len(0).unwrap();
    let mut second = Store::open(scratch.root.clone()).unwrap();
    assert!(second.adopt().is_err());
    assert!(first.read_state().unwrap().documents.contains(&original));
}

#[test]
fn a_new_claim_is_valid_before_any_tab_is_adopted() {
    let (first, scratch) = open_store("initialized-claim");
    let bytes = fs::read(&first.claim_path).unwrap();
    let claim: Claim = serde_json::from_slice(&bytes).unwrap();
    assert!(claim.documents.is_empty());
    let second = Store::open(scratch.root.clone()).unwrap();
    assert!(second.claimed_elsewhere().unwrap().is_empty());
}

#[test]
fn a_damaged_file_cache_is_retained_and_explicit_discard_removes_it() {
    let (mut store, _scratch) = open_store("damaged-file-cache-close");
    let (record, warning) = open_lf_file(&mut store, Path::new("file.txt"), "old");
    assert!(warning.is_none());
    let path = store.content_path(&record.id);
    seeddesk_atomic_file::write(&path, b"private\xffbytes").unwrap();
    store.close(&record).unwrap();
    let kept = store
        .library()
        .unwrap()
        .into_iter()
        .find(|r| r.id == record.id)
        .unwrap();
    assert!(kept.recovered);
    assert!(kept.title().starts_with("Recovered after a problem:"));
    assert_eq!(fs::read(&path).unwrap(), b"private\xffbytes");
    let reopened = store.reopen(&record.id).unwrap();
    store.discard(&reopened).unwrap();
    assert!(!path.exists());
    assert!(!state_has_id(&store, &record.id));
}

#[test]
fn a_damaged_unsaved_note_obeys_an_explicit_discard() {
    let (mut store, _scratch) = open_store("damaged-local-discard");
    let record = store.create_local().unwrap();
    let path = store.content_path(&record.id);
    seeddesk_atomic_file::write(&path, b"private\xffbytes").unwrap();
    store.discard(&record).unwrap();
    assert!(!path.exists());
    assert!(!state_has_id(&store, &record.id));
}

#[test]
fn a_committed_deletion_is_finished_after_interruption_before_unlink() {
    let (mut first, scratch) = open_store("interrupted-deletion");
    let record = first.create_local().unwrap();
    first.write_content(&record.id, "private note").unwrap();
    let mut state = first.read_state().unwrap();
    state.documents.retain(|r| r.id != record.id);
    state.deleted.insert(record.id.clone());
    first.write_state(&state).unwrap();
    let content = first.content_path(&record.id);
    first.release();
    drop(first); // The persisted marker precedes the not-yet-performed unlink.
    let mut next = Store::open(scratch.root.clone()).unwrap();
    next.adopt().unwrap();
    assert!(!content.exists());
    assert!(!next.library().unwrap().iter().any(|r| r.id == record.id));
    assert!(next.read_state().unwrap().deleted.is_empty());
}

#[test]
fn ordinary_updates_refuse_a_damaged_list_without_replacing_it() {
    let (mut store, scratch, record) = open_adopted_store("damaged-list-mutation");
    let path = scratch.root.join("state.json");
    seeddesk_atomic_file::write(&path, b"{damaged").unwrap();
    assert!(store.update(&record).is_err());
    assert!(store.set_wrap(true).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"{damaged");
    assert!(!scratch.root.join("state.json.unreadable").exists());
}

#[test]
fn failed_corrupt_state_recovery_keeps_the_original_and_all_content() {
    let (mut store, scratch, record) = open_adopted_store("corrupt-state-recovery-failure");
    store.write_content(&record.id, "retained draft").unwrap();
    seeddesk_atomic_file::write(scratch.root.join("state.json"), b"{broken state").unwrap();
    store.state_failure = Some("injected state publication failure".into());
    assert!(store.adopt().is_err());
    assert_eq!(
        fs::read(scratch.root.join("state.json")).unwrap(),
        b"{broken state"
    );
    assert_eq!(
        store.read_content(&record.id).unwrap().unwrap().text,
        "retained draft"
    );
    assert!(!scratch.root.join("state.json.unreadable").exists());
}

#[test]
fn a_parseable_partial_claim_update_cannot_release_a_live_notes_ownership() {
    let (mut first, scratch) = open_store("partial-claim-checksum");
    first.mine = vec!["d-000001".into()];
    first.write_claim().unwrap();
    let original = fs::read(&first.claim_path).unwrap();
    let replacement = serde_json::to_vec(&Claim::new(vec!["d-000002".into()]).unwrap()).unwrap();
    let boundary = replacement
        .windows(b",\"checksum\":".len())
        .position(|window| window == b",\"checksum\":")
        .unwrap();
    let mut partial = original.clone();
    partial[..boundary].copy_from_slice(&replacement[..boundary]);
    assert!(
        serde_json::from_slice::<Claim>(&partial).is_ok(),
        "the interrupted write is valid JSON"
    );
    let mut held = first.claim.as_ref().unwrap().file();
    held.seek(SeekFrom::Start(0)).unwrap();
    held.write_all(&partial).unwrap();
    let second = Store::open(scratch.root.clone()).unwrap();
    assert!(
        second.claimed_elsewhere().is_err(),
        "valid JSON with a hybrid claim must fail safe"
    );
    first.write_claim().unwrap();
    assert!(second.claimed_elsewhere().unwrap().contains("d-000001"));
}

fn space(free: u64) -> seeddesk_app_storage::free_space::Reading {
    seeddesk_app_storage::free_space::Reading::counted(1, 1 << 20, free, 0, 0)
}

#[test]
fn a_copy_of_a_tabs_text_the_disk_cannot_hold_is_refused_before_a_byte_is_written() {
    let (store, scratch, note) = open_adopted_store("copy-free-space");
    let copy = scratch.root.join(format!("content/{}.txt", note.id));
    let _ = std::fs::remove_file(&copy);
    let mut store = store;
    store.free_space = Some(space(4));
    let refused = store.write_content(&note.id, "hello").unwrap_err();
    assert!(refused.contains("not enough free space"), "{refused}");
    assert!(!copy.exists(), "nothing was written");
    store.free_space = Some(space(5));
    store.write_content(&note.id, "hello").unwrap();
    assert_eq!(std::fs::read(&copy).unwrap(), b"hello");
}

#[test]
fn a_comparison_snapshot_the_disk_cannot_hold_leaves_the_one_before_it() {
    let (mut store, scratch, record) = open_adopted_store("snapshot-free-space");
    let saved = snapshot(record.clone());
    store.write_recovery(&saved).unwrap();
    let path = scratch.root.join(format!("comparison/{}.json", record.id));
    let before = std::fs::read(&path).unwrap();
    let mut longer = saved.clone();
    if let RecoveryState::Comparing { right, .. } = &mut longer.view {
        right.text = "a much longer right draft".into();
    }
    store.free_space = Some(space(crate::app::encoded_len(&longer) - 1));
    let refused = store.write_recovery(&longer).unwrap_err();
    assert!(refused.contains("not enough free space"), "{refused}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "the snapshot is kept"
    );
    store.free_space = Some(space(crate::app::encoded_len(&longer)));
    store.write_recovery(&longer).unwrap();
    assert_eq!(store.read_recovery(&record.id).unwrap(), Some(longer));
}

#[test]
fn a_store_whose_test_states_no_free_space_takes_no_reading() {
    let (store, _scratch, note) = open_adopted_store("unmeasured-free-space");
    assert_eq!(store.free_space, None);
    // Nothing is judged without a reading, as for a filesystem that cannot
    // be measured: the copy is written whatever the real disk holds.
    store.write_content(&note.id, "text").unwrap();
    assert!(store.holds(Path::new("/"), u64::MAX));
}

#[test]
fn a_recovered_note_takes_a_short_name_from_its_first_words() {
    let (mut first, scratch) = open_store("orphan-names");
    first.adopt().unwrap();
    first.release();
    let notes = [
        ("d-000097", "x".repeat(200_000)),
        ("d-000098", format!("  {}  \nrest", "ä".repeat(48))),
        ("d-000099", "short\nrest".to_owned()),
    ];
    for (id, text) in &notes {
        seeddesk_atomic_file::write(scratch.content_path(id), text).unwrap();
    }
    let mut store = Store::open(scratch.root.clone()).unwrap();
    store.adopt().unwrap();
    let library = store.library().unwrap();
    let title = |id: &str| {
        let record = library.iter().find(|record| record.id == id);
        let record = record.expect("the note is found again");
        assert!(record.recovered && record.title().contains(&record.name()));
        record.name()
    };
    assert_eq!(title("d-000097"), "x".repeat(48));
    assert_eq!(title("d-000098"), "ä".repeat(48));
    assert_eq!(title("d-000099"), "short");
    for (id, text) in &notes {
        assert_eq!(store.read_content(id).unwrap().as_deref(), Some(&**text));
    }
}

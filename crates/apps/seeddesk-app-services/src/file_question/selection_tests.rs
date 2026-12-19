use super::*;
use std::fs;
use std::io::Read;
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};

fn opened_count(receipt: &SelectionReceipt) -> usize {
    fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|entry| fs::metadata(entry.path()).ok())
        .filter(|metadata| metadata.dev() == receipt.device() && metadata.ino() == receipt.inode())
        .count()
}

fn offer(selected: &SelectedFiles, selection: u64) -> SelectionOffer {
    SelectionOffer {
        selection,
        files: selected
            .files()
            .iter()
            .map(|receipt| receipt.path().as_os_str().as_bytes().to_vec())
            .collect(),
        filter: selected.filter(),
        receipts: selected.files().to_vec(),
    }
}

fn polled(delivery: Delivery, kind: SelectionKind, several: bool) -> Result<SelectedFiles, Answer> {
    let mut asked = AskedSelection {
        asked: Asked {
            answer: Some(delivery),
            waiting: None,
            line: None,
        },
        kind,
        several,
    };
    let answer = asked.poll().expect("one delivery");
    assert!(!asked.waiting());
    assert!(asked.poll().is_none());
    answer
}

#[test]
fn all_objects_are_acquired_before_ack_and_the_same_files_survive_poll_and_helper_admission() {
    use std::os::unix::ffi::OsStringExt;
    let fixture = crate::test_support::Directory::new("selected-file-acquisition");
    let first = fixture.join(std::ffi::OsString::from_vec(b"first-\xff".to_vec()));
    let second = fixture.join("second");
    seeddesk_atomic_file::write(&first, b"original one").unwrap();
    seeddesk_atomic_file::write(&second, b"original two").unwrap();
    let mut producer = Some(
        SelectedFiles::capture(&[first.clone(), second.clone()], SelectionKind::File, 3).unwrap(),
    );
    let pending = offer(producer.as_ref().unwrap(), 71);
    let receipts = pending.receipts.clone();
    let mut question = Question::new(Purpose::Open).several();
    question.selection_receipts = true;
    let line = Mutex::new(Line::Dialling);
    let delivered = acquire_selection_with(&question, &line, "question-1", pending, |body| {
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(body).unwrap(),
            serde_json::json!({"service":"file_question","version":1,"operation":"acquired","key":"question-1","selection":71})
        );
        for receipt in &receipts {
            assert_eq!(
                opened_count(receipt),
                2,
                "producer is still holding each object when ALL consumer files are acquired"
            );
        }
        // The final ACK may now release the producer. Replace the names before
        // poll or application-helper admission: neither may reopen those names.
        drop(producer.take());
        fs::rename(&first, fixture.join("old-first")).unwrap();
        fs::rename(&second, fixture.join("old-second")).unwrap();
        seeddesk_atomic_file::write(&first, b"replacement one").unwrap();
        seeddesk_atomic_file::write(&second, b"replacement two").unwrap();
        Ok(br#"{"result":"acquired","version":1,"selection":71}"#.to_vec())
    });
    let acquired = polled(delivered, SelectionKind::File, true).unwrap();
    assert_eq!(acquired.filter(), 3);
    assert_eq!(acquired.files()[0].path(), first);
    let mut opened = acquired.into_opened();
    for ((receipt, file), original) in opened.iter_mut().zip(["original one", "original two"]) {
        assert_eq!(
            opened_count(receipt),
            1,
            "the helper owns the acquired object after poll"
        );
        let mut contents = String::new();
        file.read_to_string(&mut contents).unwrap();
        assert_eq!(contents, original);
        assert!(
            receipt.open().is_err(),
            "the replacement name is never accepted as original"
        );
    }
    drop(opened);
    assert!(receipts.iter().all(|receipt| opened_count(receipt) == 0));
}

#[test]
fn a_replaced_member_refuses_the_whole_selection_without_ack_or_leaked_partial_files() {
    let fixture = crate::test_support::Directory::new("selected-file-replacement");
    fixture.write("first", b"first");
    fixture.write("second", b"second");
    let paths = [fixture.join("first"), fixture.join("second")];
    let producer = SelectedFiles::capture(&paths, SelectionKind::File, 0).unwrap();
    fs::rename(&paths[1], fixture.join("retired")).unwrap();
    fixture.write("second", b"replacement");
    let delivered = acquire_selection_with(
        &Question::new(Purpose::Open).several(),
        &Mutex::new(Line::Dialling),
        "q",
        offer(&producer, 72),
        |_| panic!("failed acquisition cannot release producer ownership"),
    );
    assert!(matches!(
        polled(delivered, SelectionKind::File, true),
        Err(Answer::Unavailable(_))
    ));
    assert!(producer
        .files()
        .iter()
        .all(|receipt| opened_count(receipt) == 1));
}

#[test]
fn withdrawal_or_wrong_acquisition_ack_returns_no_files_and_releases_only_consumer_files() {
    let fixture = crate::test_support::Directory::new("selected-file-cancel");
    fixture.write("source", b"original");
    let producer =
        SelectedFiles::capture(&[fixture.join("source")], SelectionKind::File, 0).unwrap();
    let question = Question::new(Purpose::Open);
    let cancelled = acquire_selection_with(
        &question,
        &Mutex::new(Line::Withdrawn),
        "q",
        offer(&producer, 73),
        |_| panic!("withdrawn question cannot ACK"),
    );
    assert!(matches!(
        polled(cancelled, SelectionKind::File, false),
        Err(Answer::Cancelled)
    ));
    for reply in [
        br#"{"result":"acquired","version":1,"selection":72}"#.as_slice(),
        br#"{"result":"acquired","version":2,"selection":73}"#,
        br#"{"result":"unavailable","version":1,"reason":"old question"}"#,
    ] {
        let refused = acquire_selection_with(
            &question,
            &Mutex::new(Line::Dialling),
            "q",
            offer(&producer, 73),
            |_| Ok(reply.to_vec()),
        );
        assert!(matches!(
            polled(refused, SelectionKind::File, false),
            Err(Answer::Unavailable(_))
        ));
        assert_eq!(opened_count(&producer.files()[0]), 1);
    }
}

#[test]
fn receipt_order_kind_raw_spelling_and_private_wire_fields_are_exact() {
    let fixture = crate::test_support::Directory::new("selected-folder-receipts");
    let producer = SelectedFiles::capture(
        std::slice::from_ref(&fixture.path),
        SelectionKind::Directory,
        0,
    )
    .unwrap();
    let wire = serde_json::to_value(&producer.files()[0]).unwrap();
    assert_eq!(
        wire["path"],
        serde_json::json!(fixture.path.as_os_str().as_bytes())
    );
    assert_eq!(wire["kind"], "directory");
    assert_eq!(wire["device"], fs::metadata(&fixture.path).unwrap().dev());
    assert_eq!(wire["inode"], fs::metadata(&fixture.path).unwrap().ino());
    assert!(
        SelectedFiles::capture(std::slice::from_ref(&fixture.path), SelectionKind::File, 0)
            .is_err()
    );
    for (field, value) in [
        ("kind", serde_json::json!("link")),
        ("opaque_authority", serde_json::json!(1)),
    ] {
        let mut wrong = wire.clone();
        wrong[field] = value;
        assert!(serde_json::from_value::<SelectionReceipt>(wrong).is_err());
    }
    let mut pending = offer(&producer, 74);
    pending.files[0].extend_from_slice(b"/other");
    let refused = acquire_selection_with(
        &Question::new(Purpose::Folder),
        &Mutex::new(Line::Dialling),
        "q",
        pending,
        |_| panic!("mismatched path cannot ACK"),
    );
    assert!(matches!(
        polled(refused, SelectionKind::Directory, false),
        Err(Answer::Unavailable(_))
    ));
    let acquired = acquire_selection_with(
        &Question::new(Purpose::Folder),
        &Mutex::new(Line::Dialling),
        "q",
        offer(&producer, 74),
        |_| Ok(br#"{"result":"acquired","version":1,"selection":74}"#.to_vec()),
    );
    assert!(polled(acquired, SelectionKind::Directory, false)
        .unwrap()
        .into_opened()[0]
        .1
        .metadata()
        .unwrap()
        .is_dir());
}

#[test]
fn legacy_answers_remain_path_only_and_opt_in_never_restamps_them() {
    let question = Question::new(Purpose::Open);
    let legacy =
        serde_json::from_slice::<serde_json::Value>(&request_body_keyed(&question, "key").unwrap())
            .unwrap();
    assert!(legacy.get("selection_receipts").is_none());
    assert!(legacy.get("key").is_none());
    let answer = Answer::Files {
        files: vec![PathBuf::from("/not-opened-by-test")],
        replace: Vec::new(),
        filter: 2,
    };
    let expected = answer.clone();
    let _stand_in = stand_in::answering(move |_| Some(answer.clone()));
    assert_eq!(question.clone().ask().poll(), Some(expected));
    assert!(matches!(
        question.ask_selected().poll(),
        Some(Err(Answer::Unavailable(_)))
    ));
    assert!(matches!(
        Question::new(Purpose::Save).ask_selected().poll(),
        Some(Err(Answer::Unavailable(_)))
    ));
}

#[test]
fn selected_stand_in_preserves_owned_files_and_skips_dropped_waiters_without_cloning_paths() {
    let fixture = crate::test_support::Directory::new("selected-file-stand-in");
    fixture.write("source", b"chosen");
    let selected =
        SelectedFiles::capture(&[fixture.join("source")], SelectionKind::File, 0).unwrap();
    let receipt = selected.files()[0].clone();
    let _stand_in = stand_in::answering_selected(|question| {
        assert!(question.wants_selection_receipts());
        let wire = serde_json::from_slice::<serde_json::Value>(
            &request_body_keyed(question, "owned-question").unwrap(),
        )
        .unwrap();
        assert_eq!(wire["key"], "owned-question");
        assert_eq!(wire["selection_receipts"], true);
        None
    });
    let first = Question::new(Purpose::Open).ask_selected();
    let mut second = Question::new(Purpose::Open).ask_selected();
    drop(first);
    assert!(stand_in::answer_waiting_selected(Ok(selected)));
    fs::rename(fixture.join("source"), fixture.join("old")).unwrap();
    fixture.write("source", b"replacement");
    let selected = second.poll().unwrap().unwrap();
    assert_eq!(opened_count(&receipt), 1);
    let mut text = String::new();
    selected
        .into_opened()
        .remove(0)
        .1
        .read_to_string(&mut text)
        .unwrap();
    assert_eq!(text, "chosen");
    assert!(!stand_in::answer_waiting(Answer::Cancelled));
}

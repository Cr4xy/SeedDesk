use super::*;
use std::fs;
use std::io::Read;
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};

#[test]
fn the_actual_acceptance_worker_holds_original_files_through_post_acquisition_confirmation() {
    let fixture =
        seeddesk_app_file_browser::test_support::Directory::new("chooser-selected-acceptance");
    fixture.write("chosen", b"original");
    let path = fixture.join("chosen");
    let bytes = path.as_os_str().as_bytes().to_vec();
    let metadata = fs::metadata(&path).unwrap();
    let mut consumer = None;
    let mut phase = 0;
    choose_selected_with("file-chooser:exact", std::slice::from_ref(&bytes), &[], 2, SelectionKind::File, |exchange| {
        match exchange {
            SelectionExchange::Submit(body) => {
                assert_eq!(phase,0);
                phase = 1;
                let sent: serde_json::Value = serde_json::from_slice(body).unwrap();
                assert_eq!(sent["operation"]["operation"], "choose");
                assert_eq!(sent["operation"]["replacing"], serde_json::json!([]));
                assert_eq!(sent["operation"]["receipts"][0], serde_json::json!({"path":bytes,"device":metadata.dev(),"inode":metadata.ino(),"kind":"file"}));
                let receipt: SelectionReceipt = serde_json::from_value(sent["operation"]["receipts"][0].clone()).unwrap();
                consumer = Some(receipt.open().unwrap());
                fs::rename(&path, fixture.join("retired")).unwrap();
                fixture.write("chosen", b"replacement");
                assert!(receipt.open().is_err());
                // Challenge is issued only AFTER the consumer owns the object.
                Ok(br#"{"result":"confirm_acquired","version":1,"selection":71,"acquisition":72}"#.to_vec())
            }
            SelectionExchange::Confirm(body) => {
                assert_eq!(phase,1);
                phase = 2;
                let sent: serde_json::Value = serde_json::from_slice(body).unwrap();
                assert_eq!(sent["ticket"],"file-chooser:exact");
                assert_eq!(sent["operation"],serde_json::json!({"operation":"confirm_acquired","selection":71,"acquisition":72}));
                let count = fs::read_dir("/proc/self/fd").unwrap().filter_map(Result::ok).filter_map(|entry| fs::metadata(entry.path()).ok())
                    .filter(|candidate| candidate.dev() == metadata.dev() && candidate.ino() == metadata.ino()).count();
                assert_eq!(count,2,"producer original and acquired consumer files overlap at the authenticated POST-acquisition response");
                Ok(br#"{"result":"accepted","version":1}"#.to_vec())
            }
            SelectionExchange::Wait => {
                assert_eq!(phase,2);
                phase = 3;
                assert!(consumer.is_some());
                Ok(br#"{"result":"accepted","version":1}"#.to_vec())
            }
        }
    }).unwrap();
    assert_eq!(phase, 3);
    let mut text = String::new();
    consumer.unwrap().read_to_string(&mut text).unwrap();
    assert_eq!(text, "original");
}

#[test]
fn receipt_submission_has_a_message_byte_bound_and_no_legacy_file_count_limit() {
    let fixture =
        seeddesk_app_file_browser::test_support::Directory::new("chooser-selected-bounds");
    fixture.write("source", b"chosen");
    let bytes = fixture.join("source").as_os_str().as_bytes().to_vec();
    let paths = vec![bytes; 33];
    choose_selected_with(
        "file-chooser:many",
        &paths,
        &[],
        0,
        SelectionKind::File,
        |exchange| match exchange {
            SelectionExchange::Submit(body) => {
                let sent: serde_json::Value = serde_json::from_slice(body).unwrap();
                assert_eq!(sent["operation"]["receipts"].as_array().unwrap().len(), 33);
                assert!(body.len() < MAX_RELAY_BODY);
                Ok(
                    br#"{"result":"confirm_acquired","version":1,"selection":71,"acquisition":72}"#
                        .to_vec(),
                )
            }
            SelectionExchange::Confirm(_) | SelectionExchange::Wait => {
                Ok(br#"{"result":"accepted","version":1}"#.to_vec())
            }
        },
    )
    .unwrap();
    let long = "x".repeat(240);
    fixture.write(&long, b"chosen");
    let paths = vec![fixture.join(long).as_os_str().as_bytes().to_vec(); 100];
    let failure = choose_selected_with(
        "file-chooser:large",
        &paths,
        &[],
        0,
        SelectionKind::File,
        |_| panic!("oversize receipt selection cannot be truncated or sent"),
    )
    .unwrap_err();
    assert!(
        failure.reason().contains("too large") && failure.reason().contains("fewer files"),
        "{}",
        failure.reason()
    );
}

#[test]
fn invalid_or_wrong_kind_sources_never_send_a_receipt_or_create_a_destination() {
    let fixture =
        seeddesk_app_file_browser::test_support::Directory::new("chooser-selected-invalid");
    for (path, kind) in [
        (fixture.join("missing"), SelectionKind::File),
        (fixture.path.clone(), SelectionKind::File),
    ] {
        assert!(choose_selected_with(
            "file-chooser:invalid",
            &[path.as_os_str().as_bytes().to_vec()],
            &[],
            0,
            kind,
            |_| panic!("invalid source cannot send consent")
        )
        .is_err());
    }
    assert!(!fixture.join("missing").exists());
}

#[test]
fn an_early_ack_or_lost_post_acquisition_producer_confirmation_never_succeeds() {
    use seeddesk_app_file_browser::desktop_service::NoAnswer;
    let fixture =
        seeddesk_app_file_browser::test_support::Directory::new("chooser-selected-barrier-loss");
    fixture.write("chosen", b"original");
    let bytes = fixture.join("chosen").as_os_str().as_bytes().to_vec();
    for reply in [
        br#"{"result":"accepted","version":1}"#.as_slice(),
        br#"{"result":"confirm_acquired","version":2,"selection":71,"acquisition":72}"#,
        br#"{"result":"confirm_acquired","version":1,"selection":71,"acquisition":71}"#,
    ] {
        let mut calls = 0;
        let result = choose_selected_with(
            "file-chooser:lost",
            std::slice::from_ref(&bytes),
            &[],
            0,
            SelectionKind::File,
            |exchange| {
                calls += 1;
                assert!(matches!(exchange, SelectionExchange::Submit(_)));
                Ok(reply.to_vec())
            },
        );
        assert!(
            result.is_err(),
            "a generation ACK without the overlap barrier is insufficient"
        );
        assert_eq!(calls, 1, "no retry or invented producer confirmation");
    }
    let mut calls = 0;
    let result = choose_selected_with(
        "file-chooser:lost",
        std::slice::from_ref(&bytes),
        &[],
        0,
        SelectionKind::File,
        |exchange| {
            calls += 1;
            match exchange {
                SelectionExchange::Submit(_) => Ok(
                    br#"{"result":"confirm_acquired","version":1,"selection":71,"acquisition":72}"#
                        .to_vec(),
                ),
                SelectionExchange::Confirm(_) => Err(NoAnswer::StillWorking(
                    "producer confirmation disconnected".into(),
                )),
                SelectionExchange::Wait => {
                    panic!("a lost post-acquisition confirmation cannot finish")
                }
            }
        },
    );
    assert!(result.is_err());
    assert_eq!(calls, 2);
}

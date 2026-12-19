use super::*;

fn path(sender: &str, id: usize) -> String {
    format!("/org/freedesktop/portal/desktop/request/{sender}/token_{id:08}")
}

#[test]
fn handle_history_resident_spill_sender_retirement_and_storage_recovery() {
    use crate::{
        dbus::{Message, Value},
        portal_dbus::{self as portal, contract_test_support::assert_error_reply, PortalService},
    };

    let directory = tempfile::tempdir().unwrap();
    let mut history = History::at(directory.path().join("ledger"));
    let total = RESIDENT_PATHS * 5 + 17;
    for id in 0..total {
        let path = path("1_20", id);
        assert!(!history.contains(&path));
        history.insert(path);
        let state = history.0.lock().unwrap();
        assert!(state.recent.len() <= RESIDENT_PATHS);
        if id < RESIDENT_PATHS {
            assert!(state.worker.is_none());
            assert!(!directory.path().join("ledger").exists());
        }
    }
    for id in 0..total {
        assert!(history.contains(&path("1_20", id)));
    }
    assert!(!history.contains(&path("1_20", total)));
    assert!(!history.contains(&path("1_200", 0)));
    assert!(history.take_error().is_none());
    assert_eq!(
        std::fs::read_dir(directory.path().join("ledger"))
            .unwrap()
            .count(),
        0
    );

    let directory = tempfile::tempdir().unwrap();
    let mut history = History::at(directory.path().to_owned());
    for id in 0..RESIDENT_PATHS * 2 + 4 {
        for sender in ["1_20", "1_200"] {
            assert!(!history.contains(&path(sender, id)));
            history.insert(path(sender, id));
        }
    }
    history.retire_sender(":1.20");
    for id in [0, RESIDENT_PATHS, RESIDENT_PATHS * 2 + 3] {
        assert!(!history.contains(&path("1_20", id)));
        assert!(history.contains(&path("1_200", id)));
    }
    assert!(!history.is_empty());
    history.retire_sender(":1.200");
    assert!(history.is_empty());
    history.clear();
    assert!(history.is_empty());

    let directory = tempfile::tempdir().unwrap();
    let blocked = directory.path().join("blocked");
    seeddesk_atomic_file::write(&blocked, b"not a directory").unwrap();
    let mut history = History::at(blocked.join("ledger"));
    for id in 0..RESIDENT_PATHS {
        history.insert(path("1_20", id));
    }
    assert!(history.contains(&path("1_20", RESIDENT_PATHS)));
    assert!(history.take_error().is_some());
    assert_eq!(history.0.lock().unwrap().recent.len(), RESIDENT_PATHS);

    let mut service = PortalService::new(portal::test_service::endpoint());
    service.used_handles = History::at(blocked.join("ledger"));
    for id in 0..RESIDENT_PATHS {
        service.used_handles.insert(path("1_20", id));
    }
    let mut call = Message::call(
        "org.freedesktop.portal.Desktop",
        portal::PORTAL_PATH,
        portal::SCREENCAST_INTERFACE,
        "CreateSession",
    )
    .with_body(vec![portal::dictionary(vec![
        ("handle_token", Value::Str("new_request".into())),
        ("session_handle_token", Value::Str("new_session".into())),
    ])]);
    call.sender = Some(":1.20".into());
    let response = service
        .handle_from(&call, Some(std::process::id()))
        .unwrap();
    assert_error_reply(&response, "org.freedesktop.portal.Error.Failed");
    assert!(response[0].body[0]
        .as_str()
        .unwrap()
        .contains("request history"));
    assert!(service.sessions.is_empty() && service.requests.is_empty());
    assert_eq!(
        service
            .active_workers
            .load(std::sync::atomic::Ordering::Acquire),
        0
    );
    assert!(!service
        .used_handles
        .0
        .lock()
        .unwrap()
        .recent
        .contains("/org/freedesktop/portal/desktop/request/1_20/new_request"));

    std::fs::remove_file(&blocked).unwrap();
    assert!(!history.contains(&path("1_20", RESIDENT_PATHS)));
    assert!(history.take_error().is_none());
    for id in 0..RESIDENT_PATHS {
        assert!(history.contains(&path("1_20", id)));
    }
}

#[test]
fn handle_history_indexed_ledger_compaction_and_corruption_handling() {
    let directory = tempfile::tempdir().unwrap();
    let count = RESIDENT_PATHS * 16;
    let mut ledger = Ledger::default();
    for batch in 0..16 {
        let paths = (batch * RESIDENT_PATHS..(batch + 1) * RESIDENT_PATHS)
            .map(|id| path("1_20", id))
            .collect::<Vec<_>>();
        ledger.spill(&paths, directory.path()).unwrap();
    }
    assert_eq!(ledger.levels.iter().flatten().count(), 1);
    let run = ledger.levels.iter().flatten().next().unwrap();
    assert_eq!(run.count, count as u64);
    for id in [0, count / 2, count - 1, count] {
        run.reads.set(0);
        assert_eq!(run.contains(&path("1_20", id)).unwrap(), id < count);
        assert!(run.reads.get() <= 15);
    }
    let bytes = (0..count)
        .map(|id| 12 + path("1_20", id).len() as u64)
        .sum::<u64>();
    assert_eq!(run.file.metadata().unwrap().len(), bytes);
    assert_eq!(ledger.written, 5 * bytes);

    let directory = tempfile::tempdir().unwrap();
    let mut ledger = Ledger::default();
    let first = vec![path("1_20", 0), path("1_20", 2)];
    ledger.spill(&first, directory.path()).unwrap();
    let blocked = directory.path().join("blocked");
    seeddesk_atomic_file::write(&blocked, b"not a directory").unwrap();
    assert!(ledger.spill(&[path("1_20", 1)], &blocked).is_err());
    for p in &first {
        assert!(ledger.contains(p).unwrap());
    }
    ledger.spill(&[path("1_20", 1)], directory.path()).unwrap();
    let run = ledger.levels.iter().flatten().next().unwrap();
    run.file.write_all_at(&u64::MAX.to_le_bytes(), 0).unwrap();
    assert!(run.record(0).is_err());
}

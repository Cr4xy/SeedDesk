use super::*;
use crate::tests_prelude::*;
use std::io::Write;
use std::os::fd::AsFd;

fn is_readable_now(fd: impl AsFd) -> bool {
    seeddesk_wait::ready(
        fd.as_fd(),
        seeddesk_wait::Interest::Readable,
        &seeddesk_wait::Now,
    )
    .unwrap()
}

fn append_bytes(path: &Path, bytes: &[u8]) {
    std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(bytes)
        .unwrap();
}

fn stage_ready_name(identity: &str) -> String {
    format!(
        "{}{}-{}{}",
        crate::CHAT_STAGE_FILE_PREFIX,
        identity,
        "a".repeat(32),
        crate::CHAT_STAGE_READY_FILE_SUFFIX,
    )
}

#[test]
fn a_budgeted_consumer_keeps_readiness_until_the_queue_is_drained() {
    seeddesk_test_seal::seal_test!();
    let wake = subscribe().unwrap();
    let (send, receive) = mpsc::sync_channel(16);
    for value in 0..16 {
        send.send(value).unwrap();
    }
    assert!(is_readable_now(&wake));
    wake.clear().unwrap();
    for value in 0..8 {
        assert_eq!(receive.try_recv().unwrap(), value);
    }
    assert!(receive.is_ready());
    assert!(is_readable_now(&wake));
    for value in 8..16 {
        assert_eq!(receive.try_recv().unwrap(), value);
    }
    wake.clear().unwrap();
    assert!(!receive.is_ready());
    assert!(!is_readable_now(&wake));
    drop(send);
    assert!(receive.is_ready());
    assert!(matches!(
        receive.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    assert!(
        !receive.is_ready(),
        "an observed disconnect must not spin the owner"
    );
}

#[test]
fn subscribe_before_read_and_clear_before_drain_close_the_startup_race() {
    seeddesk_test_seal::seal_test!();
    let wake = subscribe().unwrap();
    let (send, receive) = mpsc::sync_channel(2);
    send.send(1).unwrap();
    wake.clear().unwrap();
    assert_eq!(receive.try_recv().unwrap(), 1);
    send.send(2).unwrap();
    assert!(is_readable_now(&wake));
    assert_eq!(receive.try_recv().unwrap(), 2);
}

#[test]
fn closing_a_consumer_releases_a_publisher_and_drops_its_owned_payload() {
    seeddesk_test_seal::seal_test!();
    let (send, receive) = mpsc::sync_channel(1);
    send.send(1).unwrap();
    let (entered, started) = std::sync::mpsc::sync_channel(0);
    let publisher = std::thread::spawn(move || {
        entered.send(()).unwrap();
        send.send(2)
    });
    started.recv().unwrap();
    drop(receive);
    assert_eq!(publisher.join().unwrap().unwrap_err().0, 2);
}

#[test]
fn independent_windows_observe_replacement_and_append_without_change_hints() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, store) = test_chat_store();
    let mut first = super::store::StoreWatch::new(store.clone()).unwrap();
    let mut second = super::store::StoreWatch::new(store.clone()).unwrap();
    let identity = "00000000000000000000000000abcd01";
    let path = store.log_path(identity);
    seeddesk_atomic_file::write(&path, b"initial\n").unwrap();
    let initial = first.take().unwrap();
    assert!(initial.chats.contains(identity));
    assert!(second.take().unwrap().chats.contains(identity));
    assert!(first.take().unwrap().chats.is_empty());
    append_bytes(&path, b"appended\n");
    let appended = first.take().unwrap();
    assert!(appended.chats.contains(identity));
    assert!(!appended.metadata.contains(identity));
    assert!(second.take().unwrap().chats.contains(identity));
}

#[test]
fn resubscribing_observes_missing_namespaces_until_a_writer_restores_them() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, store) = test_chat_store();
    let mut watch = super::store::StoreWatch::new(store.clone()).unwrap();
    let stages = store.stage_directory().unwrap();
    let notices = store.chat_change_notice_directory().unwrap();
    for path in [&stages, &notices] {
        std::fs::rename(path, path.with_extension("retired")).unwrap();
    }
    assert!(watch.take().unwrap().resync);
    assert!(
        !stages.exists(),
        "observation must not create the staging namespace"
    );
    assert!(
        !notices.exists(),
        "observation must not create the notices namespace"
    );

    for path in [&stages, &notices] {
        std::fs::create_dir(path).unwrap();
    }
    assert!(watch.take().unwrap().resync);
    let identity = "00000000000000000000000000abcd03";
    seeddesk_atomic_file::write(stages.join(stage_ready_name(identity)), "stage").unwrap();
    let staged = watch.take().unwrap();
    assert!(staged.catalog && staged.chats.contains(identity));
    seeddesk_atomic_file::write(notices.join(identity), "notice").unwrap();
    assert!(watch.take().unwrap().metadata.contains(identity));
}

#[test]
fn cancellation_and_deadlines_wake_queue_waiters_without_queue_polling() {
    seeddesk_test_seal::seal_test!();
    let (_send, receive) = mpsc::sync_channel::<()>(1);
    let stop = std::sync::Arc::new(seeddesk_wait::Flag::new().unwrap());
    assert!(matches!(
        receive.recv_with_stop(&stop, &seeddesk_wait::Now).unwrap(),
        Ok(None)
    ));
    let child_stop = stop.clone();
    let (entered, ready) = std::sync::mpsc::sync_channel(0);
    let worker = std::thread::spawn(move || {
        entered.send(()).unwrap();
        receive
            .recv_with_stop(&child_stop, &seeddesk_wait::Forever)
            .unwrap()
    });
    ready.recv().unwrap();
    stop.raise();
    assert!(matches!(worker.join().unwrap(), Ok(None)));
}

/// VM lab and settings open/close host-wide locks beside the store hundreds of times/sec; lock
/// activity must not wake chat hosts or windows while real settings edits still do.
#[test]
fn host_wide_locks_beside_the_store_wake_no_watcher_but_settings_still_do() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, store) = test_chat_store();
    let shared = store.shared_state_directory.clone();
    let locks = ["vm-acceptance.lock", ".mutator-settings.lock"];
    let acquire = |name: &str| {
        let mut lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(shared.join(name))
            .unwrap();
        lock.write_all(b"provenance").unwrap();
    };
    for name in locks {
        acquire(name);
    }
    let mut watch = super::store::StoreWatch::new(store.clone()).unwrap();
    // Opening the store creates its staging directory once.
    watch.take().unwrap();
    assert!(!is_readable_now(&watch));
    for _ in 0..200 {
        for name in locks {
            acquire(name);
        }
    }
    assert!(
        !is_readable_now(&watch),
        "taking a lock beside the store wakes nobody"
    );

    let settings = shared.join(seeddesk_core::vm_slots::MUTATOR_SETTINGS_FILE_NAME);
    for _ in 0..2 {
        seeddesk_atomic_file::write(&settings, "{}").unwrap();
        assert!(is_readable_now(&watch));
        let replaced = watch.take().unwrap();
        assert!(replaced.settings && !replaced.resync, "{replaced:?}");
    }
    append_bytes(&settings, b" ");
    let edited = watch.take().unwrap();
    assert!(edited.settings && !edited.resync, "{edited:?}");
    // The watches retired by each replacement report their own end, which
    // is no news.
    let retired = watch.take().unwrap();
    assert!(!retired.settings && !retired.resync, "{retired:?}");
    assert!(!is_readable_now(&watch));
}

#[test]
fn lock_diagnostics_are_quiet_and_stage_creator_close_restarts_discovery() {
    seeddesk_test_seal::seal_test!();
    let (_temporary, store) = test_chat_store();
    let mut watch = super::store::StoreWatch::new(store.clone()).unwrap();
    let identity = "00000000000000000000000000abcd02";
    seeddesk_atomic_file::write(
        store
            .directory
            .join(format!("{identity}.owner.lock.provenance")),
        "diagnostic",
    )
    .unwrap();
    assert!(watch.take().unwrap().chats.is_empty());
    seeddesk_atomic_file::write(
        store
            .directory
            .join(format!("{identity}.future-sidecar-v2")),
        "record",
    )
    .unwrap();
    assert!(
        watch.take().unwrap().metadata.contains(identity),
        "a future durable record must still invalidate an older consumer"
    );
    seeddesk_atomic_file::write(store.worktree_usage_path(identity), "{}").unwrap();
    assert!(
        watch.take().unwrap().chats.is_empty(),
        "a window's own disk measurement is no news to measure the chat again"
    );
    let directory = store.stage_directory().unwrap();
    let mut creator = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(directory.join(stage_ready_name(identity)))
        .unwrap();
    creator.write_all(b"committed stage").unwrap();
    assert!(watch.take().unwrap().catalog);
    drop(creator);
    let closed = watch.take().unwrap();
    assert!(
        closed.catalog,
        "a creator ending must not require whole-store polling"
    );
    assert!(closed.chats.contains(identity));
}

#[test]
fn shutdown_delivers_an_already_published_reply_and_never_waits_for_another() {
    seeddesk_test_seal::seal_test!();
    let (send, receive) = mpsc::sync_channel(1);
    let stop = seeddesk_wait::Flag::new().unwrap();
    send.send(42).unwrap();
    stop.raise();
    assert_eq!(
        receive
            .recv_with_stop(&stop, &seeddesk_wait::Forever)
            .unwrap()
            .unwrap(),
        Some(42),
        "an acknowledged operation must not lose its queued reply to shutdown"
    );
    assert_eq!(
        receive
            .recv_with_stop(&stop, &seeddesk_wait::Forever)
            .unwrap()
            .unwrap(),
        None,
        "shutdown never waits for a reply that has not been published"
    );
}

use super::{Cancellation, ReadTask, Reads};
use std::path::Path;
use std::sync::{atomic::AtomicUsize, atomic::Ordering, mpsc, Arc};

/// Keep admission's worker entry under the test's control. No thread, real
/// storage call or clock advances until the test invokes this step.
fn stepped<T: Send + 'static>(
    reads: &mut Reads,
    read: impl FnOnce(&Cancellation, &Path) -> Result<T, String> + Send + 'static,
) -> (ReadTask<T>, impl FnOnce(&Path)) {
    let (cancellation, work) = reads.prepare(read);
    let (send, result) = mpsc::channel();
    let task = ReadTask {
        result,
        cancellation,
        operation: Some("opening the picture"),
    };
    (task, move |path| {
        let _ = send.send(work(path));
    })
}

#[test]
fn a_superseded_pending_read_never_enters_the_reader() {
    let mut reads = Reads::new();
    let entered = Arc::new(AtomicUsize::new(0));
    let seen = entered.clone();
    let (old, start_old) = stepped(&mut reads, move |_, _| {
        seen.fetch_add(1, Ordering::Relaxed);
        Ok(1)
    });
    let (new, start_new) = stepped(&mut reads, |cancel, path| {
        assert!(!cancel.is_cancelled());
        // The reader sees admission's held path, not the original user path.
        // descriptor-path: in-process this test only compares the reader's path
        assert_eq!(path, Path::new("/proc/self/fd/123"));
        Ok(2)
    });
    start_old(Path::new("old"));
    // descriptor-path: in-process this synthetic path goes only to the stepped Rust reader
    start_new(Path::new("/proc/self/fd/123"));
    assert_eq!(entered.load(Ordering::Relaxed), 0);
    assert_eq!(old.poll(), None);
    assert_eq!(new.finish(), Ok(2));
}

#[test]
fn explicit_task_cancel_and_drop_reach_the_same_cooperative_checks() {
    let mut reads = Reads::new();
    let entered = Arc::new(AtomicUsize::new(0));
    for drop_task in [false, true] {
        let seen = entered.clone();
        let (task, start) = stepped(&mut reads, move |_, _| {
            seen.fetch_add(1, Ordering::Relaxed);
            Ok(1)
        });
        if drop_task {
            drop(task);
            start(Path::new("picture"));
        } else {
            task.cancel();
            start(Path::new("picture"));
            assert_eq!(task.poll(), None);
        }
    }
    assert_eq!(entered.load(Ordering::Relaxed), 0);
}

#[test]
fn cancellation_after_reader_entry_releases_its_payload_before_reply() {
    struct Payload(Arc<AtomicUsize>);
    impl Drop for Payload {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
    let drops = Arc::new(AtomicUsize::new(0));
    let payload = Payload(drops.clone());
    let mut reads = Reads::new();
    let (task, start) = stepped(&mut reads, move |stop, _| {
        assert!(!stop.is_cancelled());
        // The worker is already inside an opaque decoder when cancelled.
        stop.cancel();
        assert!(stop.is_cancelled());
        Ok(payload)
    });
    start(Path::new("picture"));
    assert_eq!(drops.load(Ordering::Relaxed), 1);
    assert!(task.poll().is_none());
}

#[test]
fn supersession_hides_already_queued_success_error_and_disconnect() {
    for answer in [Some(Ok(7)), Some(Err("unreadable".into())), None] {
        let mut reads = Reads::new();
        let completed = answer.is_some();
        let (task, start) = stepped(&mut reads, move |_, _| answer.unwrap());
        // Finish before cancellation to exercise the task's second fence,
        // rather than only the worker's pre-reply check.
        if completed {
            start(Path::new("picture"));
        } else {
            drop(start);
        }
        reads.cancel();
        assert_eq!(task.poll(), None);
    }
}

#[test]
fn cancelling_and_closing_one_owner_preserve_other_owners_and_fresh_retries() {
    let (mut one, mut two) = (Reads::new(), Reads::new());
    let (abandoned, start_abandoned) = stepped(&mut one, |_, _| Ok(1));
    let (other, start_other) = stepped(&mut two, |stop, _| {
        assert!(!stop.is_cancelled());
        Ok(2)
    });
    one.cancel();
    start_abandoned(Path::new("abandoned"));
    assert_eq!(abandoned.poll(), None);
    let (retry, start_retry) = stepped(&mut one, |stop, _| {
        assert!(!stop.is_cancelled());
        Ok(3)
    });
    start_retry(Path::new("retry"));
    assert_eq!(retry.finish(), Ok(3));
    let (closed, start_closed) = stepped(&mut one, |_, _| Ok(4));
    drop(one);
    start_closed(Path::new("closed"));
    assert_eq!(closed.poll(), None);
    start_other(Path::new("other"));
    assert_eq!(other.finish(), Ok(2));
}

#[test]
fn current_failure_and_stopped_reader_are_reported_without_retry() {
    let mut reads = Reads::new();
    let (failed, start) = stepped::<()>(&mut reads, |_, _| Err("unreadable".into()));
    start(Path::new("picture"));
    assert_eq!(failed.poll(), Some(Err("unreadable".into())));
    let (stopped, start) = stepped::<()>(&mut reads, |_, _| unreachable!());
    drop(start);
    assert!(stopped
        .poll()
        .unwrap()
        .unwrap_err()
        .contains("opening the picture"));
}

#[test]
fn a_controlled_receiver_preserves_the_legacy_task_shape() {
    let (send, receive) = mpsc::channel();
    let task = ReadTask::from_receiver(receive);
    assert_eq!(task.poll(), None);
    send.send(Ok(9)).unwrap();
    assert_eq!(task.finish(), Ok(9));
}

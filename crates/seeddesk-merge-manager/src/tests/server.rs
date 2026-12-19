use super::activity::test_activity_stream;
use super::*;

pub(super) static UNIX_LISTENER_TEST_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn protocol_labels_reject_control_characters() {
    assert!(validate_label("hello\nworld", "title").is_err());
    assert!(validate_label("normal title", "title").is_ok());
}

#[test]
fn bounded_unix_connect_times_out_when_accept_backlog_is_full() {
    let _listener_guard = UNIX_LISTENER_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let directory = TempDir::new().unwrap();
    let socket_path = directory.path().join("backlog.sock");
    let listener = UnixListener::bind(&socket_path).unwrap();
    assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 1) }, 0);
    let mut queued = Vec::new();
    let mut saturation_error = None;
    for _ in 0..8 {
        match connect_unix_with_timeout(&socket_path, Duration::from_millis(40)) {
            Ok(stream) => queued.push(stream),
            Err(error) => {
                saturation_error = Some(error);
                break;
            }
        }
    }
    let error = saturation_error.expect("listen(1) backlog never saturated");
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    // The listener never accepts: TimedOut proves the connection respected
    // its deadline. Descheduling this test after it returns is not a failure
    // of the socket's timeout contract.
    assert!(!queued.is_empty());
}

#[test]
fn a_subscriber_is_sent_exactly_what_it_has_not_been_sent() {
    let (state, publisher) = test_activity_stream("stream-1");
    publisher.publish(&["one".to_owned(), "two".to_owned()]);
    let running = state.lock().unwrap().activity.clone().unwrap();

    let first = activity_update(Some(&running), None).expect("a new watcher is owed the window");
    assert_eq!(
        first.lines.len(),
        2,
        "a watcher which knows nothing gets the retained window"
    );
    let cursor = ActivityCursor::of(&first, None);
    assert_eq!(cursor.sequence, 2);
    assert!(
        activity_update(Some(&running), Some(&cursor)).is_none(),
        "a watcher which is current is owed nothing"
    );

    publisher.publish(&["three".to_owned()]);
    let running = state.lock().unwrap().activity.clone().unwrap();
    let next = activity_update(Some(&running), Some(&cursor)).expect("the new line is owed");
    assert_eq!(
        next.lines
            .iter()
            .map(|line| line.text.clone())
            .collect::<Vec<_>>(),
        vec!["three".to_owned()],
        "only what the watcher has not seen is sent again"
    );
    let cursor = ActivityCursor::of(&next, Some(&cursor));
    assert_eq!(cursor.sequence, 3);

    publisher.finish();
    let finished = state.lock().unwrap().activity.clone().unwrap();
    let ending = activity_update(Some(&finished), Some(&cursor))
        .expect("the end of a run is worth a message of its own");
    assert!(ending.lines.is_empty());
    assert!(ending.finished);
    let cursor = ActivityCursor::of(&ending, Some(&cursor));
    assert_eq!(cursor.sequence, 3, "an ending message moves no line cursor");
    assert!(
        activity_update(Some(&finished), Some(&cursor)).is_none(),
        "a run only ends once"
    );

    let replacement = ActivityStream {
        stream_id: "stream-2".to_owned(),
        lines: Vec::new(),
        finished: false,
        ..finished
    };
    let started = activity_update(Some(&replacement), Some(&cursor))
        .expect("a watcher must hear that a different child is running now");
    assert_eq!(started.stream_id, "stream-2");
    assert!(activity_update(None, Some(&cursor)).is_none());
}

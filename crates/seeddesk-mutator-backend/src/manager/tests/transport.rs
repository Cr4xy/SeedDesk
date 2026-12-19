use super::*;

fn serve_one_manager_response(
    socket_path: &Path,
    response: ManagerResponse,
) -> thread::JoinHandle<()> {
    let listener = UnixListener::bind(socket_path).unwrap();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut request)
            .unwrap();
        assert_eq!(
            serde_json::from_str::<ManagerRequest>(&request).unwrap(),
            ManagerRequest::Ping
        );
        serde_json::to_writer(&mut stream, &response).unwrap();
        stream.write_all(b"\n").unwrap();
        stream.flush().unwrap();
    })
}

fn connect_to_unsolicited_manager_response(
    socket_path: &Path,
    response: ManagerResponse,
) -> (UnixStream, thread::JoinHandle<()>) {
    let listener = UnixListener::bind(socket_path).unwrap();
    let client = UnixStream::connect(socket_path).unwrap();
    let (ready_sender, ready_receiver) = mpsc::channel();
    let responder = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        serde_json::to_writer(&mut stream, &response).unwrap();
        stream.write_all(b"\n").unwrap();
        stream.flush().unwrap();
        stream.shutdown(std::net::Shutdown::Both).unwrap();
        ready_sender.send(()).unwrap();
    });
    ready_receiver
        .recv_timeout(Duration::from_secs(2))
        .expect("unsolicited manager response was not sent");
    (client, responder)
}

enum ManagerResponseReadStep {
    Bytes(Vec<u8>),
    TemporaryFailure(io::ErrorKind),
}

struct ScriptedManagerResponseReader {
    steps: VecDeque<ManagerResponseReadStep>,
}

impl Read for ScriptedManagerResponseReader {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let Some(step) = self.steps.pop_front() else {
            return Ok(0);
        };
        match step {
            ManagerResponseReadStep::Bytes(mut bytes) => {
                let count = output.len().min(bytes.len());
                output[..count].copy_from_slice(&bytes[..count]);
                if count < bytes.len() {
                    let remaining = bytes.split_off(count);
                    self.steps
                        .push_front(ManagerResponseReadStep::Bytes(remaining));
                }
                Ok(count)
            }
            ManagerResponseReadStep::TemporaryFailure(kind) => Err(io::Error::from(kind)),
        }
    }
}

#[test]
fn candidate_response_wait_retries_temporary_failures_without_losing_the_frame() {
    let expected = ManagerResponse::Pong {
        protocol_version: MERGE_MANAGER_PROTOCOL_VERSION,
        manager_pid: 42,
        build_id: "test-build".to_owned(),
    };
    let mut first_half = serde_json::to_vec(&expected).unwrap();
    first_half.push(b'\n');
    let second_half = first_half.split_off(first_half.len() / 2);
    let mut reader = BufReader::new(ScriptedManagerResponseReader {
        steps: VecDeque::from([
            ManagerResponseReadStep::Bytes(first_half),
            ManagerResponseReadStep::TemporaryFailure(io::ErrorKind::WouldBlock),
            ManagerResponseReadStep::TemporaryFailure(io::ErrorKind::TimedOut),
            ManagerResponseReadStep::TemporaryFailure(io::ErrorKind::WouldBlock),
            ManagerResponseReadStep::Bytes(second_half),
        ]),
    });

    assert_eq!(
        read_manager_response_with_retries(&mut reader, CANDIDATE_MANAGER_RESPONSE_READ_RETRIES,)
            .unwrap(),
        expected
    );

    let mut reader = BufReader::new(ScriptedManagerResponseReader {
        steps: (0..=CANDIDATE_MANAGER_RESPONSE_READ_RETRIES)
            .map(|_| ManagerResponseReadStep::TemporaryFailure(io::ErrorKind::WouldBlock))
            .collect(),
    });
    let error =
        read_manager_response_with_retries(&mut reader, CANDIDATE_MANAGER_RESPONSE_READ_RETRIES)
            .unwrap_err();
    let detail = format!("{error:#}");
    assert!(detail.contains("the merge manager did not answer in time"));
    assert!(!detail.contains("Resource temporarily unavailable"));
}

#[test]
fn manager_ping_treats_only_the_exact_capacity_error_as_liveness() {
    let directory = tempfile::tempdir().unwrap();

    let unsolicited_capacity_path = directory.path().join("unsolicited-capacity.sock");
    let (stream, responder) = connect_to_unsolicited_manager_response(
        &unsolicited_capacity_path,
        ManagerResponse::Error {
            message: MERGE_MANAGER_CAPACITY_ERROR_MESSAGE.to_owned(),
        },
    );
    assert!(manager_ping_connected(stream).is_ok());
    responder.join().unwrap();

    let unsolicited_unrelated_path = directory.path().join("unsolicited-unrelated.sock");
    let (stream, responder) = connect_to_unsolicited_manager_response(
        &unsolicited_unrelated_path,
        ManagerResponse::Error {
            message: "some unsolicited manager failure".to_owned(),
        },
    );
    assert!(manager_ping_connected(stream).is_err());
    responder.join().unwrap();

    let capacity_path = directory.path().join("capacity.sock");
    let responder = serve_one_manager_response(
        &capacity_path,
        ManagerResponse::Error {
            message: MERGE_MANAGER_CAPACITY_ERROR_MESSAGE.to_owned(),
        },
    );
    assert!(manager_ping(&capacity_path).is_ok());
    responder.join().unwrap();

    let unrelated_path = directory.path().join("unrelated.sock");
    let responder = serve_one_manager_response(
        &unrelated_path,
        ManagerResponse::Error {
            message: "some unrelated manager failure".to_owned(),
        },
    );
    assert!(manager_ping(&unrelated_path).is_err());
    responder.join().unwrap();

    let wrong_version_path = directory.path().join("wrong-version.sock");
    let responder = serve_one_manager_response(
        &wrong_version_path,
        ManagerResponse::Pong {
            protocol_version: MERGE_MANAGER_PROTOCOL_VERSION.saturating_add(1),
            manager_pid: std::process::id(),
            build_id: build_id().to_owned(),
        },
    );
    assert!(manager_ping(&wrong_version_path).is_err());
    responder.join().unwrap();

    let action_path = directory.path().join("ordinary-round-trip.sock");
    let responder = serve_one_manager_response(
        &action_path,
        ManagerResponse::Error {
            message: MERGE_MANAGER_CAPACITY_ERROR_MESSAGE.to_owned(),
        },
    );
    assert!(manager_round_trip(&action_path, &ManagerRequest::Ping).is_err());
    responder.join().unwrap();
}

#[test]
fn manager_feed_queue_applies_backpressure_before_it_can_grow() {
    let (sender, _receiver) = mpsc::sync_channel(MAX_QUEUED_MANAGER_EVENTS);
    for index in 0..MAX_QUEUED_MANAGER_EVENTS {
        sender
            .try_send(ManagerFeedMessage::Offline(index.to_string()))
            .unwrap();
    }
    assert!(matches!(
        sender.try_send(ManagerFeedMessage::Offline("overflow".to_owned())),
        Err(TrySendError::Full(ManagerFeedMessage::Offline(detail))) if detail == "overflow"
    ));
}

fn test_event_response(event_id: u64) -> ManagerResponse {
    ManagerResponse::Event {
        event: ManagerEvent {
            event_id,
            timestamp_unix_ms: event_id,
            kind: ManagerEventKind::CanonicalObserved {
                branch: "main".to_owned(),
                oid: "a".repeat(40),
                clean: true,
            },
        },
    }
}

pub(super) fn test_response_lines(responses: impl IntoIterator<Item = ManagerResponse>) -> Vec<u8> {
    let mut bytes = Vec::new();
    for response in responses {
        serde_json::to_writer(&mut bytes, &response).unwrap();
        bytes.push(b'\n');
    }
    bytes
}

fn test_feed_event_ids(message: &ManagerFeedMessage) -> Vec<u64> {
    match message {
        ManagerFeedMessage::Events(events) => events.iter().map(|event| event.event_id).collect(),
        other => panic!("expected events, got {other:?}"),
    }
}

fn test_pong() -> ManagerResponse {
    ManagerResponse::Pong {
        protocol_version: MERGE_MANAGER_PROTOCOL_VERSION,
        manager_pid: 42,
        build_id: "test-build".to_owned(),
    }
}

#[test]
fn events_already_received_travel_to_the_window_together() {
    let bytes = test_response_lines((1..=100).map(test_event_response).chain([test_pong()]));
    let mut reader = BufReader::with_capacity(bytes.len(), io::Cursor::new(bytes));

    let first = read_manager_response(&mut reader).unwrap();
    let (message, read_past) = manager_feed_message(&mut reader, first).unwrap();
    assert_eq!(
        test_feed_event_ids(&message),
        (1..=64).collect::<Vec<_>>(),
        "a full message of what had already arrived"
    );
    assert!(read_past.is_none());

    let next = read_manager_response(&mut reader).unwrap();
    let (message, read_past) = manager_feed_message(&mut reader, next).unwrap();
    assert_eq!(
        test_feed_event_ids(&message),
        (65..=100).collect::<Vec<_>>()
    );
    assert_eq!(
        read_past,
        Some(test_pong()),
        "what is not an event travels alone"
    );
    let (message, read_past) = manager_feed_message(&mut reader, test_pong()).unwrap();
    assert!(matches!(
        message,
        ManagerFeedMessage::Payload(ManagerResponse::Pong { .. })
    ));
    assert!(read_past.is_none());
}

#[test]
fn an_event_the_manager_has_only_just_sent_is_not_held_for_company() {
    // Reading any further would fail, as waiting on a quiet manager would
    // block: the event goes on without it.
    let mut reader = BufReader::new(ScriptedManagerResponseReader {
        steps: VecDeque::from([
            ManagerResponseReadStep::Bytes(test_response_lines([test_event_response(7)])),
            ManagerResponseReadStep::TemporaryFailure(io::ErrorKind::WouldBlock),
        ]),
    });
    let first = read_manager_response(&mut reader).unwrap();
    let (message, read_past) = manager_feed_message(&mut reader, first).unwrap();
    assert_eq!(test_feed_event_ids(&message), [7]);
    assert!(read_past.is_none());
}

#[test]
fn a_subscription_delivers_a_replayed_history_whole_and_in_order() {
    let directory = tempfile::tempdir().unwrap();
    let socket_path = directory.path().join("manager.sock");
    let listener = UnixListener::bind(&socket_path).unwrap();
    let manager = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut request)
            .unwrap();
        assert_eq!(
            serde_json::from_str::<ManagerRequest>(&request).unwrap(),
            ManagerRequest::Subscribe {
                after_event_id: Some(0)
            }
        );
        stream
            .write_all(&test_response_lines(
                (1..=1_000).map(test_event_response).chain([test_pong()]),
            ))
            .unwrap();
    });
    let (sender, feed) = mpsc::sync_channel(MAX_QUEUED_MANAGER_EVENTS);
    let subscription = thread::spawn(move || stream_manager_events(&socket_path, Some(0), &sender));

    let mut delivered = Vec::new();
    loop {
        match feed.recv_timeout(Duration::from_secs(30)).unwrap() {
            ManagerFeedMessage::Events(events) => {
                assert!(events.len() <= MANAGER_EVENTS_PER_FEED_MESSAGE);
                delivered.extend(events.iter().map(|event| event.event_id));
            }
            ManagerFeedMessage::Payload(ManagerResponse::Pong { .. }) => break,
            other => panic!("unexpected feed message {other:?}"),
        }
    }
    assert_eq!(delivered, (1..=1_000).collect::<Vec<_>>());
    manager.join().unwrap();
    assert!(
        subscription.join().unwrap().is_err(),
        "the manager closing the stream ends the subscription"
    );
}

#[test]
fn only_complete_snapshots_are_exempt_from_the_response_byte_limit() {
    let bytes = test_response_lines([ManagerResponse::Error {
        message: "x".repeat(MAX_MERGE_MANAGER_MESSAGE_BYTES),
    }]);
    let error = read_manager_response(&mut std::io::Cursor::new(bytes)).unwrap_err();
    assert!(error
        .to_string()
        .contains("response exceeded its protocol limit"));

    let mut bytes = test_response_lines([ManagerResponse::Snapshot {
        snapshot: Box::new(test_manager_snapshot(ManagerPhase::Idle)),
    }]);
    bytes.pop();
    let error = read_manager_response(&mut std::io::Cursor::new(bytes)).unwrap_err();
    assert!(error.to_string().contains("not newline terminated"));
}

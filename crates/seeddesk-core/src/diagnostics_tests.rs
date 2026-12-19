use super::*;

#[test]
fn full_broker_events_survive_a_display_manager_discarding_stdout() {
    const CHILD: &str = "SEEDDESK_TEST_BROKER_LOG_STREAM";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "diagnostics::tests::full_broker_events_survive_a_display_manager_discarding_stdout",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("RUST_LOG", "seeddesk=info,warn")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let records: Vec<serde_json::Value> = String::from_utf8(output.stderr)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(records.len(), 2);
        assert_eq!(
            records[0]["fields"]["event"],
            "session_authentication_prompt"
        );
        assert_eq!(records[0]["fields"]["style"], "masked");
        assert_eq!(
            records[1]["fields"]["event"],
            "session_authentication_answered"
        );
        assert_eq!(records[1]["fields"]["outcome"], "accepted");
        for record in records {
            assert_eq!(record["span"]["run_id"], "display-manager-session");
        }
    } else {
        let identity = RunIdentity {
            run_id: "display-manager-session".into(),
            build_id: "fixture-build".into(),
            pid: std::process::id(),
        };
        initialize(&identity);
        let span = tracing::info_span!("broker", run_id = %identity.run_id);
        let _entered = span.enter();
        tracing::info!(event = "session_authentication_prompt", style = "masked");
        tracing::info!(
            event = "session_authentication_answered",
            outcome = "accepted"
        );
    }
}

#[test]
fn missing_notify_socket_is_a_hard_error() {
    let error = notify_systemd_at(None, "READY=1").unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
}

#[test]
fn notify_address_forms_are_unambiguous() {
    assert_eq!(
        notify_target(Path::new("@seeddesk-notify")),
        NotifyTarget::Abstract(b"seeddesk-notify")
    );
    let path = Path::new("/run/systemd/notify");
    assert_eq!(notify_target(path), NotifyTarget::Filesystem(path));
}

#[test]
fn native_datagrams_encode_one_entry_and_never_supply_trusted_fields() {
    assert_eq!(
        journal_datagram("ready", 6).unwrap(),
        b"PRIORITY=6\nSYSLOG_IDENTIFIER=seeddesk\nMESSAGE=ready\n"
    );
    let message = "one\n_SYSTEMD_UNIT=forged.service\n\0two";
    let mut expected = b"PRIORITY=3\nSYSLOG_IDENTIFIER=seeddesk\nMESSAGE\n".to_vec();
    expected.extend_from_slice(&(message.len() as u64).to_le_bytes());
    expected.extend_from_slice(message.as_bytes());
    expected.push(b'\n');
    assert_eq!(journal_datagram(message, 3).unwrap(), expected);
    assert!(journal_datagram("ready", 8).is_err());
    assert!(journal_datagram(&"x".repeat(MAX_JOURNAL_MESSAGE_BYTES + 1), 6).is_err());
}

#[test]
fn native_broker_layer_keeps_only_allowlisted_event_names_and_priorities() {
    use std::sync::{Arc, Mutex};
    struct Capture(Arc<Mutex<Vec<(String, u8)>>>);
    impl<S: tracing::Subscriber> Layer<S> for Capture {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _: tracing_subscriber::layer::Context<'_, S>,
        ) {
            if let Some(message) = broker_journal_message(event) {
                self.0.lock().unwrap().push(message);
            }
        }
    }
    let records = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(Capture(Arc::clone(&records)));
    tracing::subscriber::with_default(subscriber, || {
        tracing::info!(event = "ready", path = "/private", "private message");
        tracing::warn!(event = "desktop_reload_failed", error = "private failure");
        tracing::info!(event = "not_allowlisted", "ignore");
        tracing::info!("no event field");
    });
    assert_eq!(
        *records.lock().unwrap(),
        [
            (r#"{"fields":{"event":"ready"}}"#.into(), 6),
            (r#"{"fields":{"event":"desktop_reload_failed"}}"#.into(), 4),
        ]
    );
}

#[test]
fn output_outside_the_journal_is_filed_under_the_desktop_identity() {
    use std::io::{Read, Seek};
    let directory = tempfile::tempdir().unwrap();
    let socket = directory.path().join("stdout");
    let journal = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let session_log = tempfile::tempfile().unwrap();
    let console = journal_stream_at(&socket, "seeddesk").unwrap();
    let mut console_end = journal.accept().unwrap().0;
    assert_eq!(
        file_output_in_journal_at(
            &socket,
            "seeddesk",
            &[session_log.as_raw_fd(), console.as_raw_fd()]
        )
        .unwrap(),
        1,
        "only the session log moves"
    );
    (&session_log)
        .write_all(b"{\"fields\":{\"event\":\"desktop_event_failed\"}}\n")
        .unwrap();
    drop(session_log);
    let mut filed = String::new();
    journal
        .accept()
        .unwrap()
        .0
        .read_to_string(&mut filed)
        .unwrap();
    assert_eq!(
        filed, "seeddesk\n\n6\n1\n0\n0\n0\n{\"fields\":{\"event\":\"desktop_event_failed\"}}\n",
        "the journal reads its identity from the header, then every line after it"
    );
    (&console).write_all(b"kept\n").unwrap();
    drop(console);
    let mut kept = String::new();
    console_end.read_to_string(&mut kept).unwrap();
    assert_eq!(kept, "seeddesk\n\n6\n1\n0\n0\n0\nkept\n");

    let mut alone = tempfile::tempfile().unwrap();
    assert!(
        file_output_in_journal_at(
            &directory.path().join("absent"),
            "seeddesk",
            &[alone.as_raw_fd()]
        )
        .is_err(),
        "a missing journal leaves the streams in place"
    );
    alone.write_all(b"still here").unwrap();
    alone.rewind().unwrap();
    let mut read = String::new();
    alone.read_to_string(&mut read).unwrap();
    assert_eq!(read, "still here");
}

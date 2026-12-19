use super::*;

#[test]
fn a_crash_retains_application_stderr_when_the_display_manager_uses_a_file() {
    use std::io::{Seek, Write};
    use std::os::fd::AsRawFd;

    let mut stream = tempfile::tempfile().unwrap();
    stream.write_all(b"older session messages\n").unwrap();
    let failure = b"fixture-app: cannot connect to the display\n";
    stream.write_all(failure).unwrap();
    let writer_position = stream.stream_position().unwrap();
    // descriptor-path: in-process the test reads its own stream through the reader under test
    let path = PathBuf::from(format!("/proc/self/fd/{}", stream.as_raw_fd()));

    let tail = application_crash_session_stderr(&path, failure.len()).unwrap();
    assert!(
        tail.ends_with(std::str::from_utf8(failure).unwrap()),
        "{tail}"
    );
    assert!(!tail.contains("older session messages"), "{tail}");
    assert!(tail.contains("may include earlier messages and other applications"));
    assert_eq!(stream.stream_position().unwrap(), writer_position);
    stream.write_all(b"next message\n").unwrap();
    let all = application_crash_session_stderr(&path, 1024).unwrap();
    assert!(all.ends_with("fixture-app: cannot connect to the display\nnext message\n"));
}

#[test]
fn crash_capture_never_consumes_a_live_session_socket() {
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;

    let (mut writer, mut reader) = std::os::unix::net::UnixStream::pair().unwrap();
    writer.write_all(b"retained").unwrap();
    // descriptor-path: in-process the test reads its own socket through the reader under test
    let path = PathBuf::from(format!("/proc/self/fd/{}", reader.as_raw_fd()));
    let error = application_crash_session_stderr(&path, 1024).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::Unsupported);
    let mut bytes = [0; 8];
    reader.read_exact(&mut bytes).unwrap();
    assert_eq!(&bytes, b"retained");
}

fn crash(report: ApplicationCrashReport) -> ApplicationCrash {
    ApplicationCrash {
        report,
        output: None,
    }
}

fn report(incident_id: &str) -> ApplicationCrashReport {
    ApplicationCrashReport {
        schema: APPLICATION_CRASH_SCHEMA,
        incident_id: incident_id.to_owned(),
        application_id: "mutator".to_owned(),
        build_id: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        process_role: ApplicationProcessRole::Window,
        outcome: ApplicationExitOutcome::Signal { signal: 9 },
        occurred_unix_ms: 1_790_000_000_123,
        lifetime_millis: 412,
        run_id: "session-1".to_owned(),
        broker_build_id: "broker-build".to_owned(),
        pid: 1245,
        start_ticks: Some(9876),
        executable_device: 8,
        executable_inode: 99,
    }
}

/// Guards against a 17-second busy-disk fsync stall on the broker loop that lost a live window;
/// recording may only enqueue, never even creating the incident directory on the compositor thread.
#[test]
fn recording_a_crash_leaves_the_disk_to_the_recorder_threads() {
    let (sender, receiver) = mpsc::sync_channel(APPLICATION_CRASH_QUEUE_CAPACITY);
    let recorder = ApplicationCrashRecorder { sender };
    let incident_id = "0123456789abcdef0123456789abcdef";

    recorder
        .record(crash(report(incident_id)))
        .expect("a crash is handed to the publisher without touching the disk");

    let handed = receiver
        .try_recv()
        .expect("the publisher receives the report");
    assert_eq!(handed.report.incident_id, incident_id);
    assert!(
        !Path::new(APPLICATION_CRASH_DIRECTORY)
            .join(incident_id)
            .exists(),
        "the incident directory is the publisher's to create"
    );
}

/// A publisher that is still behind refuses the next crash rather than have
/// the broker loop write it, and says why; no incident is then announced that
/// nothing will record.
#[test]
fn a_recorder_that_is_behind_refuses_instead_of_writing_on_the_broker_loop() {
    let (sender, receiver) = mpsc::sync_channel(1);
    let recorder = ApplicationCrashRecorder { sender };
    recorder
        .record(crash(report("0123456789abcdef0123456789abcdef")))
        .unwrap();

    let error = recorder
        .record(crash(report("fedcba9876543210fedcba9876543210")))
        .unwrap_err();
    assert!(error.to_string().contains("still writing"), "{error:#}");
    assert_eq!(
        receiver.try_iter().count(),
        1,
        "only the first crash was queued"
    );

    drop(receiver);
    let error = recorder
        .record(crash(report("00112233445566778899aabbccddeeff")))
        .unwrap_err();
    assert!(error.to_string().contains("has stopped"), "{error:#}");
}

#[test]
fn an_invalid_crash_report_is_refused_before_it_is_queued() {
    let (sender, receiver) = mpsc::sync_channel(APPLICATION_CRASH_QUEUE_CAPACITY);
    let recorder = ApplicationCrashRecorder { sender };
    assert!(recorder.record(crash(report("../escape"))).is_err());
    assert!(receiver.try_recv().is_err());
}

#[test]
fn crash_paths_are_owned_by_the_running_broker_with_capsule_modes() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("report.json");
    seeddesk_atomic_file::write(&file, b"fixture").unwrap();
    let uid = unsafe { libc::geteuid() };
    let gid = unsafe { libc::getegid() };
    secure_application_crash_path(directory.path(), gid, 0o750).unwrap();
    secure_application_crash_path(&file, gid, 0o640).unwrap();
    for (path, mode) in [(directory.path(), 0o750), (file.as_path(), 0o640)] {
        let metadata = fs::metadata(path).unwrap();
        assert_eq!(
            (
                metadata.uid(),
                metadata.gid(),
                metadata.permissions().mode() & 0o777
            ),
            (uid, gid, mode)
        );
    }
}

/// The capsule freezes only what the journal attributes to this account: the
/// `seeddesk` identifier binds to the account's UID, or to root within the
/// account's fixed SeedDesk units, and never selects a line by itself.
#[test]
fn the_crash_journal_window_keeps_only_this_accounts_seeddesk_lines() {
    let writers = SeedDeskJournalWriters::new(1000, Some("seedtest"), "");
    let arguments = application_crash_journal_arguments(&writers, "--since=@1", "--until=@2");
    assert!(!arguments
        .iter()
        .any(|argument| argument.starts_with("--identifier")));
    assert_eq!(
        arguments,
        [
            "--since=@1",
            "--until=@2",
            "--lines=4096",
            "--output=short-iso-precise",
            "--show-cursor",
            "--no-pager",
            "SYSLOG_IDENTIFIER=seeddesk",
            "_UID=1000",
            "+",
            "SYSLOG_IDENTIFIER=seeddesk",
            "_UID=0",
            "_SYSTEMD_UNIT=seeddesk-login@seedtest.service",
            "_SYSTEMD_UNIT=seeddesk.service",
        ]
    );
}

/// systemd-coredump records crashes with the crashed process's credentials, so the query filters by
/// this account's UID and excludes all other UIDs including root.
#[test]
fn the_crash_coredump_query_keeps_only_entries_recorded_from_this_account() {
    let arguments = application_crash_coredump_arguments(1000, 1245, "--since=@1", "--until=@2");
    assert_eq!(
        arguments,
        [
            "--no-pager",
            "--no-legend",
            "--reverse",
            "-1",
            "--since=@1",
            "--until=@2",
            "info",
            "1245",
            "_UID=1000",
        ]
    );
    let uid_matches: Vec<_> = arguments
        .iter()
        .filter(|argument| argument.starts_with("_UID="))
        .collect();
    assert_eq!(
        uid_matches,
        ["_UID=1000"],
        "no other account's UID is accepted"
    );
}

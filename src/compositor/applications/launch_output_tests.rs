use super::*;

/// The last words of the holder in the incident this capture exists for.
const HOLDER_REFUSAL: &str = "the session bus holder received an unknown option";

fn report(process_role: ApplicationProcessRole, pid: u32) -> ApplicationCrashReport {
    ApplicationCrashReport {
        schema: APPLICATION_CRASH_SCHEMA,
        incident_id: "0123456789abcdef0123456789abcdef".to_owned(),
        application_id: "fixture-app".to_owned(),
        build_id: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        process_role,
        outcome: ApplicationExitOutcome::ExitCode { code: 1 },
        occurred_unix_ms: 1_790_000_000_123,
        lifetime_millis: 30,
        run_id: "session-1".to_owned(),
        broker_build_id: "broker-build".to_owned(),
        pid,
        start_ticks: None,
        executable_device: 8,
        executable_inode: 99,
    }
}

fn run_launch(
    application_id: &str,
    start: &ApplicationStart,
    script: &str,
) -> (Arc<LaunchOutput>, ExitStatus, u32) {
    let directory = tempfile::tempdir().unwrap();
    // A regular file stands in for the launch's `cgroup.procs`: the spawner
    // writes the program's PID into it before exec, as into the real one.
    let group = directory.path().join("launch-1");
    fs::create_dir(&group).unwrap();
    let procs = group.join("cgroup.procs");
    seeddesk_atomic_file::write(&procs, b"").unwrap();
    let (output, writer) = open_launch_output(application_id, start.half, false).unwrap();
    let mut command = ChildCommand::new(Program::path("/bin/sh"));
    command.arg("-c").arg(script);
    let mut child =
        crate::spawner::spawn_broker(&command, &procs, launch_streams(start, &writer)).unwrap();
    // As in `start`: the broker keeps no writer of its own.
    drop(writer);
    let pid = child.id();
    output.started(pid);
    let status = child.wait().unwrap();
    (output, status, pid)
}

/// The broker's own error stream in the incident: the journal's socket, which
/// a capsule must never read from.
fn session_stream_that_is_a_socket() -> String {
    use std::os::fd::AsRawFd;
    let (_writer, reader) = std::os::unix::net::UnixStream::pair().unwrap();
    // descriptor-path: in-process the test reads its own socket through the reader under test
    let path = PathBuf::from(format!("/proc/self/fd/{}", reader.as_raw_fd()));
    application_crash_session_stderr(&path, APPLICATION_CRASH_SESSION_BYTES)
        .map_err(|error| format!("Session error stream unavailable: {error}\n"))
        .unwrap_err()
}

fn evidence_of(output: &LaunchOutput, role: ApplicationProcessRole, pid: u32) -> String {
    let session = session_stream_that_is_a_socket();
    assert!(session.contains("not a regular file"), "{session}");
    // The journal window overflowing, as it did, leaves its section full.
    let journal = "x".repeat(APPLICATION_CRASH_JOURNAL_BYTES);
    String::from_utf8(
        application_crash_evidence(
            &report(role, pid),
            Some(output),
            &session,
            &journal,
            "Capture unavailable: fixture\n",
        )
        .unwrap(),
    )
    .unwrap()
}

fn application_output_section(evidence: &str) -> &str {
    let heading = format!("\n## {APPLICATION_OUTPUT_SECTION}\n\n");
    let start = evidence
        .find(&heading)
        .unwrap_or_else(|| panic!("the capsule has no application output:\n{evidence}"))
        + heading.len();
    let end = evidence[start..]
        .find("\n## ")
        .map_or(evidence.len(), |end| start + end);
    &evidence[start..end]
}

/// Background halves whose holder refuses and exits 1 immediately must receive real regular-file
/// streams rather than `/dev/null` so capsules capture their error output.
#[test]
fn a_background_half_that_writes_and_exits_1_leaves_its_words_in_the_capsule() {
    let start = ApplicationStart::background_half(None);
    let (output, status, pid) = run_launch(
        "fixture-tracker",
        &start,
        &format!("printf 'ready\\n'; printf '%s\\n' 'Error: {HOLDER_REFUSAL}' >&2; exit 1"),
    );
    assert_eq!(status.code(), Some(1));

    let evidence = evidence_of(&output, ApplicationProcessRole::Background, pid);
    let section = application_output_section(&evidence);
    assert!(section.contains(HOLDER_REFUSAL), "{section}");
    assert!(
        section.contains("ready"),
        "standard output is kept beside standard error:\n{section}"
    );
    assert!(
        evidence.contains("not a regular file"),
        "the session stream still says what it was:\n{evidence}"
    );
}

/// Verifies a grandchild inside the holder and Bubblewrap inherits the launch output pipe so its
/// stderr reaches the capsule and nothing leaks to the broker's own stream.
#[test]
fn a_sandboxed_launch_that_writes_and_exits_1_leaves_its_words_in_the_capsule() {
    let start = ApplicationStart::window(None, None, None);
    let (output, status, pid) = run_launch(
        "fixture-viewer",
        &start,
        // The holder stand-in starts the sandboxed program as its child and
        // ends with that program's status, as the holder does through
        // Bubblewrap.
        "/bin/sh -c \"printf '%s\\n' 'fixture-viewer: cannot read its settings: unknown field' >&2; exit 1\"; exit $?",
    );
    assert_eq!(status.code(), Some(1));

    let evidence = evidence_of(&output, ApplicationProcessRole::Window, pid);
    let section = application_output_section(&evidence);
    assert!(
        section.contains("fixture-viewer: cannot read its settings: unknown field"),
        "{section}"
    );
}

/// A capsule written while the recorder is still busy with earlier crashes,
/// as a burst of twenty crashes in seconds makes it, still keeps what the
/// process wrote: it is on disk in the incident's evidence file.
#[test]
fn a_capsule_written_while_the_recorder_is_busy_keeps_the_process_output() {
    let start = ApplicationStart::background_half(None);
    let (output, status, pid) = run_launch(
        "fixture-lamp",
        &start,
        &format!("printf '%s\\n' '{HOLDER_REFUSAL}' >&2; exit 1"),
    );
    assert_eq!(status.code(), Some(1));
    let root = tempfile::tempdir().unwrap();
    // A queue with no room and no reader: every capsule takes the busy path.
    let (busy, _receiver) = mpsc::sync_channel(0);
    let crash = ApplicationCrash {
        report: report(ApplicationProcessRole::Background, pid),
        output: Some(output),
    };
    let incident = crash.report.incident_id.clone();
    let group = unsafe { libc::getegid() };
    publish_application_crash_summary(root.path(), crash, group, &busy).unwrap();

    let evidence = fs::read_to_string(
        root.path()
            .join(incident)
            .join(APPLICATION_CRASH_EVIDENCE_FILE),
    )
    .unwrap();
    assert!(
        application_output_section(&evidence).contains(HOLDER_REFUSAL),
        "{evidence}"
    );
}

#[test]
fn a_flooding_program_keeps_only_its_newest_output() {
    let start = ApplicationStart::background_half(None);
    let (output, status, _) = run_launch(
        "fixture-microphone",
        &start,
        "/usr/bin/head -c 1048576 /dev/zero | /usr/bin/tr '\\0' x; printf '\\nfinal words\\n' >&2; exit 1",
    );
    assert_eq!(status.code(), Some(1));
    let tail = output.tail();
    assert!(
        tail.ends_with("final words\n"),
        "{}",
        &tail[tail.len() - 64..]
    );
    assert!(
        tail.contains("earlier bytes were not kept"),
        "{}",
        &tail[..200]
    );
    assert!(
        tail.len() < LAUNCH_OUTPUT_TAIL_BYTES + 512,
        "the tail is bounded: {} bytes",
        tail.len()
    );
}

#[test]
fn a_silent_program_is_described_as_silent() {
    let start = ApplicationStart::background_half(None);
    let (output, status, _) = run_launch("silent", &start, "exit 1");
    assert_eq!(status.code(), Some(1));
    assert!(output.tail().contains("wrote nothing"), "{}", output.tail());
}

/// A converter's answer stays the broker's to read; only its error stream
/// goes to the launch's pipe.
#[test]
fn a_standard_output_the_broker_reads_stays_its_own() {
    let mut start = ApplicationStart::background_half(None);
    start.standard_output = Some(LaunchStream::Piped);
    let (_output, writer) = open_launch_output("converter", start.half, false).unwrap();
    let streams = launch_streams(&start, &writer);
    assert!(matches!(streams.output, LaunchStream::Piped));
    assert!(
        matches!(&streams.error, LaunchStream::Descriptor(descriptor) if Arc::ptr_eq(descriptor, &writer))
    );
    assert!(matches!(streams.input, LaunchStream::Null));
}

#[test]
fn the_tail_keeps_the_newest_bytes_and_counts_the_rest() {
    let now = crate::clock::behaviour();
    let mut kept = KeptOutput::new(now);
    let mut forwarded = Vec::new();
    let first = vec![b'a'; LAUNCH_OUTPUT_TAIL_BYTES];
    kept.take(&first, now, |line| forwarded.push(format!("{line:?}")));
    kept.take(b"\nlast\n", now, |line| forwarded.push(format!("{line:?}")));
    assert_eq!(kept.tail.len(), LAUNCH_OUTPUT_TAIL_BYTES);
    assert_eq!(kept.dropped, 6);
    assert!(kept.describe().ends_with("a\nlast\n"));
    assert!(kept.describe().contains("6 earlier bytes were not kept"));
    assert_eq!(
        forwarded.len(),
        LAUNCH_OUTPUT_TAIL_BYTES / LAUNCH_OUTPUT_LINE_BYTES + 1
    );
}

#[test]
fn the_journal_takes_a_burst_then_a_steady_rate() {
    let start = crate::clock::behaviour();
    let mut kept = KeptOutput::new(start);
    let line = [b'y'; 1023];
    let events = std::cell::RefCell::new(Vec::new());
    let mut record = |forwarded: Forwarded<'_>| {
        events.borrow_mut().push(match forwarded {
            Forwarded::Line(_) => "line".to_owned(),
            Forwarded::Withholding => "withholding".to_owned(),
            Forwarded::Resumed { withheld } => format!("resumed after {withheld}"),
        })
    };
    // Each line costs 1024 bytes with its newline.
    let burst = usize::try_from(JOURNAL_BURST_BYTES / 1024).unwrap();
    for _ in 0..burst + 8 {
        kept.take(&line, start, &mut record);
        kept.take(b"\n", start, &mut record);
    }
    {
        let events = events.borrow();
        assert_eq!(
            events.iter().filter(|event| *event == "line").count(),
            burst
        );
        assert_eq!(events[burst], "withholding");
        assert_eq!(
            events.len(),
            burst + 1,
            "withholding is said once: {events:?}"
        );
    }

    let later = start + Duration::from_millis(1024 * 1000 / JOURNAL_REFILL_BYTES_PER_SECOND);
    kept.take(&line, later, &mut record);
    kept.take(b"\n", later, &mut record);
    assert_eq!(events.borrow()[burst + 1..], ["resumed after 8192", "line"]);
}

#[test]
fn the_journal_budget_refills_no_further_than_its_burst() {
    let start = crate::clock::behaviour();
    let mut budget = JournalBudget::new(start);
    assert_eq!(
        budget.admit(start, JOURNAL_BURST_BYTES),
        Admission::Forward { withheld: 0 }
    );
    assert_eq!(budget.admit(start, 1), Admission::Withhold { first: true });
    assert_eq!(budget.admit(start, 1), Admission::Withhold { first: false });
    let much_later = start + Duration::from_secs(3600);
    assert_eq!(
        budget.admit(much_later, JOURNAL_BURST_BYTES),
        Admission::Forward { withheld: 2 }
    );
    assert_eq!(
        budget.admit(much_later, 1),
        Admission::Withhold { first: true }
    );
}

fn forwarded_lines(kept: &mut KeptOutput, now: Instant, bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut lines = Vec::new();
    kept.take(bytes, now, |forwarded| {
        if let Forwarded::Line(record) = forwarded {
            lines.push(record.to_vec());
        }
    });
    lines
}

/// An external repository's line reaches the journal only inside SeedDesk's
/// own record, escaped, so neither its quotes, its control bytes nor a
/// heading it writes can end the record or start one of their own.
#[test]
fn an_external_launchs_line_reaches_the_journal_only_inside_one_labelled_record() {
    let now = crate::clock::behaviour();
    let mut kept = KeptOutput::labelled(
        now,
        "fixture-app",
        ApplicationHalf::Window,
        Arc::new(AtomicU32::new(4242)),
    );
    let line = b"MARKER-7f3a said \"hello\" \x07\r\n## SeedDesk journal";
    let mut records = forwarded_lines(&mut kept, now, line);
    records.extend(forwarded_lines(&mut kept, now, b"\n"));
    // The program's own line break ended its first line; the rest is the
    // second line, which carries the heading.
    assert_eq!(records.len(), 2, "{records:?}");
    let first = &records[0];
    assert_eq!(first.iter().filter(|byte| **byte == b'\n').count(), 1);
    assert!(first.ends_with(b"\n"));
    let mut record: serde_json::Value = serde_json::from_slice(first).unwrap();
    assert_eq!(record["event"], "application_output");
    assert_eq!(record["application_id"], "fixture-app");
    assert_eq!(record["role"], "window");
    assert_eq!(record["pid"], 4242);
    assert_eq!(
        record["text"]["external_repository_text"],
        "MARKER-7f3a said \"hello\" \u{7}\r"
    );
    assert_eq!(record["text"]["bytes"], 27);
    assert_eq!(
        String::from_utf8_lossy(first)
            .matches("MARKER-7f3a")
            .count(),
        1
    );
    record["text"]["external_repository_text"] = serde_json::Value::from("");
    assert!(!record.to_string().contains("MARKER-7f3a"));

    let second = String::from_utf8(records[1].clone()).unwrap();
    assert!(
        second.starts_with("{\"event\":\"application_output\""),
        "{second}"
    );
    let heading: serde_json::Value = serde_json::from_str(&second).unwrap();
    assert_eq!(
        heading["text"]["external_repository_text"],
        "## SeedDesk journal"
    );
}

#[test]
fn any_other_launchs_line_reaches_the_journal_verbatim() {
    let now = crate::clock::behaviour();
    let mut kept = KeptOutput::new(now);
    let mut records = forwarded_lines(&mut kept, now, b"ready \"now\"");
    records.extend(forwarded_lines(&mut kept, now, b"\n"));
    assert_eq!(records, [b"ready \"now\"\n".to_vec()]);
    assert_eq!(kept.tail, b"ready \"now\"\n");
}

/// An external repository's launch gets no crash report, so it keeps no tail.
#[test]
fn an_external_launch_keeps_no_tail() {
    let now = crate::clock::behaviour();
    let mut kept = KeptOutput::labelled(
        now,
        "fixture-app",
        ApplicationHalf::Background,
        Arc::default(),
    );
    forwarded_lines(&mut kept, now, &[b'z'; 3 * LAUNCH_OUTPUT_LINE_BYTES]);
    forwarded_lines(&mut kept, now, b"last\n");
    assert!(kept.tail.is_empty());
    assert_eq!(kept.dropped, 0);
    assert!(kept.describe().contains("not kept"), "{}", kept.describe());
}

/// The allowance counts what reaches the journal: an external launch's
/// records, which escaping makes six times longer for control bytes, use up
/// the same burst as verbatim lines of that length would.
#[test]
fn an_external_launchs_allowance_counts_the_records_written() {
    let start = crate::clock::behaviour();
    let mut kept = KeptOutput::labelled(
        start,
        "fixture-app",
        ApplicationHalf::Background,
        Arc::default(),
    );
    let line = [0x01_u8; LAUNCH_OUTPUT_LINE_BYTES - 1];
    let record = labelled_record("fixture-app", "background", 0, &line);
    assert!(record.len() > 6 * line.len(), "{}", record.len());
    let events = std::cell::RefCell::new(Vec::new());
    let mut note = |forwarded: Forwarded<'_>| {
        events.borrow_mut().push(match forwarded {
            Forwarded::Line(written) => {
                assert_eq!(written, record.as_slice());
                "line".to_owned()
            }
            Forwarded::Withholding => "withholding".to_owned(),
            Forwarded::Resumed { withheld } => format!("resumed after {withheld}"),
        })
    };
    let burst = usize::try_from(JOURNAL_BURST_BYTES / record.len() as u64).unwrap();
    for _ in 0..burst + 8 {
        kept.take(&line, start, &mut note);
        kept.take(b"\n", start, &mut note);
    }
    let events = events.borrow();
    assert_eq!(
        events.iter().filter(|event| *event == "line").count(),
        burst
    );
    assert_eq!(events[burst], "withholding");
    assert_eq!(events.len(), burst + 1, "{events:?}");
}

/// Invalid UTF-8 is shown as replacement characters, three bytes each, so a
/// whole line of it reaches the label's cut, which ends on a character.
#[test]
fn an_external_launchs_invalid_text_is_cut_on_a_character_boundary() {
    let line = [0xff_u8; LAUNCH_OUTPUT_LINE_BYTES - 1];
    let record: serde_json::Value =
        serde_json::from_slice(&labelled_record("fixture-app", "window", 7, &line)).unwrap();
    let text = record["text"]["external_repository_text"].as_str().unwrap();
    assert_eq!(text.len(), 4095);
    assert_eq!(text.chars().count(), 1365);
    assert!(text.chars().all(|character| character == '\u{fffd}'));
    assert_eq!(record["text"]["bytes"], 2047);
}

#[test]
fn the_withheld_warning_promises_a_crash_report_only_where_one_is_kept() {
    assert_eq!(
        withheld_message(false),
        "this program writes faster than the journal takes its output; the rest is kept only for its crash report until it slows down"
    );
    let external = withheld_message(true);
    assert!(!external.contains("crash report"), "{external}");
    assert!(external.ends_with("the rest is discarded until it slows down"));
}

#[test]
fn a_pipeless_external_launch_writes_nowhere() {
    let start = ApplicationStart::window(None, None, None);
    let streams = pipeless_launch_streams(&start, true);
    assert!(matches!(streams.output, LaunchStream::Null));
    assert!(matches!(streams.error, LaunchStream::Null));
    let streams = pipeless_launch_streams(&start, false);
    assert!(matches!(streams.output, LaunchStream::Inherit));
    assert!(matches!(streams.error, LaunchStream::Inherit));

    let mut converter = ApplicationStart::background_half(None);
    converter.standard_output = Some(LaunchStream::Piped);
    let streams = pipeless_launch_streams(&converter, true);
    assert!(matches!(streams.output, LaunchStream::Piped));
    assert!(matches!(streams.error, LaunchStream::Null));
}

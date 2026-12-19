//! Opener lifecycle tests with compiled, pipe-controlled helpers.
use super::*;
use std::io::{BufRead, Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;

const HELPER_REPORT_ENVIRONMENT: &str = "SEEDDESK_OPENER_LIFECYCLE_REPORT";

#[test]
fn opener_helper() {
    let Ok(code) = std::env::var("SEEDDESK_OPENER_LIFECYCLE_HELPER") else {
        return;
    };
    std::io::stdout().write_all(b"OPENER READY\n").unwrap();
    std::io::stdout().flush().unwrap();
    let _ = std::io::stdin().read_exact(&mut [0]);
    if let Ok(record) = std::env::var(HELPER_REPORT_ENVIRONMENT) {
        let descriptor = std::env::var(OPEN_REPORT_FD_ENVIRONMENT)
            .unwrap()
            .parse::<RawFd>()
            .unwrap();
        assert!(descriptor >= OPEN_REPORT_LOWEST_FD);
        // SAFETY: attach_report gave this helper the named, inherited socket,
        // which stays open until this helper exits.
        let socket = unsafe { BorrowedFd::borrow_raw(descriptor) };
        assert_eq!(
            rustix::net::send(socket, record.as_bytes(), rustix::net::SendFlags::empty()).unwrap(),
            record.len()
        );
    }
    std::process::exit(code.parse().unwrap());
}

struct Helper {
    control: UnixStream,
    started: StartedOpener,
}
impl Helper {
    fn start(supervisor: &seeddesk_wait::Sender<OpenerRequest>, code: i32) -> Self {
        let (control, input) = UnixStream::pair().unwrap();
        let (output, ready) = UnixStream::pair().unwrap();
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "open_file::lifecycle_tests::opener_helper",
                "--nocapture",
            ])
            .env("SEEDDESK_OPENER_LIFECYCLE_HELPER", code.to_string())
            .stdin(Stdio::from(OwnedFd::from(input)))
            .stdout(Stdio::from(OwnedFd::from(ready)))
            .stderr(Stdio::null());
        let started = start_opener(supervisor, command).unwrap();
        let helper = Self { control, started };
        let mut reader = std::io::BufReader::new(output);
        loop {
            let mut line = String::new();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line.contains("OPENER READY") {
                break;
            }
        }
        helper
    }
    fn finish(&mut self) -> Result<(), SystemOpenFailure> {
        self.control.write_all(b"x").unwrap();
        opener_verdict(&self.started, &seeddesk_wait::Forever)
    }
    fn assert_reaped(&self) {
        let pid = rustix::process::Pid::from_raw(self.started.pid as i32).unwrap();
        assert!(matches!(
            rustix::process::waitpid(Some(pid), rustix::process::WaitOptions::NOHANG),
            Err(rustix::io::Errno::CHILD)
        ));
    }
}
impl Drop for Helper {
    fn drop(&mut self) {
        // Explicit EOF ends the helper even across fork-inherited descriptors.
        let _ = self.control.shutdown(std::net::Shutdown::Both);
        let _ = opener_verdict(&self.started, &seeddesk_wait::Forever);
    }
}
struct Supervisor {
    requests: Option<seeddesk_wait::Sender<OpenerRequest>>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Supervisor {
    fn new() -> Self {
        let (requests, thread) = start_supervisor().unwrap();
        Self {
            requests: Some(requests),
            thread: Some(thread),
        }
    }
}
impl Drop for Supervisor {
    fn drop(&mut self) {
        self.requests.take();
        self.thread.take().unwrap().join().unwrap();
    }
}

#[test]
fn expired_verdict_keeps_ownership_and_other_openers_can_finish() {
    let supervisor = Supervisor::new();
    let requests = supervisor.requests.as_ref().unwrap();
    let mut slow = Helper::start(requests, 0);
    assert_eq!(opener_verdict(&slow.started, &seeddesk_wait::Now), Ok(()));
    assert!(!seeddesk_wait::Process::pin(slow.started.pid)
        .unwrap()
        .unwrap()
        .ended()
        .unwrap());
    let mut fast = Helper::start(requests, 0);
    assert_eq!(fast.finish(), Ok(()));
    fast.assert_reaped();
    assert!(!seeddesk_wait::Process::pin(slow.started.pid)
        .unwrap()
        .unwrap()
        .ended()
        .unwrap());
    assert_eq!(slow.finish(), Ok(()));
    slow.assert_reaped();
}

#[test]
fn timely_exit_codes_and_spawn_failure_keep_their_verdicts() {
    let supervisor = Supervisor::new();
    let requests = supervisor.requests.as_ref().unwrap();
    for code in [0, 1, 2, 3, 4, 7] {
        let mut helper = Helper::start(requests, code);
        let result = helper.finish();
        if code == 0 {
            assert_eq!(result, Ok(()));
        } else {
            assert_eq!(result, Err(SystemOpenFailure::Exit(Some(code))));
            assert_eq!(result.unwrap_err().allows_fallback(), matches!(code, 3 | 4));
        }
        helper.assert_reaped();
    }
    assert!(matches!(
        start_opener(requests, Command::new("/no-such-seeddesk-opener")),
        Err(SystemOpenFailure::Start(_))
    ));
}

/// A count of its own for each test, so that tests running beside each other
/// never wait for one another's openers.
fn outstanding() -> &'static seeddesk_wait::Shared<usize> {
    Box::leak(Box::new(seeddesk_wait::Shared::new(0)))
}

fn outcome_of(pending: &PendingOpen) -> Result<(), String> {
    loop {
        if let Some(outcome) = pending.take() {
            return outcome;
        }
        assert!(seeddesk_wait::ready(
            pending.fd(),
            seeddesk_wait::Interest::Readable,
            &seeddesk_wait::Forever
        )
        .unwrap());
    }
}

fn shell(script: &str, arguments: &[&str]) -> Command {
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(script)
        .arg("sh")
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn failed_record(message: &[u8]) -> Vec<u8> {
    [&[OPEN_REPORT_VERSION, OPEN_REPORT_FAILED][..], message].concat()
}

fn seqpacket_pair() -> (OwnedFd, OwnedFd) {
    rustix::net::socketpair(
        rustix::net::AddressFamily::UNIX,
        rustix::net::SocketType::SEQPACKET,
        rustix::net::SocketFlags::CLOEXEC | rustix::net::SocketFlags::NONBLOCK,
        None,
    )
    .unwrap()
}

#[test]
fn only_a_whole_supported_report_record_is_believed() {
    assert_eq!(parse_report(&[1, 0]), Some(OpenReport::Opened));
    assert_eq!(
        parse_report(&failed_record(
            b"Nothing on this machine is set to open https: links."
        )),
        Some(OpenReport::Failed(
            "Nothing on this machine is set to open https: links.".into()
        ))
    );
    assert_eq!(
        parse_report(&failed_record(b"first line\n\x1b[31msecond\r\n")),
        Some(OpenReport::Failed("first line [31msecond".into()))
    );
    for refused in [
        &[][..],
        &[1][..],
        // Another version, an unknown kind, words on success.
        &[2, 1, b'x'][..],
        &[1, 2, b'x'][..],
        &[1, 0, b'x'][..],
        // Not UTF-8, and nothing readable left.
        &[1, 1, 0xff, 0xfe][..],
        &[1, 1, b'\n', b'\t'][..],
        &[1, 1][..],
    ] {
        assert_eq!(parse_report(refused), None, "{refused:?}");
    }
    let longest = failed_record(&vec![b'a'; OPEN_REPORT_MAX_BYTES - 2]);
    assert!(parse_report(&longest).is_some());
    let longer = failed_record(&vec![b'a'; OPEN_REPORT_MAX_BYTES - 1]);
    assert_eq!(parse_report(&longer), None);
}

#[test]
fn a_report_is_read_once_whole_and_an_overlong_or_missing_one_is_none() {
    let (parent, helper) = seqpacket_pair();
    assert_eq!(receive_report(&parent), None, "nothing was sent");

    let sent = failed_record(b"That program would not start.");
    rustix::net::send(&helper, &sent, rustix::net::SendFlags::empty()).unwrap();
    assert_eq!(
        receive_report(&parent),
        Some(OpenReport::Failed("That program would not start.".into()))
    );

    let overlong = failed_record(&vec![b'a'; OPEN_REPORT_MAX_BYTES - 1]);
    rustix::net::send(&helper, &overlong, rustix::net::SendFlags::empty()).unwrap();
    assert_eq!(
        receive_report(&parent),
        None,
        "a truncated record is refused"
    );
}

#[test]
fn only_a_reporting_helper_is_handed_a_report_socket() {
    let resource = OsStr::new("https://example.com/");
    let environment = |command: &Command| {
        command
            .get_envs()
            .find(|(key, _)| *key == OsStr::new(OPEN_REPORT_FD_ENVIRONMENT))
            .map(|(_, value)| value.map(OsStr::to_owned))
    };
    let helper = Some(OsStr::new("/proc/12345/exe"));
    for (helper, capability) in [
        (None, Some(OsStr::new("1"))),
        (helper, None),
        (helper, Some(OsStr::new("0"))),
    ] {
        let (command, report) = pending_opener(helper, capability, resource, None);
        assert!(report.is_none());
        assert_eq!(environment(&command), Some(None));
        let expected = opener_through(helper, resource, None);
        assert_eq!(command.get_program(), expected.get_program());
        assert!(command.get_args().eq(expected.get_args()));
    }
    let (command, report) = pending_opener(helper, Some(OsStr::new("1")), resource, None);
    let named = environment(&command)
        .flatten()
        .and_then(|number| number.to_str()?.parse::<i32>().ok())
        .expect("the helper is told its descriptor");
    assert!(named >= OPEN_REPORT_LOWEST_FD, "above the standard streams");
    assert!(command
        .get_args()
        .eq([OsStr::new(OPEN_RESOURCE_ARGUMENT), resource]));
    let report = report.expect("a reporting helper gets a socket");
    assert!(rustix::io::fcntl_getfd(&report)
        .unwrap()
        .contains(rustix::io::FdFlags::CLOEXEC));
}

#[test]
fn a_pending_open_answers_by_exit_status_and_by_start_failure() {
    let supervisor = Supervisor::new();
    let requests = supervisor.requests.as_ref().unwrap();
    let counted = outstanding();
    let opened = start_pending(requests, counted, Command::new("/bin/true"), None).unwrap();
    assert_eq!(outcome_of(&opened), Ok(()));
    assert_eq!(opened.take(), None, "the outcome is given once");

    let refused = start_pending(requests, counted, Command::new("/bin/false"), None).unwrap();
    assert_eq!(
        outcome_of(&refused),
        Err(SystemOpenFailure::Exit(Some(1)).explain_resource())
    );

    let missing = start_pending(
        requests,
        counted,
        Command::new("/no-such-seeddesk-opener"),
        None,
    )
    .unwrap();
    let reason = outcome_of(&missing).unwrap_err();
    assert!(
        reason.starts_with("this machine's resource opener would not start"),
        "{reason}"
    );
    finish_openers_in(counted);
    assert_eq!(*counted.lock(), 0);
}

#[test]
fn a_helper_failure_is_explained_in_its_own_words_or_by_its_exit_status() {
    // Keep the report descriptor above 9 even when this test runs alone.
    // Shell redirections need not support such descriptors; the compiled
    // helper writes to exactly the socket attach_report handed across exec.
    let _held_descriptors: Vec<_> = (0..10)
        .map(|_| std::fs::File::open("/dev/null").unwrap())
        .collect();
    let supervisor = Supervisor::new();
    let requests = supervisor.requests.as_ref().unwrap();
    let counted = outstanding();
    let explained = "The program set to open https: links would not start.";
    let start = |record: Option<&str>| {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "open_file::lifecycle_tests::opener_helper",
                "--nocapture",
            ])
            .env("SEEDDESK_OPENER_LIFECYCLE_HELPER", "4")
            .env_remove(HELPER_REPORT_ENVIRONMENT)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(record) = record {
            command.env(HELPER_REPORT_ENVIRONMENT, record);
        }
        let report = attach_report(&mut command).unwrap();
        let number = command
            .get_envs()
            .find(|(key, _)| *key == OsStr::new(OPEN_REPORT_FD_ENVIRONMENT))
            .and_then(|(_, value)| value)
            .unwrap()
            .to_str()
            .unwrap()
            .parse::<RawFd>()
            .unwrap();
        assert!(number >= 10, "exercise a multi-digit inherited descriptor");
        start_pending(requests, counted, command, Some(report)).unwrap()
    };
    assert_eq!(
        outcome_of(&start(Some(&format!("\u{1}\u{1}{explained}")))),
        Err(explained.to_owned())
    );
    let by_status = Err(SystemOpenFailure::Exit(Some(4)).explain_resource());
    assert_eq!(outcome_of(&start(None)), by_status, "no record");
    assert_eq!(
        outcome_of(&start(Some(&format!("\u{2}\u{1}{explained}")))),
        by_status,
        "an unknown version"
    );
    finish_openers_in(counted);
}

#[test]
fn a_success_record_never_overrules_a_failed_exit() {
    use std::os::unix::process::ExitStatusExt;
    let (parent, helper) = seqpacket_pair();
    rustix::net::send(&helper, &[1, 0], rustix::net::SendFlags::empty()).unwrap();
    assert_eq!(
        pending_outcome(ExitStatus::from_raw(4 << 8), Some(&parent)),
        Err(SystemOpenFailure::Exit(Some(4)).explain_resource())
    );
    let failed = failed_record(b"That program would not start.");
    rustix::net::send(&helper, &failed, rustix::net::SendFlags::empty()).unwrap();
    assert_eq!(
        pending_outcome(ExitStatus::from_raw(0), Some(&parent)),
        Ok(())
    );
}

#[test]
fn a_dropped_pending_open_is_still_reaped_and_finish_waits_for_it() {
    let supervisor = Supervisor::new();
    let requests = supervisor.requests.as_ref().unwrap();
    let counted = outstanding();
    finish_openers_in(counted);

    let (mut control, input) = UnixStream::pair().unwrap();
    let (output, ready) = UnixStream::pair().unwrap();
    let mut command = shell("echo $$; read line; exit 0", &[]);
    command
        .stdin(Stdio::from(OwnedFd::from(input)))
        .stdout(Stdio::from(OwnedFd::from(ready)));
    let pending = start_pending(requests, counted, command, None).unwrap();
    let mut pid = String::new();
    std::io::BufReader::new(output).read_line(&mut pid).unwrap();
    let pid: i32 = pid.trim().parse().unwrap();
    assert_eq!(*counted.lock(), 1);
    assert_eq!(pending.take(), None);
    drop(pending);

    control.write_all(b"\n").unwrap();
    finish_openers_in(counted);
    assert_eq!(*counted.lock(), 0);
    let pid = rustix::process::Pid::from_raw(pid).unwrap();
    assert!(matches!(
        rustix::process::waitpid(Some(pid), rustix::process::WaitOptions::NOHANG),
        Err(rustix::io::Errno::CHILD)
    ));
}

/// Verifies the sandboxed checker uses the passed MIME databases rather than this process's
/// environment, resolving types by filename and by content bytes when extensionless.
#[test]
fn the_file_type_comes_from_the_sandboxed_check_by_name_and_bytes() {
    let directory = crate::test_support::Directory::new("open-file-type");
    directory.write(
        "data/mime/packages/seeddesk-test.xml",
        r#"<?xml version="1.0"?>
<mime-info xmlns="http://www.freedesktop.org/standards/shared-mime-info">
  <mime-type type="application/x-seeddesk-home"><glob pattern="*.seeddeskhome"/></mime-type>
</mime-info>
"#,
    );
    // GLib reads a database only through the cache shared-mime-info builds.
    let built = Command::new("/usr/bin/update-mime-database")
        .arg(directory.join("data/mime"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(built.success());
    directory.write("files/notes.seeddeskhome", "Plain words.\n");
    directory.write(
        "files/holiday",
        b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0",
    );
    let databases = seeddesk_tool_sandbox::file_type::Databases::new(
        Some(directory.join("data")),
        vec!["/usr/local/share".into(), "/usr/share".into()],
    );
    assert_eq!(
        query_mime_type_in(
            &directory.join("files/notes.seeddeskhome"),
            &databases,
            &crate::wait::Forever
        ),
        Ok("application/x-seeddesk-home".to_owned())
    );
    assert_eq!(
        query_mime_type_in(
            &directory.join("files/holiday"),
            &databases,
            &crate::wait::Forever
        ),
        Ok("image/png".to_owned())
    );
    let absent = query_mime_type_in(
        &directory.join("files/absent"),
        &databases,
        &crate::wait::Forever,
    )
    .unwrap_err();
    assert!(matches!(absent, TypeFailure::Unopened(_)), "{absent:?}");
    assert!(
        absent.to_string().starts_with("it could not be opened: "),
        "{absent}"
    );
}

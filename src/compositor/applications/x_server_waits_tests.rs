//! The watcher on its own: each "server" is a child process that reads its
//! input until it ends, and the far end of a socket pair whose near end
//! stands for the window manager's connection. Its calls are begun and
//! ended by hand on the session's mocked clock.

use super::*;
use std::process::{Child, Command, Stdio};

struct Fixture {
    _root: tempfile::TempDir,
    clock: &'static crate::clock::harness::HarnessClock,
    waits: XServerWaits,
    observer: XServerWaitsObserver,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let clock = crate::clock::harness::HarnessClock::install(root.path());
        clock.opt_in_watchdog(X_SERVER_ANSWER);
        let waits = XServerWaits::start().unwrap();
        let observer = waits.observer();
        Self {
            _root: root,
            clock,
            waits,
            observer,
        }
    }

    fn server(&self, display_number: u32) -> Server {
        let (broker, end) = UnixStream::pair().unwrap();
        end.set_nonblocking(true).unwrap();
        let process = Command::new("/bin/sh")
            .args(["-c", "read _"])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        let pidfd = crate::spawner::ManagedChild::pidfd(&process).unwrap();
        let wait = self
            .waits
            .watch(display_number, "x-client", &broker, pidfd)
            .unwrap();
        Server { wait, end, process }
    }

    /// Whether the watcher looked at the moved clock, twice, and kept waiting.
    fn still_waiting(&self) -> bool {
        let guard = seeddesk_test_seal::hang_guard::deadline(super::super::headless::HANG_GUARD);
        self.clock.still_waiting(X_SERVER_ANSWER, &|| {
            seeddesk_test_seal::hang_guard::remaining(guard)
        })
    }

    fn wait_deadline(&self, label: &str, expected: Instant) -> Observation {
        self.observer
            .until(label, |observed| observed.deadline == Some(expected))
    }

    fn wait_any_deadline(&self, label: &str) -> Observation {
        self.observer
            .until(label, |observed| observed.deadline.is_some())
    }

    fn wait_ended(&self, label: &str, server: &Server) -> Observation {
        self.observer
            .until(label, |observed| ended(&server.wait, observed))
    }

    fn wait_parked(&self) -> Observation {
        self.observer
            .until("the watcher asleep", |observed| observed.parked)
    }

    #[track_caller]
    fn expect_timeout(&self, label: &str, server: &mut Server, duration: Duration) {
        server.wait.begin();
        let deadline = X_SERVER_ANSWER.now() + duration;
        self.wait_deadline(label, deadline);
        self.clock.advance(duration);
        self.wait_ended(label, server);
        server.wait.end();
        assert!(server.killed());
    }

    #[track_caller]
    fn expect_exact_timeout(&self, label: &str, server: &mut Server, duration: Duration) {
        server.wait.begin();
        let deadline = X_SERVER_ANSWER.now() + duration;
        self.wait_deadline(label, deadline);
        self.clock.advance(duration - Duration::from_millis(1));
        assert!(self.still_waiting(), "the watcher stopped watching");
        assert!(!server.wait.ended(), "a server was ended before the limit");
        server.assert_alive();
        self.clock.advance(Duration::from_millis(1));
        self.wait_ended(label, server);
    }
}

/// A watched server: its record, its end of the window manager's
/// connection, and its process, which is ended with the test whatever the
/// watcher did.
struct Server {
    wait: Arc<XServerWait>,
    end: UnixStream,
    process: Child,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Server {
    fn complete_immediately(&self) {
        self.wait.begin();
        self.wait.end();
    }

    fn open(&self) -> bool {
        match (&self.end).read(&mut [0_u8; 1]) {
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => true,
            Ok(0) => false,
            other => panic!("the window manager's connection answered {other:?}"),
        }
    }

    fn running(&mut self) -> bool {
        self.process.try_wait().unwrap().is_none()
    }

    fn killed(&mut self) -> bool {
        self.process.wait().unwrap().signal() == Some(libc::SIGKILL)
    }

    #[track_caller]
    fn assert_alive(&mut self) {
        assert!(self.open() && self.running());
    }

    #[track_caller]
    fn assert_terminated(&mut self) {
        assert!(
            !self.open(),
            "the window manager's connection to the stuck server is still open"
        );
        assert!(self.killed(), "the stuck server's process was not killed");
    }
}

/// True once the watcher finishes ending `server`: it sets `ended()` before shutting the connection
/// (so the WM's EOF handler always sees it) and finishes that review with no deadline left.
fn ended(server: &XServerWait, observed: &Observation) -> bool {
    server.ended() && observed.deadline.is_none()
}

#[test]
fn a_call_waiting_five_seconds_ends_its_server_and_no_other() {
    seeddesk_test_seal::seal_test!();
    let fixture = Fixture::new();
    let mut stuck = fixture.server(1);
    let mut answered = fixture.server(2);
    answered.complete_immediately();

    fixture.expect_exact_timeout("the stuck server", &mut stuck, X_SERVER_ANSWER_LIMIT);
    stuck.assert_terminated();
    assert!(!answered.wait.ended(), "a server that answered was ended");
    answered.assert_alive();

    stuck.wait.end();
    fixture.wait_parked();
}

#[test]
fn a_call_answered_in_time_ends_nothing_and_the_next_call_is_timed_afresh() {
    seeddesk_test_seal::seal_test!();
    let fixture = Fixture::new();
    let mut server = fixture.server(1);
    server.wait.begin();
    let start = X_SERVER_ANSWER.now();
    fixture.wait_deadline("the first call's deadline", start + X_SERVER_ANSWER_LIMIT);

    fixture.clock.advance(Duration::from_secs(4));
    server.wait.end();
    server.wait.begin();
    // Six seconds after the first call began, two after this one did.
    fixture.clock.advance(Duration::from_secs(2));
    fixture.wait_deadline(
        "the second call's deadline",
        start + Duration::from_secs(4) + X_SERVER_ANSWER_LIMIT,
    );
    assert!(
        !server.wait.ended(),
        "a server that answered in time was ended"
    );
    server.assert_alive();

    fixture.clock.advance(Duration::from_secs(3));
    fixture.wait_ended("the server ended", &server);
    server.assert_terminated();
}

#[test]
fn a_watcher_with_no_call_waiting_sleeps_without_a_deadline() {
    seeddesk_test_seal::seal_test!();
    let fixture = Fixture::new();
    let mut server = fixture.server(1);
    server.wait.begin();
    fixture.wait_any_deadline("the call's deadline");
    server.wait.end();
    // An answer wakes nobody: the watcher learns that the call ended when
    // its deadline comes, and then sleeps with none.
    fixture.clock.advance(X_SERVER_ANSWER_LIMIT);
    let parked = fixture.wait_parked();
    assert_eq!(parked.deadline, None);
    assert!(!server.wait.ended(), "a server that answered was ended");

    // However long nothing waits, nothing is timed and nothing ends: the
    // watcher's sleep has no deadline for a move of the clock to reach.
    fixture.clock.advance(Duration::from_secs(60));
    assert!(!server.wait.ended());
    server.assert_alive();

    server.wait.begin();
    let woken = fixture.wait_any_deadline("the call's deadline");
    assert_eq!(
        woken.deadline,
        Some(X_SERVER_ANSWER.now() + X_SERVER_ANSWER_LIMIT)
    );
    assert_eq!(
        woken.reviews,
        parked.reviews + 1,
        "the sleeping watcher woke for something other than the call"
    );
    server.wait.end();
}

#[test]
fn a_multi_server_pass_caps_cumulative_wait_well_below_watchdog_pulse() {
    seeddesk_test_seal::seal_test!();
    const WATCHDOG_PULSE: Duration = Duration::from_secs(15);
    assert!(X_SERVER_PASS_LIMIT > X_SERVER_ANSWER_LIMIT);
    assert!(
        X_SERVER_PASS_LIMIT < WATCHDOG_PULSE,
        "cumulative pass limit must stay strictly below the 15s watchdog pulse"
    );

    let fixture = Fixture::new();
    let mut responsive_first = fixture.server(10);
    let mut responsive_middle = fixture.server(11);
    let mut hung: Vec<Server> = (1..=7).map(|display| fixture.server(display)).collect();

    let start = X_SERVER_ANSWER.now();
    let pass = fixture.waits.begin_pass();
    assert_eq!(pass.remaining(), X_SERVER_PASS_LIMIT);

    assert!(!pass.exhausted());
    responsive_first.complete_immediately();
    assert_eq!(pass.spent(), Duration::ZERO);

    assert!(!pass.exhausted());
    fixture.expect_timeout("first hung server", &mut hung[0], X_SERVER_ANSWER_LIMIT);
    assert!(!hung[0].open());
    assert_eq!(pass.spent(), X_SERVER_ANSWER_LIMIT);

    assert!(!pass.exhausted());
    responsive_middle.complete_immediately();

    assert!(!pass.exhausted());
    fixture.expect_timeout("second hung server", &mut hung[1], X_SERVER_ANSWER_LIMIT);

    assert!(!pass.exhausted());
    let remaining = pass.remaining();
    assert_eq!(remaining, X_SERVER_PASS_LIMIT - 2 * X_SERVER_ANSWER_LIMIT);
    fixture.expect_exact_timeout(
        "third hung server capped by pass budget",
        &mut hung[2],
        remaining,
    );
    hung[2].wait.end();
    assert!(hung[2].killed());

    for skipped in &mut hung[3..] {
        assert!(pass.exhausted());
        assert!(!skipped.wait.ended());
        skipped.assert_alive();
    }

    assert_eq!(pass.spent(), X_SERVER_PASS_LIMIT);
    let total_elapsed = X_SERVER_ANSWER.now().saturating_duration_since(start);
    assert_eq!(total_elapsed, X_SERVER_PASS_LIMIT);
    assert!(total_elapsed < WATCHDOG_PULSE);
    responsive_first.assert_alive();
    responsive_middle.assert_alive();
    drop(pass);
}

#[test]
fn an_injected_tighter_pass_budget_wakes_the_watcher_and_nested_passes_inherit_it() {
    seeddesk_test_seal::seal_test!();
    let fixture = Fixture::new();
    let first = fixture.server(1);
    let mut second = fixture.server(2);
    let mut third = fixture.server(3);

    let base = X_SERVER_ANSWER.now();
    first.wait.begin();
    fixture.wait_deadline(
        "watcher sleeping on default 5s deadline",
        base + X_SERVER_ANSWER_LIMIT,
    );
    first.wait.end();

    let outer = fixture.waits.begin_pass_with_budget(Duration::from_secs(2));
    assert_eq!(outer.remaining(), Duration::from_secs(2));
    {
        let inner = fixture.waits.begin_pass();
        assert_eq!(inner.remaining(), Duration::from_secs(2));
    }

    // Starting a wait under the tighter pass wakes the watcher from its 5s
    // sleep and ends the server at 2s.
    fixture.expect_exact_timeout(
        "tighter injected pass deadline",
        &mut second,
        Duration::from_secs(2),
    );
    second.wait.end();
    assert!(second.killed());
    assert!(outer.exhausted());

    drop(outer);
    let after = X_SERVER_ANSWER.now();
    third.wait.begin();
    fixture.wait_deadline(
        "ordinary per-server deadline after pass drop",
        after + X_SERVER_ANSWER_LIMIT,
    );
    third.wait.end();
    third.assert_alive();
}

#[test]
fn a_pass_with_sub_minimum_remaining_budget_reports_exhausted() {
    seeddesk_test_seal::seal_test!();
    let fixture = Fixture::new();
    let slow = fixture.server(1);
    let pass = fixture.waits.begin_pass_with_budget(Duration::from_secs(4));
    assert!(!pass.exhausted());

    slow.wait.begin();
    fixture
        .clock
        .advance(Duration::from_secs(4) - X_SERVER_MIN_PASS_REMAINDER);
    slow.wait.end();
    assert!(!pass.exhausted());

    slow.wait.begin();
    fixture.clock.advance(Duration::from_millis(1));
    slow.wait.end();
    assert!(
        pass.exhausted(),
        "pass with less than X_SERVER_MIN_PASS_REMAINDER left must refuse new blocking waits"
    );
}

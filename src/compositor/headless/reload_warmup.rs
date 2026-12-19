//! A reload's candidate warming up while the standing generation keeps
//! serving, end to end on a headless session on the manual clock.
//!
//! `Super+W` starts the candidate and restores it from the desktop as it
//! stood on a thread of its own, then the loop restores it again from the
//! desktop as it stands at the commit and swaps it in within the reload
//! transaction's bound. The test holds the warm-up between the candidate's
//! start and its first restore, as a slow machine would: the clock moving
//! far past the transaction's bound meanwhile still commits, a window that
//! opened meanwhile reaches the new generation, and a candidate that dies
//! meanwhile leaves the standing generation exactly as it was.

use super::generations::{process_exists, Bundle};
use super::probe::*;
use super::*;
use crate::compositor::CandidateWarmupHold;
use std::sync::mpsc;

const A: u32 = 30;

const CANDIDATE: Bundle = Bundle {
    desktop: "warm-up",
    applications: "",
};

fn start() -> HeadlessSession {
    HeadlessSession::start_with(HeadlessStart::default_display().capture_logs())
}

/// A warm-up the test holds after the candidate started and before its
/// first restore.
struct Held {
    started: mpsc::Receiver<libc::pid_t>,
    release: mpsc::SyncSender<()>,
}

impl Held {
    fn reload(session: &mut HeadlessSession) -> (Self, libc::pid_t) {
        let (started, started_rx) = mpsc::sync_channel(1);
        let (release_tx, release) = mpsc::sync_channel(1);
        session.runtime.candidate_warmup_hold = Some(CandidateWarmupHold { started, release });
        let candidate = session.stage_generation(CANDIDATE);
        session.select_canonical(&candidate);
        session.chord(&[keys::LEFT_META], keys::W);
        let mut process = None;
        session.wait_for("the candidate to start warming up", |_| {
            process = started_rx.try_recv().ok();
            process.is_some()
        });
        let process = process.expect("the candidate's process");
        assert!(process > 0, "the warm-up started no candidate process");
        assert!(
            session.runtime.reload_preparing.is_some(),
            "the reload stopped preparing while its candidate warms up"
        );
        (
            Self {
                started: started_rx,
                release: release_tx,
            },
            process,
        )
    }

    fn release(self, session: &mut HeadlessSession) {
        self.release.send(()).expect("release the warm-up");
        session.wait_for_reload();
        drop(self.started);
    }
}

fn typing_reaches(session: &mut HeadlessSession, probe: &mut Probe, when: &str) {
    probe.forget_events(session);
    session.tap(A);
    session.roundtrip(probe);
    assert!(
        probe.has_key(A, true) && probe.has_key(A, false),
        "{when}, the focused program no longer hears the keyboard"
    );
}

/// Uses a 10s warm-up (5x the reload transaction bound) to verify the commit transaction timer
/// starts only after warm-up finishes while the standing generation stays responsive.
#[test]
fn a_slow_candidate_warms_up_while_the_desktop_serves_and_still_swaps_in() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut program = session.connect();
    program.create_window(&mut session, "Program", (500, 300), None);
    let generation = session.generation_process_id();
    let pings = session.harness().watchdog_pings();

    let (held, candidate) = Held::reload(&mut session);
    assert_ne!(candidate, generation);
    session.advance(Duration::from_secs(10));
    typing_reaches(&mut session, &mut program, "while the candidate warms up");
    assert_eq!(
        session.generation_process_id(),
        generation,
        "the standing generation stopped serving during the warm-up"
    );
    assert!(session.logged("desktop_reload_started").is_empty());
    held.release(&mut session);

    assert!(
        session.logged("desktop_reload_failed").is_empty(),
        "the slow candidate was refused: {:?}",
        session.logged("desktop_reload_failed")
    );
    let finished = session.logged("candidate_warmup_finished");
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0]["succeeded"], true);
    let activated = session.logged("desktop_generation_activated");
    assert_eq!(
        activated
            .last()
            .map(|activated| activated["initial"].clone()),
        Some(serde_json::Value::Bool(false)),
        "Super+W committed no generation"
    );
    assert_eq!(
        session.generation_process_id(),
        candidate,
        "the committed generation is not the warmed candidate"
    );
    assert!(!process_exists(generation));
    assert!(session.harness().watchdog_pings() > pings);
    typing_reaches(&mut session, &mut program, "after the reload");
}

/// Verifies state changed after the warm-up's restore (a new background urgent window) is picked up
/// by the commit's final restore.
#[test]
fn a_window_opened_during_the_warm_up_reaches_the_new_generation() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut focused = session.connect();
    focused.create_window(&mut session, "Focused", (500, 300), None);
    let focused_window = session.window_id("Focused");

    let (held, candidate) = Held::reload(&mut session);
    let mut behind = session.connect();
    behind.create_window(&mut session, "Behind", (400, 300), None);
    let behind_window = session.window_id("Behind");
    assert_eq!(session.runtime.wayland.focused_window, Some(focused_window));
    held.release(&mut session);

    assert_eq!(
        session.generation_process_id(),
        candidate,
        "Super+W committed no generation: {:?}",
        session.logged("desktop_reload_failed")
    );
    let warmed = session.logged("candidate_warmup_started");
    let committed = session.logged("desktop_reload_started");
    assert_eq!(
        committed.last().expect("the commit")["windows"].as_u64(),
        warmed.last().expect("the warm-up")["windows"]
            .as_u64()
            .map(|windows| windows + 1),
        "the commit did not restore the window opened during the warm-up"
    );
    assert_eq!(
        session.generation_state()["attention_windows"],
        serde_json::json!([behind_window]),
        "the new generation does not hold the window opened during the warm-up"
    );
    assert_eq!(session.runtime.wayland.focused_window, Some(focused_window));
    session.roundtrip(&mut behind);
    typing_reaches(&mut session, &mut focused, "after the reload");
}

#[test]
fn a_candidate_dying_during_the_warm_up_leaves_the_standing_generation() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let mut program = session.connect();
    program.create_window(&mut session, "Program", (500, 300), None);
    let program_window = session.window_id("Program");
    let generation = session.generation_process_id();
    let active = session.runtime.active_generation.candidate_id.clone();

    let (held, candidate) = Held::reload(&mut session);
    // SAFETY: the candidate is this test's own child, in this test's own
    // PID namespace.
    assert_eq!(
        unsafe { libc::kill(candidate, libc::SIGKILL) },
        0,
        "kill the candidate"
    );
    held.release(&mut session);

    let refused = session.logged("desktop_reload_failed");
    assert_eq!(refused.len(), 1, "the dead candidate was not refused");
    assert!(
        refused[0]["error"]
            .as_str()
            .is_some_and(|error| error.contains("prepare the candidate generation")),
        "the refusal does not name the warm-up: {refused:?}"
    );
    assert!(session.logged("desktop_reload_started").is_empty());
    assert_eq!(session.generation_failure(), None);
    assert_eq!(session.generation_process_id(), generation);
    assert!(process_exists(generation));
    assert_eq!(session.runtime.active_generation.candidate_id, active);
    assert_eq!(session.runtime.wayland.focused_window, Some(program_window));
    assert!(session.broker_running());
    typing_reaches(&mut session, &mut program, "after the refused reload");
}

/// Both the initial desktop and a reloaded replacement connect their camera
/// watcher directly to `/run/user/<uid>/pipewire-0` from their first Restore.
#[test]
fn initial_and_reloaded_desktops_both_connect_to_pipewire() {
    use std::os::{
        fd::AsRawFd,
        unix::{
            fs::DirBuilderExt,
            net::{UnixListener, UnixStream},
        },
    };

    struct SocketFile(PathBuf);
    impl Drop for SocketFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn peer_pid(stream: &UnixStream) -> libc::pid_t {
        // SAFETY: zeroed ucred is filled by getsockopt.
        let mut credentials: libc::ucred = unsafe { std::mem::zeroed() };
        let mut length = std::mem::size_of_val(&credentials) as libc::socklen_t;
        // SAFETY: credentials is writable and of exact socklen_t size.
        assert_eq!(
            unsafe {
                libc::getsockopt(
                    stream.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_PEERCRED,
                    (&raw mut credentials).cast(),
                    &raw mut length,
                )
            },
            0
        );
        credentials.pid
    }

    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let initial = session.generation_process_id();

    // SAFETY: getuid always succeeds and reads nothing outside the caller.
    let uid = unsafe { libc::getuid() };
    let directory = PathBuf::from(format!("/run/user/{uid}"));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&directory)
        .expect("create runtime directory for pipewire-0");
    let path = directory.join("pipewire-0");
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).expect("listen at pipewire-0");
    let _socket_file = SocketFile(path);
    listener
        .set_nonblocking(true)
        .expect("nonblocking pipewire-0 listener");

    // Advancing 10 s clears any restart pause and refreshes the desktop's
    // pinned harness clock; the follow-up tick wakes the watcher thread once
    // that refreshed reading is installed.
    session.advance(Duration::from_secs(10));
    session.advance(Duration::from_secs(1));
    let mut accepted = Vec::new();
    let mut saw_initial = false;
    session.wait_for("the initial desktop connects to pipewire-0", |_| {
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    if peer_pid(&stream) == initial {
                        saw_initial = true;
                    }
                    accepted.push(stream);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => panic!("accept pipewire-0: {error}"),
            }
        }
        saw_initial
    });

    // Reload with Held: the replacement desktop's first Restore connects to
    // pipewire-0 during warm-up and the swap commits cleanly.
    let (held, candidate) = Held::reload(&mut session);
    assert_ne!(candidate, initial);
    held.release(&mut session);
    assert!(
        session.logged("desktop_reload_failed").is_empty(),
        "reload failed: {:?}",
        session.logged("desktop_reload_failed")
    );
    assert_eq!(session.generation_process_id(), candidate);

    let mut saw_candidate = false;
    session.wait_for("the replacement desktop connects to pipewire-0", |_| {
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    if peer_pid(&stream) == candidate {
                        saw_candidate = true;
                    }
                    accepted.push(stream);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => panic!("accept pipewire-0: {error}"),
            }
        }
        saw_candidate
    });
    assert!(!process_exists(initial));
}

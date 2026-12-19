use super::*;
use crate::events::mpsc::{self, Receiver};
use std::os::unix::fs::PermissionsExt;
use std::thread::JoinHandle;

fn checkpoint_directory() -> tempfile::TempDir {
    tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap()
}

fn identity() -> Identity {
    Identity {
        schema: 1,
        nonce: "01".repeat(16),
        session: "ab".repeat(16),
        epoch: 7,
        window: 1,
    }
}

fn arm(directory: &Path, identity: &Identity) {
    publish(&directory.join("arm.json"), identity).unwrap();
}

fn release(directory: &Path, identity: &Identity, action: &str) {
    publish(
        &directory.join("release.json"),
        &json!({ "identity": identity, "action": action }),
    )
    .unwrap();
}

fn default_deadline() -> Instant {
    WINDOW_SEQUENCE.deadline(SEQUENCE_BUDGET)
}

fn hold_default(directory: &Path) -> Result<()> {
    hold_at(directory, identity(), default_deadline())
}

#[track_caller]
fn read_json(directory: &Path, name: &str) -> Value {
    read::<Value>(&directory.join(name)).unwrap()
}

struct Held {
    directory: tempfile::TempDir,
    outcome: Receiver<Result<()>>,
    worker: Option<JoinHandle<()>>,
}

impl Held {
    fn start() -> Self {
        let directory = checkpoint_directory();
        arm(directory.path(), &identity());
        let path = directory.path().to_owned();
        let (send, outcome) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _ = send.send(hold_default(&path));
        });
        Self {
            directory,
            outcome,
            worker: Some(worker),
        }
    }

    fn admitted(&self) -> Value {
        let guard = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(60));
        loop {
            assert!(
                seeddesk_test_seal::hang_guard::now() < guard,
                "checkpoint never admitted its baseline"
            );
            match read::<Value>(&self.directory.path().join("admitted.json")) {
                Ok(value) => return value,
                Err(error)
                    if error
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) => {}
                Err(error) => panic!("invalid checkpoint admission: {error:#}"),
            }
            assert!(matches!(
                self.outcome.try_recv(),
                Err(mpsc::TryRecvError::Empty)
            ));
            std::thread::yield_now();
        }
    }

    fn finish(mut self) -> Result<()> {
        let guard = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(60));
        let outcome = self
            .outcome
            .recv_timeout(guard.saturating_duration_since(seeddesk_test_seal::hang_guard::now()))
            .expect("checkpoint never retired");
        self.worker.take().unwrap().join().unwrap();
        outcome
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            // A failed assertion cannot leave a held request behind. Failed
            // or foreign release records already end it; otherwise cancel.
            if !self.directory.path().join("release.json").exists() {
                release(self.directory.path(), &identity(), "cancel");
            }
            worker.join().expect("retire the exact checkpoint worker");
        }
    }
}

#[test]
fn checkpoint_holds_past_behavior_expiry_until_the_exact_release() {
    seeddesk_test_seal::seal_test!();
    let clock_directory = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(clock_directory.path());
    let held = Held::start();
    let receipt = held.admitted();
    assert_eq!(
        receipt["identity"],
        serde_json::to_value(identity()).unwrap()
    );
    assert_eq!(receipt["process"]["pid"], std::process::id());
    clock.advance(Duration::from_secs(6));
    assert!(matches!(
        held.outcome.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    assert!(!held.directory.path().join("terminal.json").exists());
    release(held.directory.path(), &identity(), "release");
    held.finish().unwrap();
}

#[test]
fn foreign_request_session_grant_and_window_releases_fail_closed() {
    for field in ["nonce", "session", "epoch", "window"] {
        let held = Held::start();
        held.admitted();
        let mut foreign = identity();
        match field {
            "nonce" => foreign.nonce = "cd".repeat(16),
            "session" => foreign.session = "cd".repeat(16),
            "epoch" => foreign.epoch += 1,
            "window" => foreign.window += 1,
            _ => unreachable!(),
        }
        release(held.directory.path(), &foreign, "release");
        assert!(held
            .finish()
            .unwrap_err()
            .to_string()
            .contains("another request or grant"));
    }
}

#[test]
fn duplicate_requests_cannot_reclaim_a_completed_checkpoint() {
    let directory = checkpoint_directory();
    arm(directory.path(), &identity());
    release(directory.path(), &identity(), "release");
    hold_default(directory.path()).unwrap();
    let admitted = std::fs::read(directory.path().join("admitted.json")).unwrap();
    assert_eq!(
        read_json(directory.path(), "terminal.json")["outcome"],
        "released"
    );
    assert!(hold_default(directory.path()).is_err());
    assert_eq!(
        std::fs::read(directory.path().join("admitted.json")).unwrap(),
        admitted
    );
}

#[test]
fn a_mismatched_arm_never_publishes_admission() {
    let directory = checkpoint_directory();
    let mut foreign = identity();
    foreign.epoch += 1;
    arm(directory.path(), &foreign);
    assert!(hold_default(directory.path()).is_err());
    assert!(directory.path().join("claimed").exists());
    assert_eq!(
        read_json(directory.path(), "terminal.json")["outcome"],
        "failed"
    );
    assert!(!directory.path().join("admitted.json").exists());
}

#[test]
fn cancellation_and_expired_stall_guard_never_release_behavior() {
    for cancelled in [false, true] {
        let directory = checkpoint_directory();
        arm(directory.path(), &identity());
        if cancelled {
            release(directory.path(), &identity(), "cancel");
        }
        let deadline = if cancelled {
            default_deadline()
        } else {
            WINDOW_SEQUENCE.now()
        };
        let result = hold_at(directory.path(), identity(), deadline);
        assert!(result.is_err());
        let terminal = read_json(directory.path(), "terminal.json");
        assert_eq!(
            terminal["identity"],
            serde_json::to_value(identity()).unwrap()
        );
        assert_eq!(
            terminal["outcome"],
            if cancelled { "cancelled" } else { "failed" }
        );
    }
}

#[test]
fn a_nonprivate_allocation_is_refused_before_claim_or_admission() {
    let directory = checkpoint_directory();
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o750)).unwrap();
    arm(directory.path(), &identity());
    release(directory.path(), &identity(), "release");
    let error = hold_default(directory.path()).unwrap_err();
    assert!(error.to_string().contains("allocation is not private"));
    for name in ["claimed", "admitted.json", "terminal.json"] {
        assert!(
            !directory.path().join(name).exists(),
            "published {name} before admission"
        );
    }
}

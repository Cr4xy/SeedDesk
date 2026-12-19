use super::*;
use std::{
    cell::Cell,
    collections::VecDeque,
    process::{Child, Command, Stdio},
};

const HELPER: Helper = Helper {
    pid: 41,
    start_ticks: 99,
};

#[derive(Clone, Copy, Default)]
enum Fault {
    #[default]
    None,
    Namespace,
    Birth,
    Pin,
    Ended,
}

struct Fixture {
    fault: Fault,
    error: io::ErrorKind,
    namespace: bool,
    namespace_answers: VecDeque<io::Result<bool>>,
    missing: bool,
    birth_ticks: u64,
    readiness: VecDeque<io::Result<bool>>,
    checks: Cell<usize>,
    expire_at: usize,
    pins: usize,
}

impl Default for Fixture {
    fn default() -> Self {
        Self {
            fault: Fault::None,
            error: io::ErrorKind::NotFound,
            namespace: true,
            namespace_answers: VecDeque::new(),
            missing: false,
            birth_ticks: HELPER.start_ticks,
            readiness: VecDeque::from([Ok(true)]),
            checks: Cell::new(0),
            expire_at: usize::MAX,
            pins: 0,
        }
    }
}

impl Evidence for Fixture {
    type Pin = u32;
    fn expired(&self) -> bool {
        let check = self.checks.get();
        self.checks.set(check + 1);
        check >= self.expire_at
    }
    fn same_namespace(&mut self) -> io::Result<bool> {
        if matches!(self.fault, Fault::Namespace) {
            return Err(self.error.into());
        }
        self.namespace_answers
            .pop_front()
            .unwrap_or(Ok(self.namespace))
    }
    fn birth(&mut self, pid: u32) -> io::Result<Helper> {
        if matches!(self.fault, Fault::Birth) {
            return Err(self.error.into());
        }
        Ok(Helper {
            pid,
            start_ticks: self.birth_ticks,
        })
    }
    fn pin(&mut self, pid: u32) -> io::Result<Option<Self::Pin>> {
        self.pins += 1;
        if matches!(self.fault, Fault::Pin) {
            return Err(self.error.into());
        }
        Ok((!self.missing).then_some(pid))
    }
    fn ended(&mut self, _: &Self::Pin) -> io::Result<bool> {
        if matches!(self.fault, Fault::Ended) {
            return Err(self.error.into());
        }
        self.readiness.pop_front().unwrap()
    }
}

#[test]
fn exact_probe_distinguishes_live_ended_and_reused_helpers() {
    let mut live = Fixture {
        readiness: VecDeque::from([Ok(false)]),
        ..Fixture::default()
    };
    assert_eq!(probe(HELPER, &mut live), ProbeResult::Live);
    assert_eq!(
        probe(HELPER, &mut Fixture::default()),
        ProbeResult::Ended(HELPER)
    );
    let mut reused = Fixture {
        birth_ticks: HELPER.start_ticks + 1,
        ..Fixture::default()
    };
    assert_eq!(probe(HELPER, &mut reused), ProbeResult::Unknown);
    assert_eq!(
        reused.readiness.len(),
        1,
        "no death inference from another birth"
    );
    let mut foreign = Fixture {
        namespace: false,
        ..Fixture::default()
    };
    assert_eq!(probe(HELPER, &mut foreign), ProbeResult::Unknown);
    assert_eq!(foreign.pins, 0, "never interpret a PID in a foreign view");
}

#[test]
fn only_kernel_absence_after_namespace_proof_retires_a_missing_helper() {
    let mut absent = Fixture {
        missing: true,
        ..Fixture::default()
    };
    assert_eq!(probe(HELPER, &mut absent), ProbeResult::Ended(HELPER));
    assert_eq!(
        absent.readiness.len(),
        1,
        "kernel ESRCH needs no proc or readiness fallback"
    );
    for fault in [Fault::Namespace, Fault::Birth, Fault::Pin, Fault::Ended] {
        for error in [
            io::ErrorKind::NotFound,
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::Other,
            io::ErrorKind::TimedOut,
        ] {
            let mut evidence = Fixture {
                fault,
                error,
                ..Fixture::default()
            };
            assert_eq!(probe(HELPER, &mut evidence), ProbeResult::Unknown);
        }
    }
    let mut foreign_absence = Fixture {
        namespace: false,
        missing: true,
        ..Fixture::default()
    };
    assert_eq!(probe(HELPER, &mut foreign_absence), ProbeResult::Unknown);
    assert_eq!(foreign_absence.pins, 0);
    // The final namespace check must succeed independently on both proof paths.
    for missing in [false, true] {
        for error in [
            None,
            Some(io::ErrorKind::PermissionDenied),
            Some(io::ErrorKind::NotFound),
            Some(io::ErrorKind::Other),
        ] {
            let last = error.map_or(Ok(false), |error| Err(error.into()));
            let mut evidence = Fixture {
                missing,
                namespace_answers: VecDeque::from([Ok(true), last]),
                ..Fixture::default()
            };
            assert_eq!(probe(HELPER, &mut evidence), ProbeResult::Unknown);
            assert!(
                evidence.namespace_answers.is_empty(),
                "both namespace checks ran"
            );
        }
    }
}

#[test]
fn exhausted_probe_budgets_never_turn_into_death_proofs() {
    // Every checkpoint on both paths, including after the final namespace read.
    for missing in [false, true] {
        let complete_checks = {
            let mut complete = Fixture {
                missing,
                ..Fixture::default()
            };
            assert_eq!(probe(HELPER, &mut complete), ProbeResult::Ended(HELPER));
            complete.checks.get()
        };
        for expire_at in 0..complete_checks {
            let mut evidence = Fixture {
                missing,
                expire_at,
                ..Fixture::default()
            };
            assert_eq!(
                probe(HELPER, &mut evidence),
                ProbeResult::Unknown,
                "checkpoint {expire_at}, missing {missing}"
            );
        }
    }
}

#[test]
fn proc_records_require_one_local_namespace_and_a_valid_birth() {
    assert!(same_proc_namespace(b"Name:\tfixture\nNSpid:\t41\n", 41));
    for record in [
        &b"NSpid:\t40\n"[..],
        &b"NSpid:\t41 41\n"[..],
        &b"NSpid:\t41\nNSpid:\t41\n"[..],
        &b"NSpid:\t0\n"[..],
        &b"NSpid:\t41 invalid\n"[..],
        &b"Name:\tfixture\n"[..],
    ] {
        assert!(!same_proc_namespace(record, 41));
    }
    // Comm is arbitrary bytes; a dead leader's state is not used as proof.
    let mut record = b"41 (fixture) (\xff\n) Z".to_vec();
    for _ in 0..18 {
        record.extend_from_slice(b" 0");
    }
    record.extend_from_slice(b" 99\n");
    assert_eq!(parse_birth(&record), Some(HELPER));
    for record in [
        b"41 (fixture) S".as_slice(),
        b"0 (fixture) Z",
        b"41 missing-comm",
        b"malformed",
    ] {
        assert_eq!(parse_birth(record), None);
    }
}

#[test]
fn batch_observation_returns_only_exact_ended_facts() {
    let helpers = [
        HELPER,
        Helper { pid: 42, ..HELPER },
        Helper { pid: 43, ..HELPER },
    ];
    let mut evidence = Fixture {
        readiness: VecDeque::from([Ok(true), Ok(false), Err(io::ErrorKind::Other.into())]),
        ..Fixture::default()
    };
    assert_eq!(observe(&helpers, &mut evidence), vec![HELPER]);
    assert_eq!(evidence.pins, 3);
    assert!(validate(&helpers).is_ok());
    for invalid in [
        vec![],
        vec![HELPER; MAX_HELPERS + 1],
        vec![HELPER, HELPER],
        vec![Helper { pid: 0, ..HELPER }],
        vec![Helper {
            start_ticks: 0,
            ..HELPER
        }],
        vec![Helper {
            pid: u32::MAX,
            ..HELPER
        }],
    ] {
        assert!(validate(&invalid).is_err());
    }
}

fn held_batch(busy: &Arc<AtomicBool>) -> (Batch, Arc<Permit>, mpsc::Sender<Vec<Helper>>) {
    let permit = Permit::acquire(busy).unwrap();
    let worker = Arc::clone(&permit);
    let (send, answer) = mpsc::channel();
    (
        Batch {
            answer: Some(answer),
            permit: Some(permit),
        },
        worker,
        send,
    )
}

#[test]
fn one_permit_covers_worker_completion_and_answer_consumption() {
    let busy = Arc::new(AtomicBool::new(false));
    let (mut batch, worker, send) = held_batch(&busy);
    assert!(batch.poll().is_none());
    send.send(vec![HELPER]).unwrap();
    drop(worker);
    assert!(
        Permit::acquire(&busy).is_err(),
        "completed answer still owns the permit"
    );
    assert_eq!(batch.poll(), Some(vec![HELPER]));
    assert!(batch.poll().is_none(), "consume an answer only once");
    drop(Permit::acquire(&busy).unwrap());

    let (mut batch, worker, send) = held_batch(&busy);
    send.send(vec![]).unwrap();
    assert_eq!(batch.poll(), Some(vec![]));
    assert!(
        Permit::acquire(&busy).is_err(),
        "consumption cannot abandon a running worker"
    );
    drop(worker);
    drop(Permit::acquire(&busy).unwrap());

    let (batch, worker, _) = held_batch(&busy);
    drop(batch);
    assert!(
        Permit::acquire(&busy).is_err(),
        "dropping a batch cannot overlap a worker"
    );
    drop(worker);
    drop(Permit::acquire(&busy).unwrap());

    let (mut batch, worker, send) = held_batch(&busy);
    drop(send);
    drop(worker);
    assert_eq!(
        batch.poll(),
        Some(vec![]),
        "unwinding provides no death facts"
    );
    drop(Permit::acquire(&busy).unwrap());
}

struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn kernel_pidfd_proves_only_the_exact_owned_child() {
    seeddesk_test_seal::seal_test!();
    let _stall = seeddesk_test_seal::hang_guard::StallGuard::start(
        "owned helper death",
        Duration::from_secs(60),
    );
    let directory = tempfile::tempdir().unwrap();
    let _clock = seeddesk_core::clock::harness::HarnessClock::install(directory.path());
    // Cat cannot exit until we close its held input or kill it. No sleep or
    // polling is needed, and Drop owns cleanup even after a failed assertion.
    let mut child = OwnedChild(
        Command::new("/bin/cat")
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let helper =
        parse_birth(&read_record(&format!("/proc/{}/stat", child.0.id())).unwrap()).unwrap();
    let pinned = Process::pin(helper.pid).unwrap().unwrap();
    let mut evidence = KernelEvidence {
        deadline: INSPECTION.deadline(Duration::from_secs(2)),
    };
    assert_eq!(probe(helper, &mut evidence), ProbeResult::Live);
    assert_eq!(
        probe(
            Helper {
                start_ticks: helper.start_ticks + 1,
                ..helper
            },
            &mut evidence
        ),
        ProbeResult::Unknown
    );
    child.0.kill().unwrap();
    let guard = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(60));
    assert!(
        pinned
            .wait(&|| seeddesk_test_seal::hang_guard::remaining(guard))
            .unwrap(),
        "owned child exit stalled"
    );
    // The child is still ours and unreaped, so neither PID reuse nor a parent
    // racing our observation can alter this fixture's outcome.
    assert_eq!(probe(helper, &mut evidence), ProbeResult::Ended(helper));
    assert!(child.0.wait().unwrap().code().is_none());
    assert!(pinned.ended().unwrap());
    let ordinary_record = directory.path().join("stat");
    seeddesk_atomic_file::write(&ordinary_record, b"not kernel evidence").unwrap();
    assert!(read_record(ordinary_record.to_str().unwrap()).is_err());
}

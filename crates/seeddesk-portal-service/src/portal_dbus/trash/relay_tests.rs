//! Real disposable policy sockets, with causally ordered fake replies.
use super::*;
use crate::portal_trash::{Call, Operation, Reply};
use seeddesk_core::desktop_service;
use std::os::unix::fs::PermissionsExt;

pub struct PolicyFixture {
    directory: tempfile::TempDir,
    listener: OwnedFd,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl PolicyFixture {
    pub fn start(serve: impl FnOnce(OwnedFd, u32) + Send + 'static) -> Self {
        let directory = tempfile::tempdir().unwrap();
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let path = directory.path().join("synthetic-trash-policy");
        // SAFETY: getuid only reads this test process's uid.
        let uid = unsafe { libc::getuid() };
        let listener = desktop_service::bind_listener(&path, uid).unwrap();
        let served = listener.try_clone().unwrap();
        Self {
            directory,
            listener,
            thread: Some(std::thread::spawn(move || serve(served, uid))),
        }
    }
    pub fn endpoint(&self) -> super::super::super::PolicyEndpoint {
        super::super::super::PolicyEndpoint::at(
            self.directory.path().join("synthetic-trash-policy"),
        )
    }
    pub fn finish(&mut self) {
        self.thread.take().unwrap().join().unwrap();
    }
}
impl Drop for PolicyFixture {
    fn drop(&mut self) {
        // Wake an accept on a failed test, then reap the fixture thread.
        desktop_service::shutdown_call(&self.listener);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
pub fn accepted(listener: &OwnedFd, uid: u32) -> (desktop_service::IncomingServiceCall, Operation) {
    let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(60));
    assert!(
        seeddesk_wait::ready(listener, seeddesk_wait::Interest::Readable, &|| {
            seeddesk_test_seal::hang_guard::remaining(deadline)
        })
        .unwrap()
    );
    let call = desktop_service::accept_call(listener, uid).unwrap();
    assert_eq!(call.peer_pid, std::process::id());
    assert!(call.descriptor.is_none(), "policy sees no file authority");
    let body: Call = serde_json::from_slice(&call.body).unwrap();
    assert_eq!(body.service, crate::portal_trash::SERVICE);
    assert_eq!(body.version, 1);
    let operation = body.operation;
    (call, operation)
}
pub fn answer(call: &desktop_service::IncomingServiceCall, reply: Reply) {
    desktop_service::answer_call(&call.connection, &serde_json::to_vec(&reply).unwrap()).unwrap();
}
fn input() -> Input {
    Input {
        operation: 9,
        caller_pid: std::process::id(),
        descriptor: tempfile::tempfile().unwrap().into(),
    }
}
fn backend() -> Arc<FakeBackend> {
    Arc::new(FakeBackend {
        outcome: Outcome::Moved(None),
        prepares: Arc::new(AtomicUsize::new(0)),
        puts: Arc::new(AtomicUsize::new(0)),
        validate_fd: true,
    })
}

fn run_case(
    control: &Control,
    serve: impl FnOnce(OwnedFd, u32) + Send + 'static,
) -> (Settlement, usize, usize) {
    let mut policy = PolicyFixture::start(serve);
    let backend = backend();
    let runner = worker::NativeRunner::new(policy.endpoint(), backend.clone());
    let settlement = runner.run(input(), control);
    policy.finish();
    (
        settlement,
        backend.prepares.load(Ordering::Acquire),
        backend.puts.load(Ordering::Acquire),
    )
}

#[test]
fn trash_relay_begin_commit_and_cancellation_contracts() {
    use crate::portal_trash::Refusal;
    // Retained watch commits once and finishes without delegating caller.
    let (settlement, _, puts) = run_case(&Control::new(), |listener, uid| {
        let (begin, operation) = accepted(&listener, uid);
        assert!(matches!(operation, Operation::Begin { operation: 9 }));
        assert_eq!(begin.delegated_pid, Some(std::process::id()));
        answer(&begin, Reply::Begun { lease: 7 });
        let (commit, operation) = accepted(&listener, uid);
        assert!(matches!(operation, Operation::Commit { lease: 7 }));
        assert_eq!(commit.delegated_pid, Some(std::process::id()));
        answer(&commit, Reply::Accepted);
        let (finish, operation) = accepted(&listener, uid);
        assert!(matches!(
            operation,
            Operation::Finish {
                lease: 7,
                completion: Completion::Moved,
                notice: None
            }
        ));
        assert_eq!(finish.delegated_pid, None);
        answer(&finish, Reply::Finished);
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(60));
        assert!(
            seeddesk_wait::ready(&begin.connection, seeddesk_wait::Interest::Ended, &|| {
                seeddesk_test_seal::hang_guard::remaining(deadline)
            })
            .unwrap()
        );
        assert!(desktop_service::connection_closed(&begin.connection));
    });
    assert_eq!(
        (settlement.outcome.result(), settlement.accounted, puts),
        (1, true, 1)
    );

    // Malformed, revoked, or dropped Begin drains tokenless once without preparing.
    for mode in 0..3u8 {
        let (settlement, prepares, puts) = run_case(&Control::new(), move |listener, uid| {
            let (begin, operation) = accepted(&listener, uid);
            assert!(matches!(operation, Operation::Begin { operation: 9 }));
            match mode {
                0 => desktop_service::answer_call(&begin.connection, b"{malformed").unwrap(),
                1 => answer(&begin, Reply::Revoked),
                _ => desktop_service::shutdown_call(&begin.connection),
            }
            let (finish, operation) = accepted(&listener, uid);
            assert!(matches!(
                operation,
                Operation::FinishUnbegun { operation: 9 }
            ));
            assert_eq!(finish.delegated_pid, None);
            answer(&finish, Reply::Finished);
        });
        assert_eq!(settlement.outcome.completion(), Completion::NotMoved);
        assert!(
            settlement.outcome.result() == 0 && settlement.accounted && prepares == 0 && puts == 0
        );
    }

    // Cancellation during unknown Begin waits for token then drains.
    let control = Arc::new(Control::new());
    let cancel = control.clone();
    let (settlement, prepares, puts) = run_case(&control, move |listener, uid| {
        let (begin, _) = accepted(&listener, uid);
        cancel.cancel();
        answer(&begin, Reply::Begun { lease: 7 });
        let (finish, operation) = accepted(&listener, uid);
        assert!(matches!(
            operation,
            Operation::Finish {
                lease: 7,
                completion: Completion::NotMoved,
                ..
            }
        ));
        answer(&finish, Reply::Finished);
    });
    assert_eq!(settlement.outcome.completion(), Completion::NotMoved);
    assert!(settlement.accounted && prepares == 0 && puts == 0);

    // Definitive Begin denial needs no drain or filesystem work.
    for reason in [
        Refusal::Locked,
        Refusal::Limit,
        Refusal::CallerGone,
        Refusal::InvalidArgument,
        Refusal::InvalidState,
    ] {
        let (settlement, prepares, puts) = run_case(&Control::new(), move |listener, uid| {
            let (begin, operation) = accepted(&listener, uid);
            assert!(matches!(operation, Operation::Begin { operation: 9 }));
            answer(&begin, Reply::Refused { reason });
            desktop_service::shutdown_call(&listener);
        });
        assert_eq!(settlement.outcome.completion(), Completion::NotMoved);
        assert!(settlement.accounted && prepares == 0 && puts == 0);
    }
}

#[test]
fn trash_relay_lost_replies_and_nonterminal_finish_accounting() {
    // Lost commit reply never attempts move or replays admission.
    let (settlement, _, puts) = run_case(&Control::new(), |listener, uid| {
        let (begin, _) = accepted(&listener, uid);
        answer(&begin, Reply::Begun { lease: 7 });
        let (commit, operation) = accepted(&listener, uid);
        assert!(matches!(operation, Operation::Commit { lease: 7 }));
        desktop_service::shutdown_call(&commit.connection);
        let (finish, operation) = accepted(&listener, uid);
        assert!(matches!(
            operation,
            Operation::Finish {
                lease: 7,
                completion: Completion::NotMoved,
                ..
            }
        ));
        answer(&finish, Reply::Finished);
    });
    assert!(settlement.outcome.result() == 0 && settlement.accounted && puts == 0);

    // Lost finish reply or nonterminal finish ack preserves verified move as unaccounted.
    for shutdown_finish in [true, false] {
        let (settlement, _, puts) = run_case(&Control::new(), move |listener, uid| {
            let (begin, _) = accepted(&listener, uid);
            answer(&begin, Reply::Begun { lease: 7 });
            let (commit, _) = accepted(&listener, uid);
            answer(&commit, Reply::Accepted);
            let (finish, operation) = accepted(&listener, uid);
            assert!(matches!(
                operation,
                Operation::Finish {
                    lease: 7,
                    completion: Completion::Moved,
                    ..
                }
            ));
            if shutdown_finish {
                desktop_service::shutdown_call(&finish.connection);
            } else {
                answer(&finish, Reply::Accepted);
            }
        });
        assert_eq!(settlement.outcome.completion(), Completion::Moved);
        assert!(settlement.outcome.result() == 1 && !settlement.accounted && puts == 1);
    }

    // Refused tokenless drain retains accounting without attempting a move.
    let (settlement, prepares, puts) = run_case(&Control::new(), |listener, uid| {
        let (begin, operation) = accepted(&listener, uid);
        assert!(matches!(operation, Operation::Begin { operation: 9 }));
        desktop_service::shutdown_call(&begin.connection);
        let (finish, operation) = accepted(&listener, uid);
        assert!(matches!(
            operation,
            Operation::FinishUnbegun { operation: 9 }
        ));
        assert_eq!(finish.delegated_pid, None);
        answer(
            &finish,
            Reply::Refused {
                reason: crate::portal_trash::Refusal::InvalidState,
            },
        );
    });
    assert_eq!(settlement.outcome.completion(), Completion::NotMoved);
    assert!(!settlement.accounted && prepares == 0 && puts == 0);
}

//! Off-thread memory and attachment cleanup lanes, plus the frontend-thread
//! marker shared across UI, test-jobs history and attachment teardown.

use crate::events::mpsc::{self, SyncSender};
use std::{
    cell::Cell,
    io,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    thread,
};

const CAPACITY: usize = 128;

static DIAGNOSTIC_SINK: OnceLock<fn(String)> = OnceLock::new();

/// Install the process diagnostic logger once during Mutator startup so
/// cleanup-worker faults are reported without depending on the binary crate.
pub fn set_diagnostic_sink(sink: fn(String)) {
    let _ = DIAGNOSTIC_SINK.set(sink);
}

pub fn mutator_panic_detail(payload: &(dyn std::any::Any + Send)) -> &str {
    payload
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| payload.downcast_ref::<&'static str>().copied())
        .unwrap_or("non-string panic payload")
}

fn emit_diagnostic(line: String) {
    if let Some(sink) = DIAGNOSTIC_SINK.get() {
        sink(line);
    }
}

thread_local! {
    static FRONTEND_THREAD: Cell<bool> = const { Cell::new(false) };
}

pub struct FrontendThread(bool);

impl FrontendThread {
    pub fn enter() -> Self {
        Self(FRONTEND_THREAD.replace(true))
    }
}

impl Drop for FrontendThread {
    fn drop(&mut self) {
        FRONTEND_THREAD.set(self.0);
    }
}

pub fn on_frontend_thread() -> bool {
    FRONTEND_THREAD.get()
}

type Cleanup = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct CleanupOverflowState {
    running: bool,
    queue: std::collections::VecDeque<Cleanup>,
}

#[derive(Default)]
struct CleanupOverflow {
    state: Mutex<CleanupOverflowState>,
    start_failure_reported: AtomicBool,
}

impl CleanupOverflow {
    fn submit(self: &Arc<Self>, cleanup: Cleanup, spawn: impl FnOnce(Cleanup) -> io::Result<()>) {
        {
            let mut state = self.state.lock().unwrap();
            state.queue.push_back(cleanup);
            if state.running {
                return;
            }
            state.running = true;
        }
        let overflow = self.clone();
        let worker: Cleanup = Box::new(move || loop {
            let cleanup = {
                let mut state = overflow.state.lock().unwrap();
                match state.queue.pop_front() {
                    Some(cleanup) => cleanup,
                    None => {
                        state.running = false;
                        return;
                    }
                }
            };
            // A failed retired-data destructor must not strand later cleanup.
            run_cleanup(cleanup);
        });
        if spawn(worker).is_err() {
            if !self.start_failure_reported.swap(true, Ordering::AcqRel) {
                emit_diagnostic(
                    "mutator_attachment_cleanup_deferred reason=worker-unavailable\n".to_owned(),
                );
            }
            // Only a thread-start failure uses the caller as the last resort.
            // Log first, release the mutex, then destroy the rejected data.
            let retired = {
                let mut state = self.state.lock().unwrap();
                state.running = false;
                std::mem::take(&mut state.queue)
            };
            drop(retired);
        }
    }
}

// Only memory retirement may enter the overflow worker. Attachment I/O
// holds just its stage path, pinned directory and lease in this main-lane list.
#[derive(Default)]
struct CleanupIoLane {
    queue: Mutex<std::collections::VecDeque<Cleanup>>,
    running: AtomicBool,
    unavailable_reported: AtomicBool,
}

struct RunningIoCleanup(Arc<CleanupIoLane>);

impl Drop for RunningIoCleanup {
    fn drop(&mut self) {
        self.0.running.store(false, Ordering::Release);
    }
}

impl CleanupIoLane {
    fn submit(&self, sender: Option<&SyncSender<Option<Cleanup>>>, cleanup: Cleanup) {
        self.queue.lock().unwrap().push_back(cleanup);
        if let Some(sender) = sender {
            match sender.try_send(None) {
                Ok(()) | Err(mpsc::TrySendError::Full(_)) => return,
                Err(mpsc::TrySendError::Disconnected(_)) => {}
            }
        }
        // Only failure to start the main worker reaches this path; its loop
        // catches cleanup panics. The attachment janitor remains recovery.
        if !self.unavailable_reported.swap(true, Ordering::AcqRel) {
            emit_diagnostic(
                "mutator_attachment_cleanup_deferred reason=io-worker-unavailable\n".to_owned(),
            );
        }
        let retired = std::mem::take(&mut *self.queue.lock().unwrap());
        drop(retired);
    }

    fn take(self: &Arc<Self>) -> Option<Cleanup> {
        let cleanup = self.queue.lock().unwrap().pop_front()?;
        self.running.store(true, Ordering::Release);
        let guard = RunningIoCleanup(self.clone());
        Some(Box::new(move || {
            let _guard = guard;
            run_cleanup(cleanup);
        }))
    }
}

fn run_cleanup(cleanup: Cleanup) {
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(cleanup)).is_err() {
        emit_diagnostic("mutator_attachment_cleanup_deferred reason=cleanup-panicked\n".to_owned());
    }
}

fn enqueue_cleanup(
    sender: Option<&SyncSender<Option<Cleanup>>>,
    io_running: bool,
    overflow: &Arc<CleanupOverflow>,
    cleanup: Cleanup,
    spawn: impl FnOnce(Cleanup) -> io::Result<()>,
) {
    let rejected = if io_running {
        cleanup
    } else {
        match sender {
            Some(sender) => match sender.try_send(Some(cleanup)) {
                Ok(()) => return,
                Err(
                    mpsc::TrySendError::Full(Some(cleanup))
                    | mpsc::TrySendError::Disconnected(Some(cleanup)),
                ) => cleanup,
                Err(_) => unreachable!("memory admission carries a cleanup"),
            },
            None => cleanup,
        }
    };
    overflow.submit(rejected, spawn);
}

/// Moves queued memory closures to overflow before attachment I/O; None wake tokens are safe to
/// drop since the worker checks the I/O lane before each recv.
fn move_waiting_memory_to_overflow(
    receiver: &mpsc::Receiver<Option<Cleanup>>,
    overflow: &Arc<CleanupOverflow>,
    spawn: impl Fn(Cleanup) -> io::Result<()>,
) {
    while let Ok(message) = receiver.try_recv() {
        if let Some(cleanup) = message {
            overflow.submit(cleanup, &spawn);
        }
    }
}

fn spawn_overflow_worker(worker: Cleanup) -> io::Result<()> {
    thread::Builder::new()
        .name("mutator-cleanup-overflow".to_owned())
        .spawn(worker)
        .map(|_| ())
}

struct CleanupSystem {
    sender: Option<SyncSender<Option<Cleanup>>>,
    io: Arc<CleanupIoLane>,
    overflow: Arc<CleanupOverflow>,
}

fn cleanup_system() -> &'static CleanupSystem {
    static CLEANUP: OnceLock<CleanupSystem> = OnceLock::new();
    CLEANUP.get_or_init(|| {
        let io = Arc::new(CleanupIoLane::default());
        let overflow = Arc::new(CleanupOverflow::default());
        let lane = io.clone();
        let spill = overflow.clone();
        let (sender, receiver) = mpsc::sync_channel::<Option<Cleanup>>(CAPACITY);
        let sender = thread::Builder::new()
            .name("mutator-disk-cleanup".to_owned())
            .spawn(move || loop {
                if let Some(cleanup) = lane.take() {
                    move_waiting_memory_to_overflow(&receiver, &spill, spawn_overflow_worker);
                    cleanup();
                    continue;
                }
                match receiver.recv() {
                    Ok(Some(cleanup)) => run_cleanup(cleanup),
                    Ok(None) => {} // I/O queued beside the bounded mailbox.
                    Err(_) => return,
                }
            })
            .ok()
            .map(|_| sender);
        CleanupSystem {
            sender,
            io,
            overflow,
        }
    })
}

/// Retire memory only. While attachment I/O is running, bypass the main
/// mailbox so the one overflow worker can keep freeing independent owners.
pub fn defer_cleanup(work: impl FnOnce() + Send + 'static) {
    let system = cleanup_system();
    enqueue_cleanup(
        system.sender.as_ref(),
        system.io.running.load(Ordering::Acquire),
        &system.overflow,
        Box::new(work),
        spawn_overflow_worker,
    );
}

/// Retire one independent attachment stage on the main worker only. The list
/// retains its small I/O closure while the bounded mailbox is full; its wake
/// cannot displace a memory closure or put disk I/O on the overflow worker.
pub fn defer_io_cleanup(work: impl FnOnce() + Send + 'static) {
    let system = cleanup_system();
    system.io.submit(system.sender.as_ref(), Box::new(work));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_blocked_cleanup_lane_uses_one_fifo_overflow_worker_and_frees_every_owner() {
        seeddesk_test_seal::seal_test!();
        let (sender, receiver) = mpsc::sync_channel::<Option<Cleanup>>(CAPACITY);
        let overflow = Arc::new(CleanupOverflow::default());
        let started = std::cell::Cell::new(0);
        let workers = std::cell::RefCell::new(Vec::<Cleanup>::new());
        let dropped = Arc::new(Mutex::new(Vec::new()));
        struct Owner(usize, Arc<Mutex<Vec<(usize, bool)>>>);
        impl Drop for Owner {
            fn drop(&mut self) {
                self.1.lock().unwrap().push((self.0, on_frontend_thread()));
            }
        }
        {
            let _frontend = FrontendThread::enter();
            // The main worker is held: it cannot consume any mailbox entry yet.
            for index in 0..CAPACITY + 4 {
                let owner = Owner(index, dropped.clone());
                enqueue_cleanup(
                    Some(&sender),
                    false,
                    &overflow,
                    Box::new(move || drop(owner)),
                    |worker| {
                        started.set(started.get() + 1);
                        workers.borrow_mut().push(worker);
                        Ok(())
                    },
                );
            }
            assert!(
                dropped.lock().unwrap().is_empty(),
                "no retired value drops on the caller"
            );
            assert_eq!(
                started.get(),
                1,
                "one overflow worker serves every rejected value"
            );
            assert_eq!(overflow.state.lock().unwrap().queue.len(), 4);
            assert!(overflow.state.lock().unwrap().running);
        }
        // The deterministic executor releases the overflow first, while the
        // ordinary mailbox is still held. Each lane must retain its own FIFO.
        workers.borrow_mut().pop().unwrap()();
        assert_eq!(
            *dropped.lock().unwrap(),
            (CAPACITY..CAPACITY + 4)
                .map(|index| (index, false))
                .collect::<Vec<_>>()
        );
        assert!(
            !overflow.state.lock().unwrap().running,
            "the idle overflow exits"
        );
        for _ in 0..CAPACITY {
            receiver.try_recv().unwrap().unwrap()();
        }
        let result = dropped.lock().unwrap();
        assert_eq!(
            &result[4..],
            &(0..CAPACITY)
                .map(|index| (index, false))
                .collect::<Vec<_>>()
        );
        let mut identities = result.iter().map(|(index, _)| *index).collect::<Vec<_>>();
        identities.sort_unstable();
        assert_eq!(identities, (0..CAPACITY + 4).collect::<Vec<_>>());
        assert_eq!(started.get(), 1, "a third cleanup worker was never started");
    }

    #[test]
    fn an_unavailable_cleanup_lane_still_hands_ownership_to_one_overflow_worker() {
        seeddesk_test_seal::seal_test!();
        let overflow = Arc::new(CleanupOverflow::default());
        let tasks = std::cell::RefCell::new(Vec::<Cleanup>::new());
        let freed = Arc::new(AtomicBool::new(false));
        let flag = freed.clone();
        enqueue_cleanup(
            None,
            false,
            &overflow,
            Box::new(move || {
                assert!(!on_frontend_thread());
                flag.store(true, Ordering::Release);
            }),
            |worker| {
                tasks.borrow_mut().push(worker);
                Ok(())
            },
        );
        assert!(!freed.load(Ordering::Acquire));
        tasks.borrow_mut().pop().unwrap()();
        assert!(freed.load(Ordering::Acquire));
        assert!(!overflow.state.lock().unwrap().running);
    }

    #[test]
    fn blocked_attachment_cleanup_does_not_hold_memory_retirement_or_send_io_to_overflow() {
        seeddesk_test_seal::seal_test!();
        // The mailbox has room after both wake tokens, so only the running-I/O
        // bypass can keep the memory closure out of the main lane.
        let (sender, receiver) = mpsc::sync_channel::<Option<Cleanup>>(CAPACITY);
        let io = Arc::new(CleanupIoLane::default());
        let overflow = Arc::new(CleanupOverflow::default());
        let workers = std::cell::RefCell::new(Vec::<Cleanup>::new());
        let freed = Arc::new(AtomicBool::new(false));
        let cleaned = Arc::new(Mutex::new(Vec::new()));
        // Hold an actual main-lane I/O claim before executing its closure.
        let first = cleaned.clone();
        io.submit(
            Some(&sender),
            Box::new(move || first.lock().unwrap().push(1)),
        );
        let blocked_attachment = io.take().unwrap();
        assert!(io.running.load(Ordering::Acquire));
        let second = cleaned.clone();
        io.submit(
            Some(&sender),
            Box::new(move || second.lock().unwrap().push(2)),
        );
        assert_eq!(io.queue.lock().unwrap().len(), 1);
        let flag = freed.clone();
        {
            let _frontend = FrontendThread::enter();
            enqueue_cleanup(
                Some(&sender),
                io.running.load(Ordering::Acquire),
                &overflow,
                Box::new(move || {
                    assert!(!on_frontend_thread());
                    flag.store(true, Ordering::Release);
                }),
                |worker| {
                    workers.borrow_mut().push(worker);
                    Ok(())
                },
            );
        }
        assert_eq!(workers.borrow().len(), 1);
        workers.borrow_mut().pop().unwrap()();
        assert!(freed.load(Ordering::Acquire));
        assert!(
            cleaned.lock().unwrap().is_empty(),
            "neither attachment ran on the memory lane"
        );
        blocked_attachment();
        io.take().unwrap()();
        assert_eq!(*cleaned.lock().unwrap(), [1, 2]);
        assert!(!io.running.load(Ordering::Acquire));
        // The main mailbox held only the two I/O wake tokens, never the memory.
        assert!(receiver.try_recv().unwrap().is_none());
        assert!(receiver.try_recv().unwrap().is_none());
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }

    #[test]
    fn memory_already_waiting_moves_to_overflow_before_attachment_io_runs() {
        seeddesk_test_seal::seal_test!();
        let (sender, receiver) = mpsc::sync_channel::<Option<Cleanup>>(CAPACITY);
        let io = Arc::new(CleanupIoLane::default());
        let overflow = Arc::new(CleanupOverflow::default());
        let workers = std::cell::RefCell::new(Vec::<Cleanup>::new());
        let order = Arc::new(Mutex::new(Vec::new()));
        // Memory retired while no I/O runs enters the main mailbox.
        let memory = order.clone();
        enqueue_cleanup(
            Some(&sender),
            io.running.load(Ordering::Acquire),
            &overflow,
            Box::new(move || memory.lock().unwrap().push("memory")),
            |_| panic!("an idle main lane takes memory itself"),
        );
        // An attachment stage arrives after it and overtakes the mailbox.
        let attachment = order.clone();
        io.submit(
            Some(&sender),
            Box::new(move || attachment.lock().unwrap().push("attachment")),
        );
        let claimed = io.take().unwrap();
        move_waiting_memory_to_overflow(&receiver, &overflow, |worker| {
            workers.borrow_mut().push(worker);
            Ok(())
        });
        assert_eq!(
            workers.borrow().len(),
            1,
            "the waiting memory left the main lane"
        );
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        workers.borrow_mut().pop().unwrap()();
        claimed();
        assert_eq!(*order.lock().unwrap(), ["memory", "attachment"]);
    }
}

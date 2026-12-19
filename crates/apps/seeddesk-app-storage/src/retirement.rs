//! One sleeping worker for resource destructors that may wait on storage.

use std::sync::{
    mpsc::{self, Receiver, Sender},
    Arc, Mutex, Once, OnceLock,
};

type Resource = Box<dyn Send>;
type Queue = Arc<Mutex<Receiver<Resource>>>;

struct Worker {
    sent: Sender<Resource>,
    // A ready handle retains the receiver as well as the sender. Sending a
    // content cleanup therefore cannot drop it on its caller via SendError.
    _received: Queue,
    thread: std::thread::JoinHandle<()>,
}

/// A started worker, retained before any transport content is accumulated.
#[derive(Clone)]
pub struct Ready(Arc<Worker>);

impl Ready {
    pub fn retire<T: Send + 'static>(&self, value: T) {
        self.retire_boxed(Box::new(value));
    }

    fn retire_boxed(&self, value: Resource) {
        // This handle owns the live receiver even if the caller is its last
        // producer. The loop catches every resource destructor panic.
        assert!(
            self.0.sent.send(value).is_ok(),
            "a retained retirement receiver cannot disconnect"
        );
    }
}

struct Retirement {
    worker: OnceLock<Option<Arc<Worker>>>,
    warning: Once,
}

impl Retirement {
    const fn new() -> Self {
        Self {
            worker: OnceLock::new(),
            warning: Once::new(),
        }
    }

    fn ready(
        &self,
        start: impl FnOnce(Queue) -> std::io::Result<std::thread::JoinHandle<()>>,
    ) -> Option<Ready> {
        let worker = self.worker.get_or_init(|| {
            let (sent, received) = mpsc::channel();
            let received = Arc::new(Mutex::new(received));
            start(Arc::clone(&received)).ok().map(|thread| {
                Arc::new(Worker {
                    sent,
                    _received: received,
                    thread,
                })
            })
        });
        worker
            .as_ref()
            .filter(|worker| !worker.thread.is_finished())
            .map(|worker| Ready(Arc::clone(worker)))
    }

    fn send(
        &self,
        value: Resource,
        start: impl FnOnce(Queue) -> std::io::Result<std::thread::JoinHandle<()>>,
    ) {
        if let Some(worker) = self.ready(start) {
            worker.retire_boxed(value);
            return;
        }

        self.warning.call_once(|| {
            eprintln!("Background resource cleanup is unavailable; resources are released on the calling thread.");
        });
        drop(value);
    }
}

fn run(received: Queue) {
    let received = received
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for value in received.iter() {
        // A destructor panic must not strand every later descriptor or lease.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(value)));
    }
}

fn start(received: Queue) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("resource-retirement".into())
        .spawn(move || run(received))
}

static RETIREMENT: Retirement = Retirement::new();

/// The process's started worker, starting it now if it is not yet running:
/// `None` when it cannot start. A caller that must not lose a resource to a
/// caller-side drop admits its work only with a worker in hand.
pub fn ready() -> Option<Ready> {
    RETIREMENT.ready(start)
}

/// Moves an owned resource whose Drop may block on storage/services to a lazy FIFO cleanup worker
/// off window threads (never joined at exit; kernel reaps remaining fds/locks).
/// Falls back to dropping on the calling thread and logging once if the worker cannot start or
/// ended.
pub fn retire<T: Send + 'static>(value: T) {
    RETIREMENT.send(Box::new(value), start);
}

/// Exercise the real fallback without changing the process-wide worker.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn retire_with_failed_start_for_test<T: Send + 'static>(value: T) {
    Retirement::new().send(Box::new(value), |_| {
        Err(std::io::Error::other("injected retirement worker refusal"))
    });
}

/// A worker whose start was refused, without changing the process-wide one.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn refused_ready_for_test() -> Option<Ready> {
    let retirement = Retirement::new();
    let ready = retirement.ready(|_| Err(std::io::Error::other("injected worker refusal")));
    assert!(
        !retirement.warning.is_completed(),
        "admission has no caller-drop fallback"
    );
    ready
}

/// A synchronized hold of the existing process worker, released even on panic.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub struct HeldCleanup(Option<Sender<()>>);

#[cfg(any(test, feature = "test-support"))]
impl Drop for HeldCleanup {
    fn drop(&mut self) {
        if let Some(release) = self.0.take() {
            let _ = release.send(());
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn hold_for_test() -> HeldCleanup {
    struct Hold {
        entered: Sender<()>,
        release: Receiver<()>,
    }
    impl Drop for Hold {
        fn drop(&mut self) {
            let _ = self.entered.send(());
            let _ = self.release.recv();
        }
    }
    let (entered, waiting) = mpsc::channel();
    let (release, held) = mpsc::channel();
    ready().expect("cleanup worker started").retire(Hold {
        entered,
        release: held,
    });
    waiting.recv().expect("worker holds cleanup");
    HeldCleanup(Some(release))
}

/// Test-only channel barrier waiting for already-retired resources to drop (not a timer or join);
/// never call from a window thread.
#[doc(hidden)]
#[cfg(any(test, feature = "test-support"))]
pub fn finish_retirements_for_test() {
    struct Finished(Sender<()>);
    impl Drop for Finished {
        fn drop(&mut self) {
            let _ = self.0.send(());
        }
    }
    let (sent, received) = mpsc::channel();
    retire(Finished(sent));
    received.recv().expect("resource retirement answered");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Watched {
        index: usize,
        started: Sender<(usize, std::thread::ThreadId)>,
        release: Option<Receiver<()>>,
    }
    impl Drop for Watched {
        fn drop(&mut self) {
            let _ = self.started.send((self.index, std::thread::current().id()));
            if let Some(release) = &self.release {
                let _ = release.recv();
            }
        }
    }

    #[test]
    fn held_cleanup_returns_to_the_caller_and_one_worker_drops_in_order() {
        let queue = Retirement::new();
        let starts = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&starts);
        let (started, events) = mpsc::channel();
        let (release, held) = mpsc::channel();
        queue.send(
            Box::new(Watched {
                index: 1,
                started: started.clone(),
                release: Some(held),
            }),
            move |received| {
                count.fetch_add(1, Ordering::SeqCst);
                start(received)
            },
        );
        let (_, worker) = events.recv().unwrap();
        assert_ne!(worker, std::thread::current().id());
        for index in [2, 3] {
            queue.send(
                Box::new(Watched {
                    index,
                    started: started.clone(),
                    release: None,
                }),
                |_| panic!("a held retirement must not start another worker"),
            );
        }
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        assert_eq!(events.try_recv(), Err(mpsc::TryRecvError::Empty));
        release.send(()).unwrap();
        assert_eq!(events.recv().unwrap(), (2, worker));
        assert_eq!(events.recv().unwrap(), (3, worker));
        // Closing this local queue ends its worker; production's queue lives
        // for the process and nothing waits for it at exit.
        drop(queue);
    }

    #[test]
    fn failed_worker_start_keeps_the_value_and_falls_back_on_the_caller() {
        let queue = Retirement::new();
        let (started, events) = mpsc::channel();
        queue.send(
            Box::new(Watched {
                index: 1,
                started: started.clone(),
                release: None,
            }),
            |_| Err(std::io::Error::other("injected worker refusal")),
        );
        queue.send(
            Box::new(Watched {
                index: 2,
                started,
                release: None,
            }),
            |_| panic!("one initialization per retirement queue"),
        );
        assert_eq!(events.recv().unwrap(), (1, std::thread::current().id()));
        assert_eq!(events.recv().unwrap(), (2, std::thread::current().id()));
        assert!(queue.warning.is_completed());
    }

    #[test]
    fn a_panicking_destructor_does_not_strand_the_next_resource() {
        struct Broken;
        impl Drop for Broken {
            fn drop(&mut self) {
                panic!("injected destructor panic");
            }
        }
        let queue = Retirement::new();
        let (started, events) = mpsc::channel();
        queue.send(Box::new(Broken), start);
        queue.send(
            Box::new(Watched {
                index: 2,
                started,
                release: None,
            }),
            start,
        );
        assert_eq!(events.recv().unwrap().0, 2);
    }
}

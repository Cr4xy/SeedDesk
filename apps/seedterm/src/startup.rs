//! Finite background ownership of the complete cwd → PTY → exec handshake.
//! Closing a tab cancels admission immediately, without joining blocked I/O.
//! A blocked worker keeps its permit until it returns, including after close.

use crate::pty::Pty;
use seeddesk_wait::{self as wait, Receiver};
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc,
};

const MAX_STARTS: usize = 4;
#[derive(Clone, Default)]
pub struct Pool {
    active: Arc<AtomicUsize>,
    workers: seeddesk_app_storage::owned_work::RunWorkers,
}

impl Pool {
    /// Finish after every window and task receiver has gone. A cancelled
    /// start can still return a PTY, which must reach the reaper before exit.
    pub fn finish(self) {
        self.workers.finish();
    }

    /// Whether a start asked for now would be admitted. Only the window
    /// thread admits starts, and workers only ever give their permits back,
    /// so a yes stays true until the window thread itself starts something.
    pub fn admits(&self) -> bool {
        self.active.load(Ordering::Acquire) < MAX_STARTS
    }
}

struct Permit(Arc<AtomicUsize>);
impl Permit {
    fn take(active: &Arc<AtomicUsize>) -> io::Result<Self> {
        let mut count = active.load(Ordering::Acquire);
        loop {
            if count >= MAX_STARTS {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "Four terminal operations are still pending. Try again when one finishes.",
                ));
            }
            match active.compare_exchange_weak(
                count,
                count + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Ok(Self(active.clone())),
                Err(current) => count = current,
            }
        }
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

pub struct Task<T> {
    incoming: Receiver<io::Result<T>>,
    cancelled: Arc<AtomicBool>,
}
pub type Start = Task<Pty>;
impl<T: Send + 'static> Task<T> {
    pub fn spawn(
        pool: &Pool,
        work: impl FnOnce(&AtomicBool) -> io::Result<T> + Send + 'static,
    ) -> io::Result<Self> {
        let permit = Permit::take(&pool.active)?;
        let (sender, incoming) = wait::sync_channel(1)?;
        let cancelled = Arc::new(AtomicBool::new(false));
        let stop = cancelled.clone();
        let _ = pool.workers.spawn("terminal-start", move || {
            // The permit is this closure's from here on: an early return
            // gives it back as the closure ends.
            if stop.load(Ordering::Acquire) {
                return;
            }
            let result = work(&stop);
            // Release permit before sending so the woken turn can admit the next waiting start.
            drop(permit);
            // Sending to a retired receiver returns ownership here; dropping
            // the PTY hands any child to its existing background reaper.
            if !stop.load(Ordering::Acquire) {
                let _ = sender.send(result);
            }
        })?;
        Ok(Self {
            incoming,
            cancelled,
        })
    }
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.incoming.as_fd()
    }
    pub fn take(&self) -> Option<io::Result<T>> {
        match self.incoming.try_recv() {
            Ok(result) => Some(result),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err(io::Error::other(
                "The terminal operation stopped before finishing.",
            ))),
        }
    }
    #[cfg(test)]
    pub fn wait(&self) {
        wait::ready(self.fd(), wait::Interest::Readable, &wait::Forever).unwrap();
    }
}
impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finishing_run_workers_releases_late_cancelled_results_before_exit() {
        struct LateResult(Arc<AtomicBool>);
        impl Drop for LateResult {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }

        let released = Arc::new(AtomicBool::new(false));
        let observed = released.clone();
        let pool = Pool::default();
        let (entered, arrived) = std::sync::mpsc::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let task = Task::spawn(&pool, move |_| {
            entered.send(()).unwrap();
            wait.recv().unwrap();
            Ok(LateResult(released))
        })
        .unwrap();
        arrived.recv().unwrap();
        drop(task);
        release.send(()).unwrap();
        pool.finish();
        assert!(
            observed.load(Ordering::Acquire),
            "a late owned result outlived final run cleanup"
        );
    }
}

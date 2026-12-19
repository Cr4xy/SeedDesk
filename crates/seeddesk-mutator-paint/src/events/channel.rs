//! std channel ownership and admission, with event-loop readiness.
use super::notify;
use ::std::{
    cell::Cell,
    sync::{
        atomic::{AtomicIsize, AtomicUsize, Ordering},
        mpsc as std, Arc,
    },
    time::Duration,
};
pub use std::{RecvError, RecvTimeoutError, SendError, TryRecvError, TrySendError};

#[derive(Debug)]
struct State {
    queued: AtomicIsize,
    ready: seeddesk_wait::Signal,
    senders: AtomicUsize,
}
impl State {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            queued: AtomicIsize::new(0),
            ready: seeddesk_wait::Signal::new(),
            senders: AtomicUsize::new(1),
        })
    }
    fn sent(&self, success: bool) {
        if success {
            // A rendezvous receiver may finish before send returns. Signed
            // accounting records that debt until publication completes.
            self.queued.fetch_add(1, Ordering::AcqRel);
            self.ready.notify();
            notify();
        }
    }
    fn received(&self) {
        self.queued.fetch_sub(1, Ordering::AcqRel);
    }
    fn sender_gone(&self) {
        if self.senders.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.ready.notify();
            notify();
        }
    }
}
pub struct Sender<T>(Option<std::Sender<T>>, Arc<State>);
pub struct SyncSender<T>(Option<std::SyncSender<T>>, Arc<State>);
pub struct Receiver<T>(std::Receiver<T>, Arc<State>, Cell<bool>);

pub fn channel<T>() -> (Sender<T>, Receiver<T>) {
    let (sender, receiver) = std::channel();
    let state = State::new();
    (
        Sender(Some(sender), state.clone()),
        Receiver(receiver, state, Cell::new(false)),
    )
}
pub fn sync_channel<T>(capacity: usize) -> (SyncSender<T>, Receiver<T>) {
    let (sender, receiver) = std::sync_channel(capacity);
    let state = State::new();
    (
        SyncSender(Some(sender), state.clone()),
        Receiver(receiver, state, Cell::new(false)),
    )
}
impl<T> Sender<T> {
    pub fn send(&self, value: T) -> Result<(), SendError<T>> {
        let result = self.0.as_ref().unwrap().send(value);
        self.1.sent(result.is_ok());
        result
    }
}
impl<T> SyncSender<T> {
    pub fn send(&self, value: T) -> Result<(), SendError<T>> {
        let result = self.0.as_ref().unwrap().send(value);
        self.1.sent(result.is_ok());
        result
    }
    pub fn try_send(&self, value: T) -> Result<(), TrySendError<T>> {
        let result = self.0.as_ref().unwrap().try_send(value);
        self.1.sent(result.is_ok());
        result
    }
}
impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        self.1.senders.fetch_add(1, Ordering::Relaxed);
        Self(self.0.clone(), self.1.clone())
    }
}
impl<T> Clone for SyncSender<T> {
    fn clone(&self) -> Self {
        self.1.senders.fetch_add(1, Ordering::Relaxed);
        Self(self.0.clone(), self.1.clone())
    }
}
impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        drop(self.0.take());
        self.1.sender_gone();
    }
}
impl<T> Drop for SyncSender<T> {
    fn drop(&mut self) {
        drop(self.0.take());
        self.1.sender_gone();
    }
}
impl<T> Receiver<T> {
    pub fn subscribe(&self) -> ::std::io::Result<Arc<seeddesk_wait::Wake>> {
        self.1.ready.subscribe()
    }
    /// This is only readiness. A consumer still takes the authoritative queue,
    /// including disconnect. An observed disconnect ceases to be ready.
    pub fn is_ready(&self) -> bool {
        self.1.queued.load(Ordering::Acquire) > 0
            || (!self.2.get() && self.1.senders.load(Ordering::Acquire) == 0)
    }
    pub fn try_recv(&self) -> Result<T, TryRecvError> {
        let result = self.0.try_recv();
        match &result {
            Ok(_) => {
                self.1.received();
                if self.is_ready() {
                    notify();
                }
            }
            Err(TryRecvError::Disconnected) => self.2.set(true),
            Err(TryRecvError::Empty) => {}
        }
        result
    }
    pub fn recv(&self) -> Result<T, RecvError> {
        let result = self.0.recv();
        if result.is_ok() {
            self.1.received();
        } else {
            self.2.set(true);
        }
        result
    }
    pub fn recv_timeout(&self, timeout: Duration) -> Result<T, RecvTimeoutError> {
        let result = self.0.recv_timeout(timeout);
        if result.is_ok() {
            self.1.received();
        } else if matches!(result, Err(RecvTimeoutError::Disconnected)) {
            self.2.set(true);
        }
        result
    }
    /// Subscribe before checking the queue; already-published values win over stop cancellation.
    pub fn recv_with_stop(
        &self,
        stop: &seeddesk_wait::Flag,
        bound: &impl seeddesk_wait::Bound,
    ) -> ::std::io::Result<Result<Option<T>, RecvError>> {
        use ::std::os::fd::AsFd;
        let wake = self.1.ready.subscribe()?;
        loop {
            wake.clear()?;
            match self.try_recv() {
                Ok(value) => return Ok(Ok(Some(value))),
                Err(TryRecvError::Disconnected) => return Ok(Err(RecvError)),
                Err(TryRecvError::Empty) => {}
            }
            if stop.is_raised() {
                return Ok(Ok(None));
            }
            if seeddesk_wait::first_ready(
                &[
                    (wake.as_fd(), seeddesk_wait::Interest::Readable),
                    (stop.as_fd(), seeddesk_wait::Interest::Readable),
                ],
                bound,
            )?
            .is_none()
            {
                return Ok(Ok(None));
            }
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn try_iter(&self) -> impl Iterator<Item = T> + '_ {
        ::std::iter::from_fn(|| self.try_recv().ok())
    }
}
pub struct IntoIter<T>(Receiver<T>);
impl<T> Iterator for IntoIter<T> {
    type Item = T;
    fn next(&mut self) -> Option<T> {
        self.0.recv().ok()
    }
}
impl<T> IntoIterator for Receiver<T> {
    type Item = T;
    type IntoIter = IntoIter<T>;
    fn into_iter(self) -> Self::IntoIter {
        IntoIter(self)
    }
}

impl<T> ::std::fmt::Debug for Sender<T> {
    fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        f.write_str("Sender(..)")
    }
}
impl<T> ::std::fmt::Debug for SyncSender<T> {
    fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        f.write_str("SyncSender(..)")
    }
}
impl<T> ::std::fmt::Debug for Receiver<T> {
    fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
        f.write_str("Receiver(..)")
    }
}

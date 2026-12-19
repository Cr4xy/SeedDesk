//! Completion messages with an owner-supplied event-loop wake.
use std::sync::{mpsc, Arc};

pub struct Sender<T> {
    send: Option<mpsc::Sender<T>>,
    wake: Arc<dyn Fn() + Send + Sync>,
}
impl<T> Clone for Sender<T> {
    fn clone(&self) -> Self {
        Self {
            send: self.send.clone(),
            wake: self.wake.clone(),
        }
    }
}
impl<T> Sender<T> {
    pub fn send(&self, value: T) -> Result<(), mpsc::SendError<T>> {
        let result = self.send.as_ref().expect("live sender").send(value);
        (self.wake)();
        result
    }
}
impl<T> Drop for Sender<T> {
    fn drop(&mut self) {
        drop(self.send.take());
        (self.wake)();
    }
}
pub fn channel<T>(wake: Arc<dyn Fn() + Send + Sync>) -> (Sender<T>, mpsc::Receiver<T>) {
    let (send, receive) = mpsc::channel();
    (
        Sender {
            send: Some(send),
            wake,
        },
        receive,
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn publication_and_last_disconnect_precede_waking() {
        let (observed, notices) = mpsc::channel();
        let mailbox = Arc::new(std::sync::Mutex::new(None::<mpsc::Receiver<u8>>));
        let at_wake = mailbox.clone();
        let (sender, receiver) = channel(Arc::new(move || {
            let state = at_wake
                .lock()
                .unwrap()
                .as_ref()
                .expect("installed receiver")
                .try_recv();
            let _ = observed.send(state);
        }));
        *mailbox.lock().unwrap() = Some(receiver);
        sender.send(7).unwrap();
        assert_eq!(notices.try_recv().unwrap(), Ok(7));
        let clone = sender.clone();
        drop(sender);
        assert_eq!(notices.try_recv().unwrap(), Err(mpsc::TryRecvError::Empty));
        drop(clone);
        assert_eq!(
            notices.try_recv().unwrap(),
            Err(mpsc::TryRecvError::Disconnected)
        );
    }
}

//! Private, capacity-one mailboxes for filesystem readers. Dropping a reader
//! disconnects it; it never joins a thread that may be waiting on a dead mount.
use std::sync::mpsc::{self, Receiver, SyncSender};

pub struct BoundedReader<Q, T> {
    requests: SyncSender<Q>,
    answers: Receiver<T>,
}
impl<Q: Send + 'static, T: Send + 'static> BoundedReader<Q, T> {
    pub fn start(name: &str, mut read: impl FnMut(Q) -> T + Send + 'static) -> Option<Self> {
        let (reader, requests, answers) = Self::mailboxes();
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                while let Ok(request) = requests.recv() {
                    if answers.send(read(request)).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(reader)
    }
    pub fn request(&self, request: Q) -> bool {
        self.requests.try_send(request).is_ok()
    }
    pub fn answer(&self) -> Option<T> {
        self.answers.try_recv().ok()
    }
    pub fn mailboxes() -> (Self, Receiver<Q>, SyncSender<T>) {
        let (send_requests, requests) = mpsc::sync_channel(1);
        let (answers, receive_answers) = mpsc::sync_channel(1);
        (
            Self {
                requests: send_requests,
                answers: receive_answers,
            },
            requests,
            answers,
        )
    }
}

//! One owned Settings worker; the model remains the UI's sole owner.
use super::{
    model::{Action, Job, PageModel},
    service::{Failure, Inventory, Request},
};
use seeddesk_app_storage::owned_work::{Completion, OwnedWorkSlot, WorkerReply};
use std::sync::{mpsc, Arc};

type Relay = Arc<
    dyn Fn(&[u8]) -> Result<Vec<u8>, seeddesk_app_services::desktop_service::NoAnswer>
        + Send
        + Sync,
>;
#[derive(Default)]
pub struct Worker {
    pub model: PageModel,
    slot: OwnedWorkSlot<Result<Inventory, Failure>>,
    job: Option<Job>,
    relay: Option<Relay>,
}
impl Worker {
    pub fn dispatch(&mut self, action: Action) {
        if let Some(job) = self.model.action(action) {
            self.start(job);
        }
    }
    fn start(&mut self, job: Job) {
        let relay = self.relay.clone();
        let request = job.request.clone();
        let result = self.slot.start_foreground(|| start(request, relay));
        assert!(result.is_ok(), "model and owned worker admission agree");
        self.job = Some(job);
    }
    pub fn poll(&mut self) -> bool {
        let Some(received) = self.slot.try_receive() else {
            return false;
        };
        let result = match received.reply {
            WorkerReply::Answer(result) => result,
            WorkerReply::Disconnected => Err(Failure::Unreachable),
        };
        let completion = if result.is_ok() {
            Completion::Succeeded
        } else {
            Completion::Failed
        };
        self.slot
            .accept(&received.token, completion)
            .expect("owned tablet result");
        let job = self.job.take().expect("admitted job");
        if let Some(next) = self.model.complete(job.identity, result) {
            self.start(next);
        }
        true
    }
    /// Wait, on the form's own thread and never a window's, until no request
    /// is pending, taking each answer as it comes. A save on the way out
    /// answers only once its writes are done.
    pub fn finish_pending(&mut self) {
        while self.model.busy() {
            if !self.poll() {
                self.slot.wait_for_reply(std::time::Duration::from_secs(60));
            }
        }
    }
    /// Change a tablet that need not be the one shown, as saving its drafts
    /// does. Answers whether the change was started.
    pub fn save_draft(&mut self, device: u64, changes: Vec<super::model::Change>) -> bool {
        let Some(job) = self.model.save_draft(device, changes) else {
            return false;
        };
        self.start(job);
        true
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_relay(
        relay: impl Fn(&[u8]) -> Result<Vec<u8>, seeddesk_app_services::desktop_service::NoAnswer>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self {
            relay: Some(Arc::new(relay)),
            ..Self::default()
        }
    }
}
fn start(request: Request, relay: Option<Relay>) -> mpsc::Receiver<Result<Inventory, Failure>> {
    let (send, receive) = mpsc::sync_channel(1);
    #[cfg(feature = "test-support")]
    let controlled = relay.is_some();
    let run = move || {
        let answer = match relay {
            Some(relay) => request.call(|body| relay(body)),
            None => request.run(),
        };
        let _ = send.send(answer);
        seeddesk_settings_ui::wake::ring();
    };
    #[cfg(feature = "test-support")]
    if controlled {
        run();
        return receive;
    }
    #[cfg(not(test))]
    std::thread::spawn(run);
    #[cfg(test)]
    run();
    receive
}
#[cfg(test)]
mod tests {
    use super::super::service::{Reply, VERSION};
    use super::*;
    #[test]
    fn worker_accepts_owned_reply_and_query_does_not_write_settings() {
        let mut worker = Worker::with_relay(|body| {
            assert_eq!(
                serde_json::from_slice::<Request>(body).unwrap(),
                Request::query()
            );
            Ok(serde_json::to_vec(&Reply::Devices {
                version: VERSION,
                inventory: Inventory {
                    serial: 8,
                    ..Inventory::default()
                },
            })
            .unwrap())
        });
        worker.dispatch(Action::Refresh);
        assert!(worker.model.busy());
        assert!(worker.poll());
        assert_eq!(worker.model.inventory.serial, 8);
        assert!(!worker.model.busy());
        assert!(!worker.poll());
    }
}

//! The tablet page's requests. `FormPage` runs the whole model on an actor
//! thread of its own, so each request is made and answered right there: the
//! view published after a press already shows what the desktop answered.
use super::{
    model::{Action, Change, Job, PageModel},
    service::{Failure, Inventory, Request},
};

type Relay = Box<
    dyn Fn(&[u8]) -> Result<Vec<u8>, seeddesk_app_services::desktop_service::NoAnswer>
        + Send
        + Sync,
>;
#[derive(Default)]
pub struct Worker {
    pub model: PageModel,
    relay: Option<Relay>,
}
impl Worker {
    pub fn dispatch(&mut self, action: Action) {
        let job = self.model.action(action);
        self.run(job);
    }
    /// Change a tablet that need not be the one shown, as saving its drafts
    /// does. Answers whether the desktop was asked.
    pub fn save_draft(&mut self, device: u64, changes: Vec<Change>) -> bool {
        let job = self.model.save_draft(device, changes);
        let asked = job.is_some();
        self.run(job);
        asked
    }
    /// Make a request and whatever its answer calls for: an unanswered
    /// change is followed by a read of what is in use.
    fn run(&mut self, mut next: Option<Job>) {
        while let Some(job) = next {
            let answer = self.ask(&job.request);
            next = self.model.complete(job.identity, answer);
        }
    }
    fn ask(&self, request: &Request) -> Result<Inventory, Failure> {
        match &self.relay {
            Some(relay) => request.call(relay),
            None => request.run(),
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn with_relay(
        relay: impl Fn(&[u8]) -> Result<Vec<u8>, seeddesk_app_services::desktop_service::NoAnswer>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self {
            relay: Some(Box::new(relay)),
            ..Self::default()
        }
    }
}
#[cfg(test)]
mod tests {
    use super::super::service::{Reply, VERSION};
    use super::*;
    use std::sync::{Arc, Mutex};
    #[test]
    fn a_request_is_answered_on_the_calling_thread_before_dispatch_returns() {
        let caller = std::thread::current().id();
        let mut worker = Worker::with_relay(move |body| {
            assert_eq!(
                std::thread::current().id(),
                caller,
                "the form's actor already keeps the window free"
            );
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
        assert_eq!(worker.model.inventory.serial, 8);
        assert!(!worker.model.busy());
    }
    #[test]
    fn an_unanswered_change_is_read_back_once_and_never_resent() {
        use super::super::model::{Change, Target};
        use super::super::service::{Device, Settings};
        use seeddesk_app_services::desktop_service::NoAnswer;
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = asked.clone();
        let mut worker = Worker::with_relay(move |body| {
            seen.lock()
                .unwrap()
                .push(serde_json::from_slice::<Request>(body).unwrap());
            Err(NoAnswer::StillWorking("busy".into()))
        });
        worker.model.inventory = Inventory {
            serial: 3,
            devices: vec![Device {
                device: 7,
                name: "Tablet".into(),
                size_mm: None,
                association: "serial".into(),
                defaults: Settings::default(),
                current: Settings::default(),
                configured: Settings::default(),
                problem: None,
                problem_code: None,
            }],
            ..Inventory::default()
        };
        worker.model.selected = Some(7);
        worker.dispatch(Action::Change {
            target: Target {
                serial: 3,
                device: 7,
            },
            change: Change::Reset,
        });
        assert_eq!(
            *asked.lock().unwrap(),
            [Request::reset(3, 7), Request::query()]
        );
        assert_eq!(
            worker.model.notice,
            Some(super::super::model::Notice::Unconfirmed)
        );
        assert!(!worker.model.busy());
    }
}

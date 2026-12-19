//! Keeps an admitted enterprise save alive until NetworkManager settles it, even if the form or
//! window closes.
//! A retained waiter forwards the order and blocks until the network thread releases it; that
//! thread's single client and agent run the whole attempt.

use std::sync::mpsc::{Receiver, Sender};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, PoisonError,
};
use std::time::Instant;

use seeddesk_app_services::owned_work::{OwnedWorkLane, RunWorkers};

use super::client::Command;
use super::enterprise_client::SavedEdit;
use super::host::Order;
use crate::service_locale::DeferredText;

#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Connected,
    Failed(DeferredText),
    /// The form was cancelled. A profile already stored stays stored.
    Cancelled,
    /// What NetworkManager did is not known: it stopped answering, or the
    /// network thread ended. Nothing is ever asked again on its behalf.
    Uncertain(DeferredText),
}

#[derive(Default)]
struct State {
    receipt: Option<SavedEdit>,
    outcome: Option<Outcome>,
}

pub struct Operation {
    pub token: u64,
    /// The service incarnation the form was opened in; no other may be asked.
    pub owner: String,
    pub ssid: Vec<u8>,
    cancelled: AtomicBool,
    state: Mutex<State>,
}

impl std::fmt::Debug for Operation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Operation")
            .field("token", &self.token)
            .field("settled", &self.settled())
            .finish_non_exhaustive()
    }
}

impl Operation {
    #[must_use]
    pub fn new(token: u64, owner: String, ssid: Vec<u8>) -> Arc<Self> {
        Arc::new(Self {
            token,
            owner,
            ssid,
            cancelled: AtomicBool::new(false),
            state: Mutex::default(),
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The form no longer wants the connection: nothing is started for it, and
    /// an attempt already started is stopped. A stored profile is not undone.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    #[must_use]
    pub fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub fn record(&self, saved: SavedEdit) {
        self.state().receipt = Some(saved);
    }

    #[must_use]
    pub fn receipt(&self) -> Option<SavedEdit> {
        self.state().receipt.clone()
    }

    /// Settle the operation, answering whether this was its outcome: the
    /// first outcome stands.
    pub fn settle(&self, outcome: Outcome) -> bool {
        let mut state = self.state();
        if state.outcome.is_some() {
            return false;
        }
        state.outcome = Some(outcome);
        true
    }

    #[must_use]
    pub fn outcome(&self) -> Option<Outcome> {
        self.state().outcome.clone()
    }

    #[must_use]
    pub fn settled(&self) -> bool {
        self.state().outcome.is_some()
    }
}

/// An operation as an order carries it to the network thread, with the hold
/// the waiter sleeps on.
#[derive(Clone)]
pub struct Envelope {
    pub operation: Arc<Operation>,
    held: Option<Sender<()>>,
}

impl Envelope {
    #[must_use]
    pub fn new(operation: Arc<Operation>) -> Self {
        Self {
            operation,
            held: None,
        }
    }
}

impl PartialEq for Envelope {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.operation, &other.operation)
    }
}

impl std::fmt::Debug for Envelope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.operation.fmt(f)
    }
}

/// The network thread's hold on one operation while it is unsettled. Letting
/// go of it without an outcome, as when the thread loses its manager or ends,
/// settles it as uncertain; either way the waiter wakes.
pub struct Custody {
    pub operation: Arc<Operation>,
    pub device: String,
    pub active: Option<String>,
    /// When an attempt that has not connected is stopped.
    pub deadline: Option<Instant>,
    _held: Option<Sender<()>>,
}

impl Custody {
    #[must_use]
    pub fn new(envelope: &Envelope, device: String) -> Self {
        Self {
            operation: Arc::clone(&envelope.operation),
            device,
            active: None,
            deadline: None,
            _held: envelope.held.clone(),
        }
    }
}

impl Drop for Custody {
    fn drop(&mut self) {
        self.operation.settle(Outcome::Uncertain(interrupted()));
    }
}

fn interrupted() -> DeferredText {
    super::enterprise_client::enterprise_refusal(&seeddesk_app_services::dbus::Error::Transport(
        String::new(),
    ))
}

/// Start the single-slot run waiter for an admitted save; returns false without sending if another
/// save is active.
/// Keeps the order sender alive until every hold drops so the network thread keeps its client even
/// if the window closes.
pub fn admit(
    lane: &mut OwnedWorkLane<()>,
    workers: &RunWorkers,
    orders: Sender<Order>,
    mut order: Order,
) -> bool {
    let Command::Enterprise {
        custody: Some(envelope),
        ..
    } = &mut order.command
    else {
        return false;
    };
    let operation = Arc::clone(&envelope.operation);
    let (held, released): (Sender<()>, Receiver<()>) = std::sync::mpsc::channel();
    envelope.held = Some(held);
    lane.start_owned(false, workers, move || {
        if orders.send(order).is_err() {
            // Nothing reached NetworkManager.
            operation.settle(Outcome::Failed(crate::service_locale::deferred(
                "NetworkManager is unavailable. Retry when the service is running.",
                &[],
            )));
        }
        // Every hold has been let go when this answers.
        let _ = released.recv();
        operation.settle(Outcome::Uncertain(interrupted()));
        drop(orders);
    })
}

#[cfg(test)]
mod tests {
    use super::{Custody, Envelope, Operation, Outcome};
    use crate::enterprise_client::SavedEdit;
    use seeddesk_app_services::dbus::Value;

    #[test]
    fn the_first_outcome_stands_and_the_latest_receipt_is_kept() {
        let operation = Operation::new(3, ":1.4".into(), b"Campus".to_vec());
        assert!(!operation.settled());
        operation.record(SavedEdit {
            path: "/saved/1".into(),
            version: 0,
            settings: Value::empty_options(),
        });
        operation.record(SavedEdit {
            path: "/saved/1".into(),
            version: 7,
            settings: Value::empty_options(),
        });
        assert_eq!(operation.receipt().unwrap().version, 7);
        assert!(operation.settle(Outcome::Connected));
        assert!(!operation.settle(Outcome::Cancelled));
        assert_eq!(operation.outcome(), Some(Outcome::Connected));
        operation.cancel();
        assert!(operation.cancelled());
    }

    #[test]
    fn letting_go_of_an_unsettled_operation_says_its_outcome_is_unknown() {
        let operation = Operation::new(1, ":1.4".into(), Vec::new());
        let (held, released) = std::sync::mpsc::channel::<()>();
        let mut envelope = Envelope::new(operation.clone());
        envelope.held = Some(held);
        let custody = Custody::new(&envelope, "/device".into());
        drop(envelope);
        assert!(released
            .try_recv()
            .is_err_and(|e| e == std::sync::mpsc::TryRecvError::Empty));
        drop(custody);
        assert!(matches!(operation.outcome(), Some(Outcome::Uncertain(_))));
        assert_eq!(
            released.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected),
            "the waiter wakes"
        );
        let settled = Operation::new(2, ":1.4".into(), Vec::new());
        settled.settle(Outcome::Cancelled);
        drop(Custody::new(
            &Envelope::new(settled.clone()),
            "/device".into(),
        ));
        assert_eq!(settled.outcome(), Some(Outcome::Cancelled));
    }

    #[test]
    fn the_waiter_sends_the_order_itself_and_ends_once_the_save_is_let_go() {
        use crate::client::Command;
        use crate::host::Order;
        use seeddesk_app_services::owned_work::{OwnedWorkLane, RunWorkers, WorkerReply};
        let workers = RunWorkers::default();
        let mut lane = OwnedWorkLane::default();
        let operation = Operation::new(1, ":1.4".into(), b"Campus".to_vec());
        let order = Order {
            sequence: 4,
            command: Command::Enterprise {
                token: 1,
                device: "/device/1".into(),
                access_point: "/ap/1".into(),
                name: "Campus".into(),
                ssid: b"Campus".to_vec(),
                config: Box::default(),
                secret: Default::default(),
                saved: None,
                custody: Some(Envelope::new(operation.clone())),
            },
        };
        let (orders, received) = std::sync::mpsc::channel();
        assert!(super::admit(&mut lane, &workers, orders, order.clone()));
        let (more, _) = std::sync::mpsc::channel();
        assert!(
            !super::admit(&mut lane, &workers, more, order),
            "one save is kept at a time"
        );
        let sent = received.recv().expect("the waiter sends the order");
        let Command::Enterprise {
            custody: Some(envelope),
            device,
            ..
        } = &sent.command
        else {
            panic!("the enterprise order");
        };
        let custody = Custody::new(envelope, device.clone());
        drop(sent);
        assert!(operation.settle(Outcome::Connected));
        drop(custody);
        workers.clone().finish();
        assert!(matches!(
            lane.work.try_receive().map(|received| received.reply),
            Some(WorkerReply::Answer(()))
        ));
        assert_eq!(operation.outcome(), Some(Outcome::Connected));
    }
}

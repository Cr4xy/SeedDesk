use crate::events::mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError};
use std::{
    sync::{Condvar, Mutex, OnceLock},
    time::{Duration, Instant},
};

/// Per-chat cap prevents one chat from exhausting MAX_QUEUED_AGENT_EVENT_BYTES; blocked readers
/// exert kernel pipe backpressure.
pub const MAX_QUEUED_AGENT_EVENTS: usize = 8;
pub const MAX_QUEUED_AGENT_EVENT_BYTES: usize = 128 * 1024 * 1024;
// Backpressure for the stdin writer, not a limit on a message or durable outbox.
pub const MAX_QUEUED_AGENT_WRITES: usize = 64;
pub const MAX_AGENT_EVENTS_PER_LOOP: usize = 128;
pub const MAX_AGENT_POLL_TIME: Duration = Duration::from_millis(4);
pub enum AgentEvent {
    Message {
        bytes: Vec<u8>,
        observed_at: Instant,
    },
    TransportProblem {
        detail: String,
        turn_epoch: u64,
        observed_at: Instant,
    },
    /// Emitted only after stdin flush; this (not writer-queue admission) spends the durable outbox.
    InputWritten {
        delivery_id: u64,
    },
    Failed(String),
    /// The stdout reader has delivered every complete frame, including when
    /// a read error or a partial last frame ended it. Writer failures do not
    /// establish this boundary.
    Ended,
}

impl AgentEvent {
    fn retained_bytes(&self) -> usize {
        match self {
            Self::Message { bytes, .. } => bytes.len(),
            Self::TransportProblem { detail, .. } | Self::Failed(detail) => detail.len(),
            Self::InputWritten { .. } | Self::Ended => 1,
        }
    }
}

/// Production keeps the same condition variable; scripts exercise its wait and
/// notification boundary without depending on another thread being scheduled.
#[derive(Default)]
struct AgentCapacityCondition {
    condition: Condvar,
    #[cfg(any(test, feature = "test-support"))]
    script: Mutex<Option<AgentCapacityScript>>,
}

#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
struct AgentCapacityScript {
    steps: std::collections::VecDeque<AgentCapacityStep>,
    events: Vec<(bool, usize)>, // true: wait entered; false: notification
}

#[cfg(any(test, feature = "test-support"))]
pub struct AgentCapacityStep {
    pub notification: bool,
    pub action: Box<dyn FnOnce() + Send>,
}

impl AgentCapacityCondition {
    #[inline]
    fn wait_for_capacity<'a>(
        &self,
        capacity: &'a Mutex<usize>,
        used: std::sync::MutexGuard<'a, usize>,
    ) -> std::sync::LockResult<std::sync::MutexGuard<'a, usize>> {
        #[cfg(any(test, feature = "test-support"))]
        {
            let step = {
                let mut script = self.script.lock().unwrap();
                script.as_mut().map(|script| {
                    script.events.push((true, *used));
                    let notifications = script.events.iter().filter(|(wait, _)| !wait).count();
                    (
                        script.steps.pop_front().expect("unexpected capacity wait"),
                        notifications,
                    )
                })
            };
            if let Some((step, before)) = step {
                drop(used);
                (step.action)();
                let script = self.script.lock().unwrap();
                let after = script
                    .as_ref()
                    .unwrap()
                    .events
                    .iter()
                    .filter(|(wait, _)| !wait)
                    .count();
                assert_eq!(
                    after - before,
                    usize::from(step.notification),
                    "the release must notify the entered waiter"
                );
                drop(script);
                return capacity.lock();
            }
        }
        let _ = capacity;
        self.condition.wait(used)
    }

    #[inline]
    fn notify_all(&self, _used: usize) {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(script) = self.script.lock().unwrap().as_mut() {
            script.events.push((false, _used));
        }
        self.condition.notify_all();
    }
}

pub struct AgentEventCapacity {
    used: Mutex<usize>,
    available: AgentCapacityCondition,
    limit: usize,
}

impl AgentEventCapacity {
    pub fn new(limit: usize) -> Self {
        Self {
            used: Mutex::new(0),
            available: AgentCapacityCondition::default(),
            limit,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn script_waits(&self, steps: Vec<AgentCapacityStep>) {
        *self.available.script.lock().unwrap() = Some(AgentCapacityScript {
            steps: steps.into(),
            events: Vec::new(),
        });
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn scripted_events(&self) -> Vec<(bool, usize)> {
        let script = self.available.script.lock().unwrap();
        let script = script.as_ref().unwrap();
        assert!(script.steps.is_empty(), "every scripted wait must run");
        script.events.clone()
    }

    pub fn reserve(&'static self, bytes: usize) -> Option<AgentEventReservation> {
        if bytes > self.limit {
            return None;
        }
        let mut used = self
            .used
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while used.saturating_add(bytes) > self.limit {
            used = self
                .available
                .wait_for_capacity(&self.used, used)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        *used += bytes;
        Some(AgentEventReservation {
            capacity: self,
            bytes,
        })
    }

    pub fn try_reserve(&'static self, bytes: usize) -> Option<AgentEventReservation> {
        let mut used = self
            .used
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if used.saturating_add(bytes) > self.limit {
            return None;
        }
        *used += bytes;
        Some(AgentEventReservation {
            capacity: self,
            bytes,
        })
    }
}

impl Default for AgentEventCapacity {
    fn default() -> Self {
        Self::new(MAX_QUEUED_AGENT_EVENT_BYTES)
    }
}

pub struct AgentEventReservation {
    capacity: &'static AgentEventCapacity,
    bytes: usize,
}

impl AgentEventReservation {
    fn shrink_to(&mut self, bytes: usize) {
        debug_assert!(bytes <= self.bytes);
        let released = self.bytes.saturating_sub(bytes);
        if released == 0 {
            return;
        }
        let mut used = self
            .capacity
            .used
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *used = used.saturating_sub(released);
        self.bytes = bytes;
        self.capacity.available.notify_all(*used);
    }
}

impl Drop for AgentEventReservation {
    fn drop(&mut self) {
        let mut used = self
            .capacity
            .used
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *used = used.saturating_sub(self.bytes);
        self.capacity.available.notify_all(*used);
    }
}

pub fn agent_event_capacity() -> &'static AgentEventCapacity {
    static CAPACITY: OnceLock<AgentEventCapacity> = OnceLock::new();
    CAPACITY.get_or_init(AgentEventCapacity::default)
}

pub struct QueuedAgentEvent {
    pub event: AgentEvent,
    _reservation: AgentEventReservation,
}

impl QueuedAgentEvent {
    fn into_event(self) -> AgentEvent {
        self.event
    }

    #[cfg(test)]
    pub(crate) fn for_test(event: AgentEvent) -> std::sync::Arc<Self> {
        let reservation = agent_event_capacity()
            .reserve(event.retained_bytes())
            .expect("reserve test agent event capacity");
        std::sync::Arc::new(Self {
            event,
            _reservation: reservation,
        })
    }
}

#[derive(Clone)]
pub struct AgentEventSender {
    sender: SyncSender<QueuedAgentEvent>,
}

impl AgentEventSender {
    pub(in crate::agents) fn send_reserved(
        &self,
        event: AgentEvent,
        mut reservation: AgentEventReservation,
    ) -> std::result::Result<(), mpsc::SendError<AgentEvent>> {
        reservation.shrink_to(event.retained_bytes());
        self.sender
            .send(QueuedAgentEvent {
                event,
                _reservation: reservation,
            })
            .map_err(|error| mpsc::SendError(error.0.into_event()))
    }

    pub(in crate::agents) fn send(
        &self,
        event: AgentEvent,
    ) -> std::result::Result<(), mpsc::SendError<AgentEvent>> {
        let Some(reservation) = agent_event_capacity().reserve(event.retained_bytes()) else {
            return Err(mpsc::SendError(event));
        };
        self.sender
            .send(QueuedAgentEvent {
                event,
                _reservation: reservation,
            })
            .map_err(|error| mpsc::SendError(error.0.into_event()))
    }

    pub(in crate::agents) fn try_send(
        &self,
        event: AgentEvent,
    ) -> std::result::Result<(), TrySendError<AgentEvent>> {
        let Some(reservation) = agent_event_capacity().try_reserve(event.retained_bytes()) else {
            return Err(TrySendError::Full(event));
        };
        self.sender
            .try_send(QueuedAgentEvent {
                event,
                _reservation: reservation,
            })
            .map_err(|error| match error {
                TrySendError::Full(event) => TrySendError::Full(event.into_event()),
                TrySendError::Disconnected(event) => TrySendError::Disconnected(event.into_event()),
            })
    }
}

pub struct AgentEventReceiver {
    receiver: Receiver<QueuedAgentEvent>,
}

impl AgentEventReceiver {
    /// A work budget may expire before even the first receive. Keep already
    /// published output scheduled when its original wake has been consumed.
    pub fn continue_if_ready(&self) {
        if self.receiver.is_ready() {
            crate::events::notify();
        }
    }

    pub fn try_recv_queued(&self) -> std::result::Result<QueuedAgentEvent, TryRecvError> {
        self.receiver.try_recv()
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn try_recv(&self) -> std::result::Result<AgentEvent, TryRecvError> {
        self.receiver.try_recv().map(QueuedAgentEvent::into_event)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> std::result::Result<AgentEvent, mpsc::RecvTimeoutError> {
        self.receiver
            .recv_timeout(timeout)
            .map(QueuedAgentEvent::into_event)
    }
}

pub fn agent_event_channel() -> (AgentEventSender, AgentEventReceiver) {
    let (sender, receiver) = mpsc::sync_channel(MAX_QUEUED_AGENT_EVENTS);
    (AgentEventSender { sender }, AgentEventReceiver { receiver })
}

/// Per-UI-turn budget: event count caps cheap flood streams while deadline caps expensive
/// deltas/markdown work; checking both before recv leaves excess events safely in the bounded
/// channel.
#[derive(Clone, Debug)]
pub struct AgentPollBudget {
    pub remaining: usize,
    pub deadline: Instant,
}

impl AgentPollBudget {
    pub fn for_ui_turn() -> Self {
        Self {
            remaining: MAX_AGENT_EVENTS_PER_LOOP,
            // The UI turn's time slice is the window's own budget: behaviour time.
            deadline: seeddesk_core::clock::behaviour() + MAX_AGENT_POLL_TIME,
        }
    }

    pub fn has_room(&self) -> bool {
        self.remaining > 0 && seeddesk_core::clock::behaviour() < self.deadline
    }

    pub fn consume(&mut self) {
        self.remaining = self.remaining.saturating_sub(1);
    }
}

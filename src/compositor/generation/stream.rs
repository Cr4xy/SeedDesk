//! The one ordered stream of work the broker hands the desktop generation.
//!
//! Every key, event, reconciliation and wake-up the generation is asked about
//! joins one queue, and at most one of them is outstanding at a time. The
//! broker's loop never waits for an answer: it sends the next request when the
//! previous one has been answered, reads each answer as it arrives, and goes on
//! serving clients, presenting their frames, enforcing protection and taking
//! the permanent reload and VT keys meanwhile. `docs/agents/reference/HOT_RELOAD.md` ("The
//! asynchronous exchange") states the rules this module keeps.

use super::runtime_events::{
    LocalShellInput, ResponseActivationContext, ResponseActivationEvidence,
};
use super::*;
use crate::desktop_protocol::{PersistentWriteId, MAX_THEME_SYNTH_VOICES};

/// Overall cap above all per-client budgets and `MAX_DESKTOP_SERVICE_REQUESTS`;
/// `QueuedEvent::coalesces_with` items, window-state requests (1 per window/axis), and bounded keys
/// stay well inside it.
/// Only broker news or a stalled generation fills it, which is abandoned just like a missed
/// deadline.
pub(super) const MAX_QUEUED_DESKTOP_WORK: usize = 4096;

#[derive(Clone, Copy, Debug)]
struct ChargeBudget {
    per_program: usize,
    total: usize,
}

/// Per-connection cap (at most 1 queued request per window and axis); reached only by flooding
/// dozens of windows faster than the desktop answers.
/// Exceeding it disconnects the client so its backlog is not charged to the generation other
/// programs depend on.
pub(super) const MAX_QUEUED_WINDOW_STATE_REQUESTS_PER_PROGRAM: usize = 128;

/// How many window-state requests all programs together may have waiting.
/// Reached only by several connections each staying under their own budget;
/// the one holding the most is then disconnected.
pub(super) const MAX_QUEUED_WINDOW_STATE_REQUESTS: usize = 1024;

const WINDOW_STATE_BUDGET: ChargeBudget = ChargeBudget {
    per_program: MAX_QUEUED_WINDOW_STATE_REQUESTS_PER_PROGRAM,
    total: MAX_QUEUED_WINDOW_STATE_REQUESTS,
};

/// Per-connection cap on client-triggered events (windows, moves/frames, activations, picks, text
/// input): ordinary clients emit a handful per turn and loaded-host stress tests a few dozen.
/// Leaves multi-fold headroom so only unbounded floods reach it and disconnect.
pub(super) const MAX_QUEUED_CLIENT_EVENTS_PER_PROGRAM: usize = 384;

/// How many such events all programs together may have waiting. Reached
/// only by several connections each staying under their own budget; the one
/// holding the most is then disconnected.
pub(super) const MAX_QUEUED_CLIENT_EVENTS: usize = 1536;

const CLIENT_EVENT_BUDGET: ChargeBudget = ChargeBudget {
    per_program: MAX_QUEUED_CLIENT_EVENTS_PER_PROGRAM,
    total: MAX_QUEUED_CLIENT_EVENTS,
};

// Reserve 1/4 of the queue for broker news so client/key floods cannot hit the queue limit.
const _: () = assert!(
    MAX_QUEUED_WINDOW_STATE_REQUESTS + MAX_QUEUED_CLIENT_EVENTS + MAX_QUEUED_KEYS
        <= MAX_QUEUED_DESKTOP_WORK * 3 / 4
);

/// Cap on queued key transitions: floods drop new presses together with their releases rather than
/// abandoning the generation.
/// A release whose press was queued is always queued so no key is left stuck held.
pub(super) const MAX_QUEUED_KEYS: usize = 512;

/// Max wait for an in-flight answer during handover or private-state export; healthy generations
/// answer in milliseconds.
/// Exceeding this treats the generation as stopped so a reload against a hung desktop proceeds
/// without it.
pub(super) const IN_FLIGHT_HANDOVER_WAIT: Duration = Duration::from_secs(1);

pub(super) enum DesktopWork {
    /// Refresh accepted service policy without blocking ordinary broker work.
    RuntimeExports,
    /// An event, and the saved-preferences receipt it acknowledges.
    Event(Box<QueuedEvent>),
    /// The broker's canonical desktop changed under the generation. The
    /// state itself is the request; the follow-up that synchronous
    /// reconciliation always ran comes after its answer is adopted.
    Reconcile,
    /// The wake-up the generation asked for, measured when it is sent.
    Wake,
    /// Background-worker doorbell: sends `DesktopEvent::StateChanged` so the generation inspects
    /// finished work without entering the timed wake path or advancing `desktop_wake_clock`.
    Doorbell,
    /// Timed wake-up coalesced with a doorbell: sends the timed wake if `desktop_wake_clock` is
    /// still armed, falling back to `DesktopEvent::StateChanged` if an earlier answer ended the
    /// wake run first.
    WakeOrDoorbell,
    /// Coalesced pointer motion, with the input receipts it settles. The
    /// position is read when the request is sent.
    Motion { receipts: Vec<(u64, u64)> },
    /// One physical key transition, routed in order behind everything the
    /// generation was asked before it.
    Key(QueuedKey),
    /// A generation source action, admitted before any XKB mutation.
    VirtualInput {
        action: crate::desktop_protocol::InputRoutingAction,
        target: Option<crate::desktop_protocol::KeyInputLease>,
        epoch: u64,
    },
    /// A program's request about one window's state, sent as
    /// [`DesktopEvent::WindowStateRequested`]. At most one waits unsent for
    /// each window and axis: a later request replaces it.
    WindowState(PendingWindowStateRequest),
}

impl DesktopWork {
    /// Exclude idle clock ticks, wakes, and doorbells so an untouched desktop doesn't pay a round
    /// trip every second.
    fn may_start_motion(&self) -> bool {
        match self {
            Self::Wake | Self::WakeOrDoorbell | Self::Doorbell | Self::RuntimeExports => false,
            Self::Event(queued) => !matches!(
                queued.event,
                DesktopEvent::Clock { .. }
                    | DesktopEvent::Frames { .. }
                    | DesktopEvent::ThemeSynthVoices { .. }
            ),
            Self::Reconcile
            | Self::Motion { .. }
            | Self::Key(_)
            | Self::VirtualInput { .. }
            | Self::WindowState(_) => true,
        }
    }

    fn sounds_a_world(&self) -> bool {
        matches!(
            self,
            Self::Event(queued) if matches!(queued.event, DesktopEvent::ThemeSynthVoices { .. })
        )
    }

    fn coalesces_with(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Event(waiting), Self::Event(arriving)) => arriving.coalesces_with(waiting),
            _ => matches!(
                (self, other),
                (Self::Reconcile, Self::Reconcile)
                    | (Self::RuntimeExports, Self::RuntimeExports)
                    | (
                        Self::Wake | Self::Doorbell | Self::WakeOrDoorbell,
                        Self::Wake | Self::Doorbell | Self::WakeOrDoorbell,
                    )
                    | (Self::Motion { .. }, Self::Motion { .. })
            ),
        }
    }
}

pub(super) struct QueuedEvent {
    pub(super) event: DesktopEvent,
    /// The connection whose request produced the event, charged for it while
    /// it waits; `None` for the broker's own news.
    pub(super) requester: Option<ClientId>,
    pub(super) receipt: Option<DesktopStoreResult>,
    pub(super) activation: ResponseActivationContext,
}

impl QueuedEvent {
    /// A notice that says only "look at the desktop again": the request
    /// reads the desktop when it is sent, so one copy still waiting says
    /// everything an identical second one would.
    fn coalesces_with(&self, waiting: &Self) -> bool {
        if matches!(
            (&self.event, &waiting.event),
            (
                DesktopEvent::ThemeSynthVoices { .. },
                DesktopEvent::ThemeSynthVoices { .. }
            )
        ) {
            return true;
        }
        matches!(
            self.event,
            DesktopEvent::StateChanged
                | DesktopEvent::IdleInhibitorsChanged
                | DesktopEvent::PointerCursorChanged
                | DesktopEvent::TargetGeometryChanged
                | DesktopEvent::ClipboardHistoryChanged
                | DesktopEvent::ClipboardHistoryFailed { .. }
        ) && self.requester.is_none()
            && waiting.requester.is_none()
            && self.receipt.is_none()
            && waiting.receipt.is_none()
            && self.event == waiting.event
    }
}

pub(super) struct QueuedKey {
    pub(super) physical_modifiers: Option<ShortcutModifiers>,
    pub(super) delivery: Option<wayland_keyboard_delivery::DeliveryRoute>,
    pub(super) remote: Option<u64>,
    pub(super) keycode: Keycode,
    pub(super) state: KeyState,
    pub(super) time: u32,
    /// The press's number among physical presses, zero for a release and
    /// for a key no device pressed.
    pub(super) press_sequence: u64,
    /// Permanent action already executed on arrival; do not execute again when dequeued.
    pub(super) early: Option<KeyboardAction>,
    /// Captured from physical modifiers at arrival, never synthetic XKB holds.
    pub(super) permanent: Option<KeyboardAction>,
    /// The keyboard epoch the key arrived in. A key from before a session
    /// protection boundary is dropped rather than delivered after it.
    pub(super) epoch: u64,
}

struct QueuedWork {
    work: DesktopWork,
    /// The physical input this work was admitted for, whose receipt it
    /// settles.
    input: Option<u64>,
    activation: Option<ResponseActivationEvidence>,
    queued: Instant,
    /// When it arrived, on the clock the desktop's motion runs on: the
    /// moment the desktop is brought up to before it is asked
    /// ([`Runtime::catch_up_desktop_wake`]).
    arrived: Instant,
}

#[derive(Debug, PartialEq, Eq)]
enum ChargedAdmission<R> {
    Admit,
    /// Disconnect this requester, which may or may not be the one arriving.
    Disconnect(R),
}

/// Disconnects `arriving` if at its own budget, or the heaviest holder (counting `arriving` against
/// its requester, tie-breaking by first queued) if total budget is hit.
/// Common path scans each waiting requester once without allocating.
fn charged_admission<'a, R>(
    queued: impl Iterator<Item = &'a R> + Clone,
    arriving: &'a R,
    budget: ChargeBudget,
) -> ChargedAdmission<R>
where
    R: Eq + std::hash::Hash + Clone + 'a,
{
    let (own, total) = queued.clone().fold((0, 0), |(own, total), requester| {
        (own + usize::from(requester == arriving), total + 1)
    });
    if own >= budget.per_program {
        return ChargedAdmission::Disconnect(arriving.clone());
    }
    if total < budget.total {
        return ChargedAdmission::Admit;
    }
    let mut counts: HashMap<&R, usize> = HashMap::new();
    let mut order: Vec<&R> = Vec::new();
    for requester in queued.chain(std::iter::once(arriving)) {
        let count = counts.entry(requester).or_insert(0);
        if *count == 0 {
            order.push(requester);
        }
        *count += 1;
    }
    let heaviest = order
        .iter()
        .copied()
        .reduce(|heaviest, requester| {
            if counts[requester] > counts[heaviest] {
                requester
            } else {
                heaviest
            }
        })
        .expect("the arriving requester is counted");
    ChargedAdmission::Disconnect(heaviest.clone())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChargedWork {
    WindowState,
    Event,
}

impl ChargedWork {
    fn budget(self) -> ChargeBudget {
        match self {
            Self::WindowState => WINDOW_STATE_BUDGET,
            Self::Event => CLIENT_EVENT_BUDGET,
        }
    }
}

impl QueuedWork {
    fn charge(&self) -> Option<(ChargedWork, &ClientId)> {
        match &self.work {
            DesktopWork::WindowState(request) => {
                Some((ChargedWork::WindowState, &request.requester))
            }
            DesktopWork::Event(event) => event
                .requester
                .as_ref()
                .map(|requester| (ChargedWork::Event, requester)),
            _ => None,
        }
    }
}

pub(super) enum InFlightWork {
    RuntimeExports,
    Event {
        virtual_source: Option<crate::desktop_protocol::KeyInputSource>,
        remote: Option<u64>,
        kind: &'static str,
        receipt: Option<DesktopStoreResult>,
        reconciled: bool,
        subscription_restore: Option<u64>,
        admission_notice: bool,
    },
    Motion {
        receipts: Vec<(u64, u64)>,
    },
    Key(KeyDecision),
}

pub(super) struct InFlightDesktopWork {
    before: DesktopState,
    work: InFlightWork,
    input: Option<u64>,
    activation: ResponseActivationContext,
}

pub(super) struct FittedAnswer {
    pub(super) state: DesktopState,
    /// Windows drawn while in-flight; kept hidden until placed by a subsequent request.
    pub(super) drawn_unseen: Vec<u64>,
}

#[derive(Default)]
struct InputReceiptProgress {
    outstanding: usize,
    failed: bool,
    /// Whether the input has finished being admitted, so the receipt is
    /// settled as soon as its last piece of work is.
    closed: bool,
}

#[cfg(test)]
#[derive(Clone, Copy)]
enum TestAnswerHoldState {
    Armed,
    Reached(u64),
    Released,
}

#[cfg(test)]
struct TestKeyAnswerHold {
    evdev_code: u32,
    state: Rc<Cell<TestAnswerHoldState>>,
}

/// Holds adoption of one real key answer, without stopping the broker or worker.
#[cfg(test)]
#[must_use = "dropping the guard releases or unarms the answer hold"]
pub(super) struct DesktopAnswerHold {
    state: Rc<Cell<TestAnswerHoldState>>,
}

#[cfg(test)]
impl DesktopAnswerHold {
    /// The actual stroke whose successfully sent request is still held.
    pub(super) fn press_serial(&self) -> Option<u64> {
        match self.state.get() {
            TestAnswerHoldState::Reached(serial) => Some(serial),
            TestAnswerHoldState::Armed | TestAnswerHoldState::Released => None,
        }
    }
}

#[cfg(test)]
impl Drop for DesktopAnswerHold {
    fn drop(&mut self) {
        self.state.set(TestAnswerHoldState::Released);
    }
}

#[derive(Default)]
pub(super) struct DesktopWorkQueue {
    queue: VecDeque<QueuedWork>,
    in_flight: Option<InFlightDesktopWork>,
    #[cfg(test)]
    answer_hold: Option<TestKeyAnswerHold>,
    /// Set while the queue is being advanced, so work queued by an adopted
    /// answer joins the queue instead of re-entering it.
    advancing: bool,
    pub(super) admission_notice_pending: bool,
    pub(super) admission_notice_queued: bool,
    /// The physical input currently being admitted, which every piece of
    /// work queued meanwhile settles.
    admitting: Option<u64>,
    admitting_kind: Option<crate::desktop_observation::ObservedInputKind>,
    receipts: HashMap<u64, InputReceiptProgress>,
    /// The loop source woken by the response pipe of the worker it names.
    response_source: Option<(RegistrationToken, Option<u32>)>,
    /// The loop source woken by the doorbell of the worker it names.
    doorbell_source: Option<(RegistrationToken, Option<u32>)>,
    /// The generation rang since its last wake-up event was queued.
    doorbell_rang: bool,
    /// The loop timer bounding the outstanding request, and the deadline it
    /// was armed for.
    deadline_timer: Option<(RegistrationToken, Instant)>,
    deadline_fired: Rc<Cell<bool>>,
    /// Advanced at every session protection boundary: a key that arrived
    /// before one is never delivered after it.
    pub(super) key_epoch: u64,
    /// Keys whose press was dropped on budget; matching releases are dropped too to avoid
    /// half-strokes.
    pub(super) refused_keys: HashSet<Keycode>,
    /// Whether the journal already says keys are being dropped, so a flood
    /// writes one line rather than one per key.
    pub(super) key_refusal_reported: bool,
    /// Connections disconnected for flooding the queue that libwayland has
    /// not ended yet. Nothing more they ask is queued.
    flood_disconnected: Vec<ClientId>,
    /// Set only while an answer that raises the lock screen is being
    /// finished, so that a generation failure on that answer keeps the lock
    /// (`Runtime::keep_proposed_lock`).
    pub(super) answer_proposes_lock: bool,
}

impl DesktopWorkQueue {
    fn disconnects(&self, requester: &ClientId) -> bool {
        self.flood_disconnected.contains(requester)
    }

    pub(super) fn retire_key_activation(&mut self, keycode: Keycode) {
        for queued in &mut self.queue {
            if matches!(&queued.work, DesktopWork::Key(key) if key.keycode == keycode) {
                queued.activation = None;
            }
        }
    }

    #[cfg(test)]
    pub(super) fn wake_queued(&self) -> bool {
        self.queue.iter().any(|queued| {
            matches!(
                queued.work,
                DesktopWork::Wake | DesktopWork::Doorbell | DesktopWork::WakeOrDoorbell
            )
        })
    }

    #[cfg(test)]
    pub(super) fn asks_for_wake(&self) -> bool {
        self.wake_queued()
            || self.in_flight.as_ref().is_some_and(|in_flight| {
                matches!(
                    in_flight.work,
                    InFlightWork::Event {
                        kind: "wake" | "doorbell",
                        ..
                    }
                )
            })
    }

    pub(super) fn queued_keys(&self) -> usize {
        self.queue
            .iter()
            .filter(|queued| matches!(queued.work, DesktopWork::Key(_)))
            .count()
    }

    pub(super) fn key_budget_spent(&self) -> bool {
        self.queued_keys() >= MAX_QUEUED_KEYS
    }

    #[cfg(test)]
    pub(super) fn queued_window_state_requests(&self) -> Vec<PendingWindowStateRequest> {
        self.queue
            .iter()
            .filter_map(|queued| match &queued.work {
                DesktopWork::WindowState(request) => Some(request.clone()),
                _ => None,
            })
            .collect()
    }

    #[cfg(test)]
    pub(super) fn queued(&self) -> usize {
        self.queue.len()
    }

    #[cfg(test)]
    pub(super) fn queued_client_events(&self) -> usize {
        self.queue
            .iter()
            .filter(|queued| matches!(queued.charge(), Some((ChargedWork::Event, _))))
            .count()
    }

    #[cfg(test)]
    pub(super) fn queued_events_of(&self, kind: &str) -> usize {
        self.queue
            .iter()
            .filter(|queued| {
                matches!(&queued.work, DesktopWork::Event(event) if event.event.kind() == kind)
            })
            .count()
    }

    /// The event the generation is answering now, by its kind.
    #[cfg(test)]
    pub(super) fn event_in_flight(&self) -> Option<&'static str> {
        match &self.in_flight.as_ref()?.work {
            InFlightWork::Event { kind, .. } => Some(kind),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(super) fn queued_events(&self) -> Vec<DesktopEvent> {
        self.queue
            .iter()
            .filter_map(|queued| match &queued.work {
                DesktopWork::Event(event) => Some(event.event.clone()),
                _ => None,
            })
            .collect()
    }

    pub(super) fn keys_queued(&self) -> bool {
        self.queue.iter().any(|queued| {
            matches!(
                queued.work,
                DesktopWork::Key(_) | DesktopWork::VirtualInput { .. }
            )
        })
    }

    pub(super) fn idle(&self) -> bool {
        self.in_flight.is_none() && self.queue.is_empty()
    }

    /// Whether native input must wait for an outstanding policy decision.
    pub(super) fn busy(&self) -> bool {
        !self.idle()
    }

    /// Whether an unsent reconciliation is already waiting, which will hand
    /// the generation whatever changed until it is sent.
    pub(super) fn reconcile_queued(&self) -> bool {
        self.queue
            .iter()
            .any(|queued| matches!(queued.work, DesktopWork::Reconcile))
    }

    pub(super) fn restoring_service_subscription(&self) -> bool {
        self.queue.iter().any(|queued| matches!(&queued.work,
            DesktopWork::Event(event) if matches!(event.event, DesktopEvent::DesktopServiceSubscriptionRestored { .. })))
            || self.in_flight.as_ref().is_some_and(|flight| matches!(flight.work,
                InFlightWork::Event { subscription_restore: Some(_), .. }))
    }

    /// Defer wake-ups behind queued keys so elapsed time isn't applied before pending releases
    /// (prevents spurious repeat).
    fn next_to_send(&mut self) -> Option<QueuedWork> {
        let next = self.queue.pop_front()?;
        if matches!(next.work, DesktopWork::Wake | DesktopWork::WakeOrDoorbell) {
            if let Some(last_key) = self.queue.iter().rposition(|queued| {
                matches!(
                    queued.work,
                    DesktopWork::Key(_) | DesktopWork::VirtualInput { .. }
                )
            }) {
                self.queue.insert(last_key + 1, next);
                return self.queue.pop_front();
            }
        }
        Some(next)
    }

    fn queued_receipt(&self, request: PersistentWriteId) -> bool {
        let holds = |receipt: &Option<DesktopStoreResult>| {
            receipt
                .as_ref()
                .is_some_and(|receipt| receipt.request == Some(request))
        };
        self.queue.iter().any(|queued| {
            matches!(&queued.work, DesktopWork::Event(queued) if holds(&queued.receipt))
        }) || self.in_flight.as_ref().is_some_and(|in_flight| {
            matches!(&in_flight.work, InFlightWork::Event { receipt, .. } if holds(receipt))
        })
    }
}

impl Runtime {
    /// Takes a desktop-service call out of the queue while it still waits
    /// there unsent, and says whether it did. The generation was never sent
    /// such a call, so there is nothing to tell it when it ends.
    pub(super) fn withdraw_unsent_desktop_service_request(&mut self, request: u64) -> bool {
        // Only the queue: a call in flight has reached the generation.
        let Some(index) = self.desktop_work.queue.iter().position(|queued| {
            matches!(&queued.work, DesktopWork::Event(event)
                if matches!(event.event,
                    DesktopEvent::DesktopServiceRequest { request: waiting, .. } if waiting == request))
        }) else {
            return false;
        };
        let withdrawn = self
            .desktop_work
            .queue
            .remove(index)
            .expect("the position was just found");
        self.finish_input_work(withdrawn.input, true);
        debug!(event = "desktop_service_request_withdrawn", request);
        true
    }

    pub(super) fn queue_desktop_work(&mut self, work: DesktopWork) {
        if let DesktopWork::Event(queued) = &work {
            // Store re-reports tagged results every turn until acknowledged; keep at most one
            // queued.
            if let Some(request) = queued.receipt.as_ref().and_then(|receipt| receipt.request) {
                if self.desktop_work.queued_receipt(request) {
                    return;
                }
            }
        }
        let input = self.desktop_work.admitting;
        let activation = input.filter(|_| self.desktop_work.admitting_kind == Some(crate::desktop_observation::ObservedInputKind::Key))
            .filter(|_| matches!(&work, DesktopWork::Key(key) if key.remote.is_none() && key.state == KeyState::Pressed))
            .and_then(|serial| self.capture_response_activation(LocalShellInput::Key { serial }).into_evidence());
        let queue = &mut self.desktop_work.queue;
        // Requests snapshot the desktop when sent, so one unsent reconcile, wake, motion, or
        // look-again notice covers any duplicate.
        // Keeping the earliest queued entry ensures work queued behind it is answered against the
        // newer desktop.
        if let Some(waiting) = queue
            .iter_mut()
            .find(|queued| queued.work.coalesces_with(&work))
        {
            match (&mut waiting.work, work) {
                (DesktopWork::Motion { receipts }, DesktopWork::Motion { receipts: arriving }) => {
                    receipts.extend(arriving);
                }
                // Coalescing `Wake` and `Doorbell` into `WakeOrDoorbell` preserves `next_to_send`
                // deferral behind queued keys.
                // Sending delivers elapsed time if `desktop_wake_clock` is still armed, or falls
                // back to `StateChanged` otherwise.
                (DesktopWork::Doorbell, DesktopWork::Wake | DesktopWork::WakeOrDoorbell)
                | (DesktopWork::Wake, DesktopWork::Doorbell | DesktopWork::WakeOrDoorbell) => {
                    waiting.work = DesktopWork::WakeOrDoorbell;
                }
                // A generation that keeps up hears every voice; one that does
                // not hears the newest of them.
                (DesktopWork::Event(waiting), DesktopWork::Event(arriving)) => {
                    if let (
                        DesktopEvent::ThemeSynthVoices { voices },
                        DesktopEvent::ThemeSynthVoices { voices: arriving },
                    ) = (&mut waiting.event, arriving.event)
                    {
                        voices.extend(arriving);
                        let excess = voices.len().saturating_sub(MAX_THEME_SYNTH_VOICES);
                        voices.drain(..excess);
                    }
                }
                _ => {}
            }
            performance::recorder().increment(Counter::DesktopWorkCoalesced);
            return;
        }
        if queue.len() >= MAX_QUEUED_DESKTOP_WORK {
            let message = format!(
                "the desktop generation left {MAX_QUEUED_DESKTOP_WORK} pieces of work unanswered"
            );
            let shape = describe_desktop_shape(&self.wayland.desktop_snapshot());
            self.record_desktop_failure("queue", message, shape);
            self.desktop_work.queue.push_back(QueuedWork {
                work,
                input,
                activation,
                queued: crate::clock::measurement(),
                arrived: crate::clock::behaviour(),
            });
            self.note_admitted_work(input);
            self.advance_desktop_work();
            return;
        }
        queue.push_back(QueuedWork {
            work,
            input,
            activation,
            queued: crate::clock::measurement(),
            arrived: crate::clock::behaviour(),
        });
        self.note_admitted_work(input);
        self.advance_desktop_work();
    }

    /// Forwards pending window-state requests (at most 1 unsent per window/axis, max 3 per window),
    /// disconnecting over-budget or heaviest clients and dropping their unsent work so one client
    /// cannot stall the shared generation.
    pub(super) fn forward_window_state_requests(&mut self) {
        for request in std::mem::take(&mut self.wayland.pending_window_state_requests) {
            if self.desktop_work.disconnects(&request.requester) {
                continue;
            }
            if self.wayland.desktop_error.is_some() {
                self.note_input_generation(false);
                continue;
            }
            let queue = &mut self.desktop_work.queue;
            if let Some(index) = queue.iter().position(|queued| {
                matches!(&queued.work, DesktopWork::WindowState(waiting) if request.supersedes(waiting))
            }) {
                // Remove and push to back so the newer request is answered after earlier queued
                // work.
                let superseded = queue.remove(index).expect("the position was just found");
                performance::recorder().increment(Counter::DesktopWorkCoalesced);
                self.finish_input_work(superseded.input, true);
            }
            let requester = request.requester.clone();
            if self.admit_charged(ChargedWork::WindowState, &requester) {
                self.queue_desktop_work(DesktopWork::WindowState(request));
            }
        }
    }

    pub(super) fn queue_client_event(&mut self, requester: Option<ClientId>, event: DesktopEvent) {
        if let Some(requester) = &requester {
            if !self.admit_charged(ChargedWork::Event, requester) {
                return;
            }
        }
        self.queue_desktop_work(DesktopWork::Event(Box::new(QueuedEvent {
            event,
            requester,
            receipt: None,
            activation: ResponseActivationContext::default(),
        })));
    }

    fn admit_charged(&mut self, kind: ChargedWork, requester: &ClientId) -> bool {
        if self.desktop_work.disconnects(requester) {
            return false;
        }
        let queued = self
            .desktop_work
            .queue
            .iter()
            .filter_map(QueuedWork::charge)
            .filter(|(charged, _)| *charged == kind)
            .map(|(_, requester)| requester);
        match charged_admission(queued, requester, kind.budget()) {
            ChargedAdmission::Admit => true,
            ChargedAdmission::Disconnect(flooding) => {
                self.disconnect_flooding_program(&flooding, kind);
                flooding != *requester
            }
        }
    }

    /// Drops all queued window-state requests and events for `flooding` and posts
    /// `wl_display.no_memory` so libwayland ends it (for an X11 window, its dedicated X server and
    /// X clients).
    /// Nothing more it asks is queued until it closes.
    fn disconnect_flooding_program(&mut self, flooding: &ClientId, kind: ChargedWork) {
        let mut dropped = Vec::new();
        self.desktop_work.queue.retain(|queued| {
            let theirs = queued
                .charge()
                .is_some_and(|(_, requester)| requester == flooding);
            if theirs {
                dropped.push(queued.input);
            }
            !theirs
        });
        let backend = self.wayland.display_handle.backend_handle();
        self.desktop_work
            .flood_disconnected
            .retain(|earlier| backend.get_client_data(earlier.clone()).is_ok());
        self.desktop_work.flood_disconnected.push(flooding.clone());
        let budget = kind.budget().per_program;
        match kind {
            ChargedWork::WindowState => warn!(
                event = "window_state_flood_disconnected",
                client = ?flooding,
                dropped = dropped.len(),
                budget,
                "a program asked about its windows faster than the desktop could answer and was disconnected"
            ),
            ChargedWork::Event => warn!(
                event = "desktop_event_flood_disconnected",
                client = ?flooding,
                dropped = dropped.len(),
                budget,
                "a program asked more of the desktop than it could answer and was disconnected"
            ),
        }
        for input in dropped {
            self.finish_input_work(input, false);
        }
        wayland_client::post_display_no_memory(
            &self.wayland.display_handle,
            flooding,
            match kind {
                ChargedWork::WindowState => {
                    "too many window state requests are waiting for the desktop"
                }
                ChargedWork::Event => "too many requests are waiting for the desktop",
            },
        );
    }

    fn note_admitted_work(&mut self, input: Option<u64>) {
        if let Some(serial) = input {
            self.desktop_work
                .receipts
                .entry(serial)
                .or_default()
                .outstanding += 1;
        }
    }

    /// Marks the physical input `serial` as being admitted: every piece of
    /// desktop work queued until [`Runtime::close_input_admission`] settles
    /// its receipt.
    pub(super) fn open_input_admission(
        &mut self,
        serial: Option<u64>,
        kind: Option<crate::desktop_observation::ObservedInputKind>,
    ) {
        self.desktop_work.admitting = serial;
        self.desktop_work.admitting_kind = kind;
    }

    /// Ends one physical input's admission without settling its receipt here:
    /// motion the seat routed settles through the coalesced motion batch.
    pub(super) fn abandon_input_admission(&mut self) {
        self.desktop_work.admitting_kind = None;
        if let Some(serial) = self.desktop_work.admitting.take() {
            self.desktop_work.receipts.remove(&serial);
        }
    }

    /// Ends one physical input's admission. Its receipt is settled now when
    /// it queued nothing for the generation, and otherwise once the last
    /// piece of work it queued has been answered.
    pub(super) fn close_input_admission(&mut self) {
        self.desktop_work.admitting_kind = None;
        let Some(serial) = self.desktop_work.admitting.take() else {
            return;
        };
        let generation = self.input_generation;
        let Some(progress) = self.desktop_work.receipts.get_mut(&serial) else {
            self.input_consumption.routed(serial, generation);
            return;
        };
        progress.closed = true;
        progress.failed |=
            generation == crate::desktop_observation::ObservedInputGeneration::Failed;
        self.settle_input_receipt(serial);
    }

    pub(super) fn finish_input_work(&mut self, input: Option<u64>, applied: bool) {
        let Some(serial) = input else {
            return;
        };
        if let Some(progress) = self.desktop_work.receipts.get_mut(&serial) {
            progress.outstanding = progress.outstanding.saturating_sub(1);
            progress.failed |= !applied;
        }
        self.settle_input_receipt(serial);
    }

    fn settle_input_receipt(&mut self, serial: u64) {
        use crate::desktop_observation::ObservedInputGeneration;
        let Some(progress) = self.desktop_work.receipts.get(&serial) else {
            return;
        };
        if !progress.closed || progress.outstanding > 0 {
            return;
        }
        let failed = progress.failed;
        self.desktop_work.receipts.remove(&serial);
        self.input_consumption.routed(
            serial,
            if failed {
                ObservedInputGeneration::Failed
            } else {
                ObservedInputGeneration::Applied
            },
        );
    }

    #[cfg(test)]
    pub(super) fn desktop_work_idle(&self) -> bool {
        self.desktop_work.idle()
    }

    /// Arms an adoption hold at the next successful request for this key press.
    /// Earlier work is answered normally until that request is in flight.
    #[cfg(test)]
    pub(super) fn hold_desktop_answer_after_key_for_test(
        &mut self,
        evdev_code: u32,
    ) -> DesktopAnswerHold {
        assert!(self
            .desktop_work
            .answer_hold
            .as_ref()
            .is_none_or(|hold| { matches!(hold.state.get(), TestAnswerHoldState::Released) }));
        let state = Rc::new(Cell::new(TestAnswerHoldState::Armed));
        self.desktop_work.answer_hold = Some(TestKeyAnswerHold {
            evdev_code,
            state: Rc::clone(&state),
        });
        DesktopAnswerHold { state }
    }

    /// Dispatches queued work while nothing is in flight; when the generation has failed, drains
    /// work needing no answer (such as key pass-through to the focused client) here so typing is
    /// never blocked.
    pub(super) fn advance_desktop_work(&mut self) {
        if self.desktop_work.advancing {
            return;
        }
        self.desktop_work.advancing = true;
        while self.desktop_work.in_flight.is_none() {
            // The answer adopted last may have changed the theme. Sent with the old theme's access,
            // what waits behind it would be refused as stale and the event lost.
            self.forward_theme_access_change();
            let Some(queued) = self.desktop_work.next_to_send() else {
                break;
            };
            self.start_desktop_work(queued);
        }
        self.desktop_work.advancing = false;
        self.arm_desktop_answer_deadline();
    }

    fn start_desktop_work(&mut self, queued: QueuedWork) {
        // A program may have shown a private field while the voices waited.
        if queued.work.sounds_a_world() && !self.wayland.world_audio_allowed() {
            self.finish_input_work(queued.input, true);
            return;
        }
        // Whatever a person or a program brought first brings the desktop's
        // motion up to the moment it arrived, so whatever it starts starts
        // then.
        if queued.work.may_start_motion() {
            if let Some(event) = self.catch_up_desktop_wake(queued.arrived) {
                self.desktop_work.queue.push_front(queued);
                self.send_desktop_event_with_kind(
                    event,
                    None,
                    None,
                    false,
                    Vec::new(),
                    None,
                    ResponseActivationContext::default(),
                );
                return;
            }
        }
        let QueuedWork {
            work,
            input,
            activation: key_evidence,
            queued,
            arrived: _,
        } = queued;
        performance::recorder().record_stall(
            performance::Stall::DesktopWorkWait,
            crate::clock::measurement().saturating_duration_since(queued),
        );
        let mut activation = ResponseActivationContext::default();
        let mut kind_override = None;
        let (event, receipt, reconciled, motion) = match work {
            DesktopWork::RuntimeExports => {
                if !self.desktop_generation_askable() {
                    self.finish_input_work(input, false);
                    return;
                }
                let before = self.snapshot_for_desktop_request();
                let sent = self.wayland.desktop.send_runtime_exports(&before);
                let in_flight = InFlightDesktopWork {
                    before,
                    work: InFlightWork::RuntimeExports,
                    input,
                    activation,
                };
                match sent {
                    Ok(()) => self.desktop_work.in_flight = Some(in_flight),
                    Err(error) => self.finish_desktop_work(in_flight, Err(error)),
                }
                return;
            }
            DesktopWork::Key(key) => {
                self.begin_queued_key(key, input, key_evidence);
                return;
            }
            DesktopWork::VirtualInput {
                action,
                target,
                epoch,
            } => {
                self.begin_virtual_input(action, target, epoch, input);
                return;
            }
            DesktopWork::Event(queued) => {
                let QueuedEvent {
                    event,
                    requester: _,
                    receipt,
                    activation: captured,
                } = *queued;
                activation = captured;
                if let DesktopEvent::DesktopServiceSubscriptionRestored { request } = &event {
                    if !self
                        .desktop_service_requests
                        .iter()
                        .any(|call| call.request == *request && call.subscription_needs_restore)
                    {
                        // Cancellation, an earlier queued replacement, or a
                        // policy response already retired/revalidated this ID.
                        self.finish_desktop_service_subscription_restore(*request);
                        self.finish_input_work(input, true);
                        return;
                    }
                }
                (event, receipt, false, Vec::new())
            }
            DesktopWork::WindowState(request) => (
                DesktopEvent::WindowStateRequested {
                    window: request.window,
                    request: request.request,
                },
                None,
                false,
                Vec::new(),
            ),
            DesktopWork::Reconcile => (DesktopEvent::StateChanged, None, true, Vec::new()),
            DesktopWork::Motion { receipts } => (
                DesktopEvent::PointerMotion {
                    position: self.model.pointer(),
                },
                None,
                false,
                receipts,
            ),
            DesktopWork::Wake => {
                let Some(event) = self.measure_desktop_wake() else {
                    self.finish_input_work(input, true);
                    return;
                };
                (event, None, false, Vec::new())
            }
            DesktopWork::Doorbell => {
                let Some(event) = self.measure_desktop_doorbell() else {
                    self.finish_input_work(input, true);
                    return;
                };
                kind_override = Some("doorbell");
                (event, None, false, Vec::new())
            }
            DesktopWork::WakeOrDoorbell => {
                let measured = if self.desktop_wake_clock.is_some() {
                    self.measure_desktop_wake()
                } else {
                    None
                };
                let event = match measured {
                    Some(event) => event,
                    None => match self.measure_desktop_doorbell() {
                        Some(event) => {
                            kind_override = Some("doorbell");
                            event
                        }
                        None => {
                            self.finish_input_work(input, true);
                            return;
                        }
                    },
                };
                (event, None, false, Vec::new())
            }
        };
        if !self.desktop_generation_askable() {
            for request in motion {
                self.input_consumption.finish_generation(request, false);
            }
            self.finish_input_work(input, false);
            return;
        }
        self.send_desktop_event_with_kind(
            event,
            kind_override,
            receipt,
            reconciled,
            motion,
            input,
            activation,
        );
    }

    /// Wait for initial restore (e.g. inactive VT start); asking earlier triggers a fatal refusal.
    pub(super) fn desktop_generation_askable(&self) -> bool {
        self.desktop_restored && self.wayland.desktop_error.is_none()
    }

    /// Sends one event against a desktop snapshot taken now at send time, never the stale state
    /// from when it was queued.
    pub(super) fn send_desktop_event(
        &mut self,
        event: DesktopEvent,
        receipt: Option<DesktopStoreResult>,
        reconciled: bool,
        motion: Vec<(u64, u64)>,
        input: Option<u64>,
        activation: ResponseActivationContext,
    ) {
        self.send_desktop_event_with_kind(
            event, None, receipt, reconciled, motion, input, activation,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn send_desktop_event_with_kind(
        &mut self,
        mut event: DesktopEvent,
        kind_override: Option<&'static str>,
        receipt: Option<DesktopStoreResult>,
        reconciled: bool,
        motion: Vec<(u64, u64)>,
        input: Option<u64>,
        activation: ResponseActivationContext,
    ) {
        self.update_desktop_environment();
        // Snapshot and pointer event must carry the same point, or echoing it looks like a
        // placement request.
        let handed = agreed_desktop_pointer(&event, self.wayland.pointer_positions.generation);
        self.wayland.pointer_positions.generation = handed;
        if let DesktopEvent::PointerMotion { position } = &mut event {
            *position = handed;
        }
        let before = self.snapshot_for_desktop_request();
        let kind = kind_override.unwrap_or_else(|| event.kind());
        let work = if motion.is_empty() {
            InFlightWork::Event {
                virtual_source: match &event {
                    DesktopEvent::InputRouting {
                        input:
                            crate::desktop_protocol::InputRoutingEvent::VirtualKey {
                                source,
                                origin,
                                target,
                                ..
                            },
                    } => Some(crate::desktop_protocol::KeyInputSource::Virtual {
                        source: *source,
                        origin: *origin,
                        target: *target,
                    }),
                    _ => None,
                },
                remote: match &event {
                    DesktopEvent::RemoteInput { input, .. } => Some(*input),
                    DesktopEvent::InputRouting {
                        input:
                            crate::desktop_protocol::InputRoutingEvent::VirtualKey {
                                origin: crate::desktop_protocol::VirtualKeyOrigin::Remote { input },
                                ..
                            },
                    } => Some(*input),
                    _ => None,
                },
                admission_notice: matches!(&event, DesktopEvent::OperationalNotice { summary, .. } if summary == DESKTOP_ADMISSION_NOTICE),
                kind,
                receipt,
                reconciled,
                subscription_restore: match &event {
                    DesktopEvent::DesktopServiceSubscriptionRestored { request } => Some(*request),
                    _ => None,
                },
            }
        } else {
            InFlightWork::Motion { receipts: motion }
        };
        match self.wayland.desktop.send_event(&before, event) {
            Ok(()) => {
                self.desktop_work.in_flight = Some(InFlightDesktopWork {
                    before,
                    work,
                    input,
                    activation,
                });
            }
            Err(error) => {
                let in_flight = InFlightDesktopWork {
                    before,
                    work,
                    input,
                    activation,
                };
                self.finish_desktop_work(in_flight, Err(error));
            }
        }
    }

    /// Snapshots the current desktop and clears dirty flags, paying the round trip owed to client
    /// surfaces created or changed so far; changes after this snapshot owe another request.
    pub(super) fn snapshot_for_desktop_request(&mut self) -> DesktopState {
        let _span = performance::span(Phase::StateSnapshot);
        self.wayland.windows_changed = false;
        self.wayland.inlays_changed = false;
        self.wayland.desktop_tools.changed = false;
        self.wayland.open_path_links_changed = false;
        self.wayland.desktop_snapshot_for_generation()
    }

    pub(super) fn send_desktop_key(
        &mut self,
        key: KeyPress,
        decision: KeyDecision,
        input: Option<u64>,
    ) {
        // Physical serial is only a candidate; AcceptKey validates the retained stroke before
        // authorizing.
        let activation = ResponseActivationContext::default();
        #[cfg(test)]
        if let (
            Some(events),
            crate::desktop_protocol::KeyInputSource::Virtual {
                source,
                origin,
                target,
            },
        ) = (&mut self.headless_input_events, decision.source)
        {
            assert!(
                events.len() < MAX_QUEUED_DESKTOP_WORK,
                "headless input-event observation overflowed"
            );
            events.push(headless::input_probe::InputAdmission::VirtualKey {
                source,
                origin,
                target,
                code: key.evdev_code,
                state: key.state,
                modifiers: key.modifiers,
            });
        }
        #[cfg(test)]
        let physical_request = matches!(
            decision.source,
            crate::desktop_protocol::KeyInputSource::Physical
        );
        let before = self.snapshot_for_desktop_request();
        let sent = self.wayland.desktop.send_key(
            &before,
            key,
            decision.source,
            (decision.press_sequence != 0).then_some(decision.press_sequence),
        );
        let in_flight = InFlightDesktopWork {
            before,
            work: InFlightWork::Key(decision),
            input,
            activation,
        };
        match sent {
            Ok(()) => {
                self.desktop_work.in_flight = Some(in_flight);
                #[cfg(test)]
                if let Some(hold) = self.desktop_work.answer_hold.as_ref().filter(|hold| {
                    physical_request
                        && hold.evdev_code == key.evdev_code
                        && key.state == ShortcutKeyState::Pressed
                        && matches!(hold.state.get(), TestAnswerHoldState::Armed)
                }) {
                    hold.state
                        .set(TestAnswerHoldState::Reached(key.press_serial));
                }
            }
            Err(error) => self.finish_desktop_work(in_flight, Err(error)),
        }
    }

    /// Drains generation answers once per loop turn after dispatch: the response pipe only wakes
    /// the loop so answers never arrive mid-dispatch.
    pub(super) fn receive_desktop_answers(&mut self) {
        self.watch_desktop_answers();
        // Work an adopted answer queues waits until the adoption is finished,
        // rather than being sent from the middle of it.
        let advancing = std::mem::replace(&mut self.desktop_work.advancing, true);
        if self.wayland.desktop_error.is_some() {
            // A generation already given up on is not read again; whatever
            // it still owes is finished as failed.
            if let Some(in_flight) = self.desktop_work.in_flight.take() {
                let error = anyhow!(
                    "{}",
                    self.wayland
                        .desktop_error
                        .clone()
                        .unwrap_or_else(|| "the desktop generation failed".to_owned())
                );
                self.finish_desktop_work(in_flight, Err(error));
            }
        } else {
            #[cfg(test)]
            if self
                .desktop_work
                .answer_hold
                .as_ref()
                .is_some_and(|hold| matches!(hold.state.get(), TestAnswerHoldState::Reached(_)))
            {
                self.desktop_work.advancing = advancing;
                self.advance_desktop_work();
                return;
            }
            match self.wayland.desktop.poll_answer() {
                Ok(Some(answer)) => {
                    if let Some(in_flight) = self.desktop_work.in_flight.take() {
                        self.finish_desktop_work(in_flight, Ok(answer));
                    }
                }
                Ok(None) => {}
                Err(error) => match self.desktop_work.in_flight.take() {
                    Some(in_flight) => self.finish_desktop_work(in_flight, Err(error)),
                    None => {
                        let shape = describe_desktop_shape(&self.wayland.desktop_snapshot());
                        self.record_desktop_failure("idle", format!("{error:#}"), shape);
                    }
                },
            }
        }
        self.desktop_work.advancing = advancing;
        self.advance_desktop_work();
    }

    /// Checks whether a handover (restore, export, replace) can start without reordering around an
    /// in-flight exchange; if busy, bounds that request to `IN_FLIGHT_HANDOVER_WAIT` so the loop
    /// retries next turn.
    /// Generations that miss the deadline are abandoned so the handover proceeds without them.
    pub(super) fn desktop_ready_for_handover(&mut self) -> bool {
        if self.desktop_recovery.is_some() {
            return false;
        }
        if self.desktop_work.in_flight.is_none() {
            return true;
        }
        self.wayland
            .desktop
            .bound_pending(GENERATION_RESPONSE.deadline(IN_FLIGHT_HANDOVER_WAIT));
        self.arm_desktop_answer_deadline();
        false
    }

    /// Synchronously drains an in-flight request (up to `IN_FLIGHT_HANDOVER_WAIT`) for handover
    /// paths not gated by `desktop_ready_for_handover`, preventing a handover from overtaking an
    /// answer.
    pub(super) fn finish_outstanding_desktop_work(&mut self) {
        let Some(in_flight) = self.desktop_work.in_flight.take() else {
            return;
        };
        let answer = if self.wayland.desktop_error.is_some() {
            Err(anyhow!("the desktop generation failed before it answered"))
        } else {
            self.wayland
                .desktop
                .wait_answer(GENERATION_RESPONSE.deadline(IN_FLIGHT_HANDOVER_WAIT))
        };
        // Work this answer queues stays queued: the operation that asked for
        // the handover runs first, and the queue goes on after it.
        let advancing = std::mem::replace(&mut self.desktop_work.advancing, true);
        self.finish_desktop_work(in_flight, answer);
        self.desktop_work.advancing = advancing;
    }

    fn finish_desktop_work(
        &mut self,
        in_flight: InFlightDesktopWork,
        answer: Result<GenerationAnswer>,
    ) {
        // Every retirement of the held flight releases its token as well, so
        // a still-live guard can never hold a later exchange.
        #[cfg(test)]
        if let Some(hold) = self
            .desktop_work
            .answer_hold
            .as_ref()
            .filter(|hold| matches!(hold.state.get(), TestAnswerHoldState::Reached(_)))
        {
            hold.state.set(TestAnswerHoldState::Released);
        }
        let InFlightDesktopWork {
            before,
            work,
            input,
            mut activation,
        } = in_flight;
        let proposed = answer.is_ok() && !matches!(work, InFlightWork::RuntimeExports);
        // An answer that raises the lock screen carries a lock the desktop
        // decided on. If the broker does not adopt it, the broker keeps the
        // lock itself instead of dropping it with the answer.
        let proposes_lock = !before.appearance.lock_screen
            && matches!(
                &answer,
                Ok(GenerationAnswer::Key { state, .. } | GenerationAnswer::Event { state, .. })
                    if state.appearance.lock_screen
            );
        let notice = matches!(
            &work,
            InFlightWork::Event {
                admission_notice: true,
                ..
            }
        );
        self.desktop_work.answer_proposes_lock = proposes_lock;
        let applied = self.finish_desktop_proposal(&before, work, answer, &mut activation);
        self.desktop_work.answer_proposes_lock = false;
        // Settle even unadopted proposals so later events or exports cannot use rejected opaque
        // policy state.
        if proposed && self.wayland.desktop_error.is_none() {
            // Every press numbered by now was made before anything this
            // answer draws is shown.
            let adopted_at = self.wayland.physical_activity.numbered_presses();
            self.wayland.desktop.settle_answer(applied, adopted_at);
        }
        if proposes_lock
            && !applied
            && self.keep_proposed_lock("the broker did not adopt the answer that locks the screen")
            && self.wayland.desktop_error.is_none()
        {
            self.dispatch_desktop_event(DesktopEvent::PowerChanged);
        }
        if notice {
            self.desktop_work.admission_notice_queued = false;
            if applied {
                self.desktop_work.admission_notice_pending = false;
            }
        } else if applied && self.desktop_work.admission_notice_pending {
            // Retry admission notice only after other work succeeds; never spin on refusal.
            self.desktop_admission_notice();
        }
        self.finish_input_work(input, applied);
    }

    fn finish_desktop_proposal(
        &mut self,
        before: &DesktopState,
        work: InFlightWork,
        answer: Result<GenerationAnswer>,
        activation: &mut ResponseActivationContext,
    ) -> bool {
        match work {
            InFlightWork::RuntimeExports => match answer {
                Ok(GenerationAnswer::RuntimeExports(declaration)) => {
                    let refreshed = declaration.and_then(|(publication, exports)| {
                        self.begin_runtime_export_refresh(publication, exports)
                    });
                    if let Err(error) = refreshed {
                        warn!(event = "runtime_export_refresh_failed", error = %format_args!("{error:#}"));
                        return false;
                    }
                    true
                }
                outcome => {
                    let error = match outcome {
                        Err(error) => error,
                        _ => anyhow!("desktop generation returned the wrong runtime export answer"),
                    };
                    self.desktop_generation_failed(before, "runtime_exports", error);
                    false
                }
            },
            InFlightWork::Key(decision) => {
                self.finish_key_decision(before, decision, answer, activation)
            }
            InFlightWork::Event {
                virtual_source,
                remote,
                kind,
                receipt,
                reconciled,
                subscription_restore,
                admission_notice: _,
            } => {
                let withdrawn = remote.is_some_and(|id| {
                    !self.input_streams.contains_key(&id) || !self.input_stream_admissible()
                });
                let applied = if withdrawn
                    || virtual_source.is_some_and(|source| !self.key_input_source_current(source))
                {
                    self.queue_desktop_work(DesktopWork::Reconcile);
                    false
                } else {
                    self.finish_event_answer(before, kind, receipt, answer, activation)
                };
                if self.wayland.desktop_error.is_none() {
                    if let Some(request) = subscription_restore {
                        self.finish_desktop_service_subscription_restore(request);
                    }
                }
                if applied && reconciled {
                    self.wayland.rearm_active_toplevel_drag();
                    self.forward_pending_window_move();
                }
                applied
            }
            InFlightWork::Motion { receipts } => {
                let applied = self.finish_event_answer(
                    before,
                    "pointer_motion",
                    None,
                    answer,
                    &mut ResponseActivationContext::default(),
                );
                for request in receipts {
                    self.input_consumption.finish_generation(request, applied);
                }
                applied
            }
        }
    }

    fn finish_event_answer(
        &mut self,
        before: &DesktopState,
        kind: &'static str,
        receipt: Option<DesktopStoreResult>,
        answer: Result<GenerationAnswer>,
        activation: &mut ResponseActivationContext,
    ) -> bool {
        match answer {
            Ok(GenerationAnswer::Event { state, action }) => {
                self.adopt_event_answer(before, state, action, receipt, activation)
            }
            Ok(GenerationAnswer::Key { .. } | GenerationAnswer::RuntimeExports(_)) => {
                self.desktop_generation_failed(
                    before,
                    kind,
                    anyhow!("desktop generation answered an event with a key decision"),
                );
                false
            }
            Err(error) => {
                self.desktop_generation_failed(before, kind, error);
                false
            }
        }
    }

    /// Records generation failure while keeping broker resources, clients, and running apps alive.
    /// A declared recovery entry point may replace the worker, with broker reload and VT keys still
    /// available if it refuses.
    pub(super) fn desktop_generation_failed(
        &mut self,
        before: &DesktopState,
        kind: &'static str,
        error: anyhow::Error,
    ) {
        self.wayland.stop_keyboard_delivery(true, true);
        performance::recorder().increment(Counter::GenerationFailures);
        // Formats the full `{error:#}` chain because the outer context alone cannot distinguish
        // pipe closure, timeout, or protection interruption, and this is the only line a dead
        // worker leaves.
        self.record_desktop_failure(kind, format!("{error:#}"), describe_desktop_shape(before));
    }

    fn record_desktop_failure(&mut self, source: &'static str, message: String, shape: String) {
        if self.wayland.desktop_error.is_some() {
            return;
        }
        error!(
            event = "desktop_event_failed",
            pid = self.wayland.desktop.pid(),
            build_id = %self.wayland.desktop.manifest.build_id,
            source,
            error = %message,
            desktop = %shape,
            "broker resources and clients remain alive; stage a repaired build and press Super+W"
        );
        self.finalize_desktop_failure(message, shape);
    }

    pub(super) fn finalize_desktop_failure(&mut self, message: String, shape: String) {
        if self.wayland.desktop_error.is_some() {
            return;
        }
        self.wayland.desktop_error = Some(message);
        self.wayland.retire_assisted_pointer();
        // A dead policy owner cannot release its synthetic holds later.
        // Retire them synchronously, preserving independent physical holds.
        self.retire_virtual_input();
        self.wayland.desktop_failure_shape = Some(shape);
        // Nothing the generation would have placed is held back from the
        // screen any longer: it is not going to place it.
        self.wayland.release_windows_awaiting_placement();
        // The loop maintains the lease every turn and cancels on this same
        // error, but a worker that died mid-trial should not leave an
        // unanswerable countdown standing for even one more turn.
        self.maintain_display_trial();
        if std::mem::take(&mut self.desktop_work.answer_proposes_lock) {
            self.keep_proposed_lock(
                "the desktop generation failed on the answer that locks the screen",
            );
        }
        self.settle_failure_plate();
        self.begin_desktop_recovery();
        self.settle_failure_plate();
    }

    fn adopt_event_answer(
        &mut self,
        before: &DesktopState,
        state: DesktopState,
        action: DesktopAction,
        receipt: Option<DesktopStoreResult>,
        activation: &mut ResponseActivationContext,
    ) -> bool {
        let actions = match &action {
            DesktopAction::Batch { actions } => actions.as_slice(),
            action => std::slice::from_ref(action),
        };
        if actions
            .iter()
            .any(|action| matches!(action, DesktopAction::PrepareExecutable { .. }))
        {
            // The entire response guard lives inside the barrier, including
            // partial preparation and rejection. Reserve before the first link.
            return match self.with_registry_image_transaction(|runtime| {
                runtime.adopt_event_answer_inner(before, state, action, receipt, activation)
            }) {
                Ok(adopted) => adopted,
                Err(error) => {
                    error!(event = "executable_admission_refused", error = %format_args!("{error:#}"));
                    self.desktop_admission_notice();
                    self.finish_held_desktop_response();
                    false
                }
            };
        }
        self.adopt_event_answer_inner(before, state, action, receipt, activation)
    }

    #[cfg(test)]
    pub(in crate::compositor) fn adopt_executable_test_answer(
        &mut self,
        state: DesktopState,
        action: DesktopAction,
    ) -> bool {
        let before = self.wayland.desktop_snapshot();
        self.adopt_event_answer(
            &before,
            state,
            action,
            None,
            &mut ResponseActivationContext::default(),
        )
    }

    fn adopt_event_answer_inner(
        &mut self,
        before: &DesktopState,
        state: DesktopState,
        action: DesktopAction,
        receipt: Option<DesktopStoreResult>,
        activation: &mut ResponseActivationContext,
    ) -> bool {
        let prepared = {
            let _span = performance::span(Phase::StateValidate);
            self.prepare_desktop_answer(before, state)
                .and_then(|state| {
                    let Some(state) = state else {
                        return Ok(None);
                    };
                    let preferences =
                        PreparedPreferenceWrite::prepare(&action, &state.persistent_state)?;
                    let executables =
                        PreparedExecutableResponse::prepare(&action, &before.prepared_executables)?;
                    Ok(Some((state, preferences, executables)))
                })
        };
        let (state, mut preferences, mut executables) = match prepared {
            Ok(Some(prepared)) => prepared,
            Ok(None) => return false,
            Err(error) => {
                self.desktop_generation_failed(before, "answer", error);
                return false;
            }
        };
        let FittedAnswer {
            state,
            drawn_unseen,
        } = self.answer_against_current_desktop(before, state);
        if !self.desktop_answer_can_apply(&state) {
            return false;
        }
        // Capacity is admission backpressure, not a broken generation. No
        // returned state or action may escape without result custody.
        if let Err(error) = preferences.reserve_for_delivery(&self.desktop_store, receipt.as_ref())
        {
            error!(event = "tagged_preference_admission_refused", %error);
            self.desktop_admission_notice();
            self.finish_held_desktop_response();
            return false;
        }
        if let Err(error) = executables.reserve(&self.executable_leases, &self.application_registry)
        {
            error!(event = "executable_admission_refused", error = %format_args!("{error:#}"));
            self.desktop_admission_notice();
            self.finish_held_desktop_response();
            return false;
        }
        if let Err(error) =
            self.prepare_held_desktop_transition(state.appearance.held_desktop_frame)
        {
            preferences.reject(
                &self.desktop_store,
                "The desktop could not finish this change. Preferences were not saved.",
            );
            self.desktop_admission_notice();
            error!(
                event = "held_desktop_frame_failed",
                error = %format_args!("{error:#}"),
                "the desktop remains live and the held-frame request was not applied"
            );
            self.finish_held_desktop_response();
            return false;
        }
        // An explicit resource revocation is synchronous before the visual
        // answer (a lock curtain or a Stop interaction). No policy is inferred
        // here, and a rejected response above changes no service endpoint.
        self.revoke_service_sockets_before_response(&action);
        // Applying a locked state closes every capture pipe by itself, even if
        // a faulty generation forgot the stop; a named stop is carried out
        // here, before the desktop's visual answer, on every plane.
        let action_handled = if let DesktopAction::StopDesktopCapture { capture } = &action {
            self.stop_desktop_capture(*capture);
            true
        } else {
            false
        };
        {
            let _span = performance::span(Phase::StateApply);
            self.apply_desktop_state_with_resources(
                &state,
                &drawn_unseen,
                &mut preferences,
                &mut executables,
            );
        }
        if !action_handled {
            let _span = performance::span(Phase::ActionHandle);
            self.handle_desktop_action_in_context(
                action,
                &mut preferences,
                &mut executables,
                activation,
            );
        }
        // Drops any held frame once this response finishes: only this response's single clipboard
        // action may use those pixels, never any later event.
        self.finish_held_desktop_response();
        // A query action may have discovered synchronously that no provider
        // exists. Deliver that ordinary result now rather than waiting for a
        // future Wayland client message that may never arrive.
        self.forward_client_events();
        true
    }

    /// Reconciles an answer against concurrent broker changes (`validate_migration` checked
    /// forbidden edits; broker wins on conflicts, pointer keeps hand position unless placed by
    /// generation, next request's diff re-syncs).
    /// Unmentioned new windows keep their place, departed ones are skipped by
    /// `apply_desktop_state_with_resources`, and mid-flight drawn windows stay in
    /// `FittedAnswer::drawn_unseen` (mapped but hidden) until their draw request is answered.
    pub(super) fn answer_against_current_desktop(
        &self,
        before: &DesktopState,
        mut answer: DesktopState,
    ) -> FittedAnswer {
        let asked = before
            .windows
            .iter()
            .map(|window| (window.id, window))
            .collect::<HashMap<_, _>>();
        let mut drawn_unseen = Vec::new();
        for window in &mut answer.windows {
            let (Some(asked), Some(current)) = (
                asked.get(&window.id),
                self.wayland
                    .windows
                    .iter()
                    .find(|record| record.id == window.id),
            ) else {
                continue;
            };
            if current.rectangle != asked.rectangle {
                window.rectangle = current.rectangle;
            }
            if current.mapped != asked.mapped {
                window.mapped = current.mapped;
            }
            if current.mapped && !asked.mapped {
                drawn_unseen.push(window.id);
            }
            if current.presentation != asked.presentation {
                window.presentation = current.presentation;
            }
        }
        if self.wayland.focused_window != before.focused_window {
            answer.focused_window = self.wayland.focused_window;
        }
        // Echoing `before.pointer` means no placement was requested; keep the current pointer
        // position.
        if answer.pointer == before.pointer {
            answer.pointer = self.wayland.pointer_positions.generation;
        }
        let hold = self.wayland.keyboard_hold.declared();
        if hold != before.keyboard_hold {
            answer.keyboard_hold = hold;
        }
        // Only the broker letting go of a held pointer — for a curtain — can
        // change it behind the generation's back, and an answer worked out
        // before that must not take the pointer back.
        if self.wayland.pointer_hold != before.pointer_hold {
            answer.pointer_hold = self.wayland.pointer_hold;
        }
        // The same curtain gives a borrowed pointer back.
        if self.wayland.pointer_borrowed != before.pointer_borrowed {
            answer.pointer_borrowed = self.wayland.pointer_borrowed;
        }
        FittedAnswer {
            state: answer,
            drawn_unseen,
        }
    }

    /// Keeps the loop woken by the standing generation's response pipe, and
    /// by nothing older.
    fn watch_desktop_answers(&mut self) {
        let identity = self.wayland.desktop.worker_identity();
        let wanted = self.wayland.desktop.exchange_usable() && self.wayland.desktop_error.is_none();
        let current = self
            .desktop_work
            .response_source
            .as_ref()
            .map(|(_, identity)| *identity);
        if wanted && current == Some(identity) {
            return;
        }
        if let Some((token, _)) = self.desktop_work.response_source.take() {
            self.loop_handle.remove(token);
        }
        if !wanted {
            return;
        }
        let descriptor = match self.wayland.desktop.response_descriptor() {
            Ok(descriptor) => descriptor,
            Err(error) => {
                error!(event = "desktop_answer_source_failed", %error);
                return;
            }
        };
        // No-op callback only wakes the loop; `receive_desktop_answers` reads bytes after dispatch.
        match self.loop_handle.insert_source(
            Generic::new(descriptor, Interest::READ, Mode::Level),
            |_, _, _| Ok(PostAction::Continue),
        ) {
            Ok(token) => self.desktop_work.response_source = Some((token, identity)),
            Err(error) => error!(event = "desktop_answer_source_failed", error = %error),
        }
        self.watch_desktop_doorbell(identity);
    }

    /// Follows the doorbell of the worker `identity` names: each ring is
    /// answered with a wake-up event ([`Runtime::deliver_desktop_wake`]),
    /// however many came before it was sent.
    fn watch_desktop_doorbell(&mut self, identity: Option<u32>) {
        if let Some((token, _)) = self.desktop_work.doorbell_source.take() {
            self.loop_handle.remove(token);
        }
        let Some(doorbell) = self.wayland.desktop.doorbell() else {
            return;
        };
        let cleared = Arc::clone(&doorbell);
        match self.loop_handle.insert_source(
            Generic::new(doorbell, Interest::READ, Mode::Level),
            move |_, _, runtime: &mut Runtime| {
                cleared.clear()?;
                runtime.desktop_work.doorbell_rang = true;
                Ok(PostAction::Continue)
            },
        ) {
            Ok(token) => self.desktop_work.doorbell_source = Some((token, identity)),
            Err(error) => error!(event = "desktop_doorbell_source_failed", error = %error),
        }
    }

    pub(super) fn take_desktop_doorbell(&mut self) -> bool {
        std::mem::take(&mut self.desktop_work.doorbell_rang)
    }

    /// Arms/updates the loop timeout so stalled generations are caught without other events; keeps
    /// an existing timer if it fires no later than the deadline (early fires just re-check).
    /// Replaced only once fired or when session protection moves the deadline earlier.
    fn arm_desktop_answer_deadline(&mut self) {
        let deadline = self
            .desktop_work
            .in_flight
            .as_ref()
            .and_then(|_| self.wayland.desktop.pending_answer_deadline());
        let armed = self
            .desktop_work
            .deadline_timer
            .filter(|_| !self.desktop_work.deadline_fired.get());
        if let (Some(deadline), Some((_, armed_for))) = (deadline, armed) {
            if armed_for <= deadline {
                return;
            }
        }
        if let Some((token, _)) = self.desktop_work.deadline_timer.take() {
            if !self.desktop_work.deadline_fired.get() {
                self.loop_handle.remove(token);
            }
        }
        let Some(deadline) = deadline else {
            return;
        };
        let remaining = GENERATION_RESPONSE.remaining(deadline);
        let fired = Rc::new(Cell::new(false));
        self.desktop_work.deadline_fired = Rc::clone(&fired);
        // A loop timer counts real time, which is what the response watchdog
        // counts outside the harness. Under it the watchdog never passes, and
        // a timer that fires merely has the deadline looked at again.
        match self.loop_handle.insert_source(
            Timer::from_duration(remaining.max(Duration::from_millis(1))),
            move |_, _, _| {
                fired.set(true);
                TimeoutAction::Drop
            },
        ) {
            Ok(token) => self.desktop_work.deadline_timer = Some((token, deadline)),
            Err(error) => error!(event = "desktop_answer_deadline_failed", error = %error),
        }
    }

    /// Aborts the in-flight request at a session protection boundary via
    /// `DesktopWorker::interrupt_for_protection`; power handling restores the desktop locked in a
    /// new generation process.
    pub(super) fn interrupt_desktop_work_for_protection(&mut self) {
        if !self.wayland.desktop.interrupt_for_protection() {
            return;
        }
        let Some(in_flight) = self.desktop_work.in_flight.take() else {
            return;
        };
        let advancing = std::mem::replace(&mut self.desktop_work.advancing, true);
        self.finish_desktop_work(
            in_flight,
            Err(anyhow!(
                "the session had to be protected while the desktop generation was still answering"
            )),
        );
        self.desktop_work.advancing = advancing;
    }

    /// Drops the voices of a theme's world module still waiting for the generation: another theme
    /// is on by now, or something shows that no voice may be heard over.
    pub(super) fn drop_queued_world_voices(&mut self) {
        let mut dropped = Vec::new();
        self.desktop_work.queue.retain(|queued| {
            let voices = queued.work.sounds_a_world();
            if voices {
                dropped.push(queued.input);
            }
            !voices
        });
        for input in dropped {
            self.finish_input_work(input, true);
        }
    }

    /// Drops all queued keys at a session protection boundary so pre-curtain typing is never
    /// delivered behind it; any key already in flight is withheld from its client when answered.
    pub(super) fn drop_queued_keys(&mut self) {
        self.wayland.revoke_desktop_interaction_grants();
        self.cancel_direct_input(
            None,
            crate::desktop_protocol::InputCancelReason::GenerationReplaced,
        );
        self.input_routing.shell = Default::default();
        self.retire_virtual_input();
        self.desktop_work.key_epoch = self.desktop_work.key_epoch.wrapping_add(1);
        let mut dropped = Vec::new();
        self.desktop_work.queue.retain(|queued| {
            let key = matches!(
                queued.work,
                DesktopWork::Key(_) | DesktopWork::VirtualInput { .. }
            );
            if key {
                dropped.push(queued.input);
            }
            !key
        });
        for input in dropped {
            self.finish_input_work(input, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiting(programs: &[(u32, usize)]) -> Vec<u32> {
        programs
            .iter()
            .flat_map(|&(program, count)| std::iter::repeat_n(program, count))
            .collect()
    }

    #[test]
    fn a_program_within_both_budgets_is_admitted() {
        let queued = waiting(&[
            (1, MAX_QUEUED_WINDOW_STATE_REQUESTS_PER_PROGRAM - 1),
            (2, 3),
        ]);
        assert_eq!(
            charged_admission(queued.iter(), &1, WINDOW_STATE_BUDGET),
            ChargedAdmission::Admit
        );
        assert_eq!(
            charged_admission(queued.iter(), &3, WINDOW_STATE_BUDGET),
            ChargedAdmission::Admit
        );
    }

    #[test]
    fn a_program_at_its_own_budget_is_disconnected() {
        let queued = waiting(&[(2, 3), (1, MAX_QUEUED_WINDOW_STATE_REQUESTS_PER_PROGRAM)]);
        assert_eq!(
            charged_admission(queued.iter(), &1, WINDOW_STATE_BUDGET),
            ChargedAdmission::Disconnect(1)
        );
        assert_eq!(
            charged_admission(queued.iter(), &2, WINDOW_STATE_BUDGET),
            ChargedAdmission::Admit
        );
    }

    #[test]
    fn programs_filling_the_shared_budget_disconnect_the_heaviest() {
        let below = MAX_QUEUED_WINDOW_STATE_REQUESTS_PER_PROGRAM - 1;
        let heavy = MAX_QUEUED_WINDOW_STATE_REQUESTS / below;
        let mut programs: Vec<(u32, usize)> = (1..=u32::try_from(heavy).unwrap())
            .map(|program| (program, below))
            .collect();
        programs.push((100, MAX_QUEUED_WINDOW_STATE_REQUESTS - heavy * below));
        let queued = waiting(&programs);
        assert_eq!(queued.len(), MAX_QUEUED_WINDOW_STATE_REQUESTS);
        assert_eq!(
            charged_admission(queued.iter(), &100, WINDOW_STATE_BUDGET),
            ChargedAdmission::Disconnect(1)
        );
        assert_eq!(
            charged_admission(queued.iter(), &200, WINDOW_STATE_BUDGET),
            ChargedAdmission::Disconnect(1)
        );
        assert_eq!(
            charged_admission(queued.iter(), &2, WINDOW_STATE_BUDGET),
            ChargedAdmission::Disconnect(2)
        );
    }
}

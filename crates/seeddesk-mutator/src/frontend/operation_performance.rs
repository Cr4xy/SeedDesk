//! Always-on operation attribution using fixed TLS memory and a 1/s recorder flush to the broker
//! snapshot worker; worker observations (including stale results) merge on the frontend before each
//! flush.

use super::Mutator;
pub(super) use seeddesk_core::application_performance_protocol::operations::Operation;
use seeddesk_core::application_performance_protocol::operations::{
    OperationBatch, OperationContext, OperationDistribution, OperationSample, OperationView,
    Operations,
};
use smithay_client_toolkit::reexports::calloop::{
    self, EventIterator, EventSource, Poll, PostAction, Readiness, Token, TokenFactory,
};
use std::cell::RefCell;
use std::time::Duration;

#[derive(Clone, Copy, Default)]
struct Clock {
    wall: u64,
    unix: u64,
    cpu: Option<u64>,
}

fn micros(duration: Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

impl Clock {
    fn now() -> Self {
        #[cfg(test)]
        if let Some(clock) = TEST_CLOCK.with(|clock| *clock.borrow()) {
            return clock;
        }
        Self {
            wall: micros(seeddesk_core::clock::measurement_monotonic()),
            unix: micros(
                seeddesk_core::clock::measurement_wall()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default(),
            ),
            cpu: seeddesk_core::clock::measurement_cpu(seeddesk_core::clock::CpuClock::Thread)
                .map(micros),
        }
    }
}

#[derive(Default)]
struct State {
    enabled: bool,
    context: OperationContext,
    observations: Operations,
    wait_started: Option<Clock>,
    wait_wall: u64,
    wait_cpu: Option<u64>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
    #[cfg(test)]
    static TEST_CLOCK: RefCell<Option<Clock>> = const { RefCell::new(None) };
}

/// A span owns its entry context, so changing views midway through an action
/// cannot move the expense to the destination. No borrow of Mutator is held.
pub(super) struct Span {
    operation: Operation,
    start: Option<Clock>,
    context: OperationContext,
    units: Option<u32>,
}

pub(super) fn span(operation: Operation) -> Span {
    let (enabled, context) = STATE.with(|state| {
        let state = state.borrow();
        (state.enabled, state.context)
    });
    Span {
        operation,
        start: enabled.then(Clock::now),
        context,
        units: None,
    }
}

/// Background work has no window geometry or UI turn. Its clocks belong to
/// the worker thread, and its observations travel with that worker's result.
pub(super) fn background_span(operation: Operation) -> Span {
    Span {
        operation,
        start: Some(Clock::now()),
        context: OperationContext {
            view: OperationView::Review,
            ..Default::default()
        },
        units: None,
    }
}

/// A queue crosses threads, so only its wall clocks are comparable.
#[derive(Clone, Copy)]
pub(crate) struct BackgroundQueue(Clock);

impl BackgroundQueue {
    pub(crate) fn start() -> Self {
        Self(Clock {
            cpu: None,
            ..Clock::now()
        })
    }

    pub(super) fn finish(self, operation: Operation) -> Duration {
        let end = Clock::now();
        record(
            operation,
            self.0,
            end,
            OperationContext {
                view: OperationView::Review,
                ..Default::default()
            },
            None,
        );
        Duration::from_micros(end.wall.saturating_sub(self.0.wall))
    }
}

impl Span {
    pub(super) fn items(&mut self, count: usize) {
        self.context.items = count.min(10_000_000) as u32;
    }

    pub(super) fn units(&mut self, count: usize) {
        self.units = Some(count.min(10_000_000) as u32);
    }
}

fn record(
    operation: Operation,
    start: Clock,
    end: Clock,
    context: OperationContext,
    units: Option<u32>,
) {
    if start.wall == 0 || end.wall < start.wall {
        return;
    }
    let wall = end.wall - start.wall;
    let cpu = start.cpu.zip(end.cpu).and_then(|(a, b)| b.checked_sub(a));
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        let slot = &mut state.observations.0[operation as usize];
        // Only a new maximum allocates build_id; empty build_id never replaces retained context.
        let keep = slot.as_ref().is_none_or(|old| wall > old.max_us);
        let sample = OperationSample {
            build_id: if keep {
                crate::build_id().to_owned()
            } else {
                String::new()
            },
            started_unix_us: start.unix,
            started_monotonic_us: start.wall,
            elapsed_us: wall,
            cpu_us: cpu,
            context,
            work_units: units,
        };
        match slot {
            Some(distribution) => distribution.record(sample),
            None => *slot = Some(OperationDistribution::new(sample)),
        }
    });
}

impl Drop for Span {
    fn drop(&mut self) {
        if let Some(start) = self.start {
            record(
                self.operation,
                start,
                Clock::now(),
                self.context,
                self.units,
            );
        }
    }
}

pub(super) struct Turn(Span);

pub(super) fn begin_turn(mut context: OperationContext, enabled: bool) -> Turn {
    STATE.with(|state| {
        let mut state = state.borrow_mut();
        context.turn = state.context.turn.saturating_add(1);
        state.context = context;
        state.enabled = enabled;
        state.wait_wall = 0;
        state.wait_cpu = Some(0);
        state.wait_started = None;
    });
    Turn(span(Operation::UiTurn))
}

impl Drop for Turn {
    fn drop(&mut self) {
        finish_wait();
        if let Some(start) = self.0.start.take() {
            let end = Clock::now();
            record(Operation::UiTurn, start, end, self.0.context, None);
            let (wait_wall, wait_cpu) = STATE.with(|state| {
                let state = state.borrow();
                (state.wait_wall, state.wait_cpu)
            });
            // The active sample shares the turn's entry timestamp and context;
            // its duration is a sum of active pieces, not a contiguous span.
            let active_end = Clock {
                wall: end.wall.saturating_sub(wait_wall).max(start.wall),
                cpu: end
                    .cpu
                    .zip(wait_cpu)
                    .and_then(|(end, wait)| end.checked_sub(wait)),
                ..end
            };
            record(
                Operation::ActiveTurn,
                start,
                active_end,
                self.0.context,
                None,
            );
        }
        STATE.with(|state| state.borrow_mut().enabled = false);
    }
}

fn begin_wait() {
    let enabled = STATE.with(|state| state.borrow().enabled);
    if enabled {
        let now = Clock::now();
        STATE.with(|state| state.borrow_mut().wait_started = Some(now));
    }
}

fn finish_wait() {
    let started = STATE.with(|state| state.borrow_mut().wait_started.take());
    let Some(start) = started else {
        return;
    };
    let end = Clock::now();
    let context = STATE.with(|state| {
        let mut state = state.borrow_mut();
        state.wait_wall = state
            .wait_wall
            .saturating_add(end.wall.saturating_sub(start.wall));
        state.wait_cpu = state
            .wait_cpu
            .zip(start.cpu.zip(end.cpu))
            .and_then(|(total, (a, b))| b.checked_sub(a).map(|n| total.saturating_add(n)));
        state.context
    });
    record(Operation::DispatchWait, start, end, context, None);
}

pub(super) fn dispatch(
    event_loop: &mut calloop::EventLoop<'static, Mutator>,
    timeout: impl Into<Option<Duration>>,
    mutator: &mut Mutator,
) -> calloop::Result<()> {
    let _span = mutator.operation_span(Operation::Dispatch);
    let result = event_loop.dispatch(timeout, mutator);
    // EINTR or a poll error can skip before_handle_events. Close that wait
    // here, before any later UI work, without altering dispatch's result.
    finish_wait();
    result
}

/// Observe the existing Wayland source at its poll boundary. All readiness,
/// tokens, callbacks, return values and registrations remain the source's own.
/// Only the sole lifecycle-aware source is wrapped: no fd or wake-up is added.
#[derive(Debug)]
pub(super) struct ObservedSource<S>(pub(super) S);

impl<S: EventSource> EventSource for ObservedSource<S> {
    type Event = S::Event;
    type Metadata = S::Metadata;
    type Ret = S::Ret;
    type Error = S::Error;
    const NEEDS_EXTRA_LIFECYCLE_EVENTS: bool = true;
    fn process_events<F>(
        &mut self,
        readiness: Readiness,
        token: Token,
        callback: F,
    ) -> Result<PostAction, Self::Error>
    where
        F: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
    {
        self.0.process_events(readiness, token, callback)
    }
    fn register(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.0.register(poll, factory)
    }
    fn reregister(&mut self, poll: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
        self.0.reregister(poll, factory)
    }
    fn unregister(&mut self, poll: &mut Poll) -> calloop::Result<()> {
        self.0.unregister(poll)
    }
    fn before_sleep(&mut self) -> calloop::Result<Option<(Readiness, Token)>> {
        let readiness = {
            let _io = span(Operation::WaylandIo);
            self.0.before_sleep()?
        };
        begin_wait();
        Ok(readiness)
    }
    fn before_handle_events(&mut self, events: EventIterator<'_>) {
        finish_wait();
        let _io = span(Operation::WaylandIo);
        self.0.before_handle_events(events);
    }
}

pub(super) fn take() -> Operations {
    STATE.with(|state| std::mem::take(&mut state.borrow_mut().observations))
}

pub(super) fn merge(observations: &Operations) {
    STATE.with(|state| state.borrow_mut().observations.merge(observations));
}

pub(super) fn batches(observations: Operations) -> impl Iterator<Item = OperationBatch> {
    Operation::ALL
        .iter()
        .copied()
        .zip(observations.0)
        .filter_map(|(operation, timing)| timing.map(|timing| OperationBatch { operation, timing }))
}

impl Mutator {
    pub(super) fn operation_context(&self) -> OperationContext {
        let chat = self
            .active_chat
            .and_then(|index| self.chats.get(index))
            .map(|entry| &entry.chat);
        OperationContext {
            view: if self.vm_screen_window.is_some() {
                OperationView::VmScreen
            } else if self.wishlist.is_some() {
                OperationView::Wishlist
            } else if self.test_jobs.is_some()
                || self.flake_hunt.is_some()
                || self.release_gate_open
                || self.chat_search.is_some()
            {
                // The record's views are the stable protocol's; the overviews
                // of gate and hunt work, and the search over every chat, are
                // counted with their sibling, the Merge Manager.
                OperationView::Manager
            } else if self.settings_open {
                OperationView::Settings
            } else if self.manager_open {
                OperationView::Manager
            } else if chat.is_none() {
                OperationView::Picker
            } else {
                OperationView::Conversation
            },
            logical_width: self.width.min(65_536),
            logical_height: self.height.min(65_536),
            scale_percent: (self.scale * 100.0).round().clamp(0.0, 1_600.0) as u32,
            refresh_millihertz: self
                .stall_monitor
                .window_refresh_millihertz()
                .min(1_000_000),
            chats: self.chats.len().min(10_000_000) as u32,
            items: chat.map_or(0, |chat| chat.messages.len().min(10_000_000) as u32),
            updating: chat.is_some_and(|chat| {
                matches!(
                    chat.status,
                    super::ChatStatus::Waiting
                        | super::ChatStatus::Streaming
                        | super::ChatStatus::Connecting
                )
            }),
            turn: 0,
        }
    }

    pub(super) fn operation_span(&self, operation: Operation) -> Span {
        let mut span = span(operation);
        if span.start.is_some() {
            let turn = span.context.turn;
            span.context = self.operation_context();
            span.context.turn = turn;
            STATE.with(|state| state.borrow_mut().context = span.context);
        }
        span
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SyntheticClock;
    impl SyntheticClock {
        fn start() -> Self {
            STATE.with(|state| *state.borrow_mut() = State::default());
            Self::at(1_000, Some(100));
            Self
        }
        fn at(wall: u64, cpu: Option<u64>) {
            TEST_CLOCK.with(|clock| {
                *clock.borrow_mut() = Some(Clock {
                    wall,
                    unix: 1_788_000_000_000_000 + wall,
                    cpu,
                })
            });
        }
    }
    impl Drop for SyntheticClock {
        fn drop(&mut self) {
            TEST_CLOCK.with(|clock| *clock.borrow_mut() = None);
            STATE.with(|state| *state.borrow_mut() = State::default());
        }
    }

    #[test]
    fn slow_work_outside_drawing_is_attributed_with_exact_clocks_and_cpu() {
        let _clock = SyntheticClock::start();
        let turn = begin_turn(
            OperationContext {
                items: 512,
                chats: 12,
                ..Default::default()
            },
            true,
        );
        let dispatch = span(Operation::Dispatch);
        begin_wait();
        SyntheticClock::at(17_000, Some(110));
        finish_wait();
        drop(dispatch);
        let shared = span(Operation::SharedChatPoll);
        let mut ingest = span(Operation::TranscriptIngest);
        ingest.units(20);
        SyntheticClock::at(517_000, Some(400_110));
        drop(ingest);
        let mut apply = span(Operation::TranscriptApply);
        apply.units(20);
        SyntheticClock::at(519_000, Some(402_110));
        drop(apply);
        drop(shared);
        let draw = span(Operation::Draw);
        SyntheticClock::at(522_000, Some(405_110));
        drop(draw);
        drop(turn);
        let observations = take();
        let mut received = Operations::default();
        for batch in batches(observations) {
            received.merge_batch(&OperationBatch::decode(&batch.encode().unwrap()).unwrap());
        }
        let report = received.report();
        let timing = |op: &str| report[op].as_ref().unwrap();
        assert_eq!(timing("ui_turn").max_us, 521_000);
        assert_eq!(timing("dispatch_wait").max_us, 16_000);
        assert_eq!(timing("active_turn").max_us, 505_000);
        assert_eq!(timing("active_turn").cpu_total_us, 405_000);
        assert_eq!(timing("draw").max_us, 3_000);
        let slow = timing("transcript_ingest");
        assert_eq!(slow.max_us, 500_000);
        assert_eq!(slow.worst.cpu_us, Some(400_000));
        assert_eq!(slow.worst.started_monotonic_us, 17_000);
        assert_eq!(slow.worst.started_unix_us, 1_788_000_000_017_000);
        assert_eq!(slow.worst.context.items, 512);
        assert_eq!(slow.worst.context.turn, 1);
        assert_eq!(slow.work_units, 20);
        assert_eq!(slow.worst.build_id, crate::build_id());
        assert!(report["pointer_button"].is_none());
        assert!(take().0.iter().all(Option::is_none));
    }

    #[test]
    fn background_phases_keep_worker_clocks_through_stale_frontend_results() {
        seeddesk_test_seal::seal_test!();
        let mut window = super::super::headless::HeadlessMutator::open();
        let _clock = SyntheticClock::start();
        let queued = BackgroundQueue::start();
        SyntheticClock::at(3_000, Some(900_000));
        assert_eq!(
            queued.finish(Operation::ChangedFilesQueue),
            Duration::from_millis(2)
        );
        let range = background_span(Operation::ChangedFilesRange);
        SyntheticClock::at(33_000, Some(920_000));
        drop(range);
        let files = background_span(Operation::ChangedFilesFiles);
        SyntheticClock::at(38_000, Some(922_000));
        drop(files);
        let list_observations = take();
        let authors = background_span(Operation::ChangedFilesAuthors);
        SyntheticClock::at(158_000, None);
        drop(authors);
        let author_observations = take();

        // Deliver the two worker results after the person has closed the card.
        // No pending request remains, but the work still belongs in the record.
        let (_requests, sender) = window.take_changed_files_lane();
        window.mutator.workers.changed_files_operation_pending = None;
        sender
            .send(super::super::ChangedFilesOperationResult {
                serial: 10,
                chat: "private-chat".to_owned(),
                outcome: Err(anyhow::anyhow!("private outcome")),
                observations: list_observations,
            })
            .unwrap();
        sender
            .send(super::super::ChangedFilesOperationResult {
                serial: 10,
                chat: "private-chat".to_owned(),
                outcome: Ok(super::super::ChangedFilesOperationOutput::Authors(
                    super::super::ChangedFilesAuthors::Unavailable("private outcome".to_owned()),
                )),
                observations: author_observations,
            })
            .unwrap();
        window.mutator.poll_changed_files_operations();
        window.mutator.poll_changed_files_operations();
        let mut received = Operations::default();
        for batch in batches(take()) {
            let encoded = batch.encode().unwrap();
            assert!(!String::from_utf8_lossy(&encoded).contains("private"));
            received.merge_batch(&OperationBatch::decode(&encoded).unwrap());
        }
        let report = received.report();
        for (name, start, elapsed, cpu) in [
            ("changed_files_queue", 1_000, 2_000, None),
            ("changed_files_range", 3_000, 30_000, Some(20_000)),
            ("changed_files_files", 33_000, 5_000, Some(2_000)),
            ("changed_files_authors", 38_000, 120_000, None),
        ] {
            let timing = report[name].as_ref().unwrap();
            assert_eq!(timing.count, 1);
            assert_eq!(timing.max_us, elapsed);
            assert_eq!(timing.worst.started_monotonic_us, start);
            assert_eq!(timing.worst.started_unix_us, 1_788_000_000_000_000 + start);
            assert_eq!(timing.worst.cpu_us, cpu);
            assert_eq!(timing.worst.context.view, OperationView::Review);
            assert_eq!(timing.worst.context.turn, 0);
            assert_eq!(timing.worst.build_id, crate::build_id());
        }
        assert!(report["ui_turn"].is_none());
        assert!(report["changed_files_poll"].is_none());
        assert!(take().0.iter().all(Option::is_none));
    }

    struct SlowLifecycle(Option<Token>);
    impl EventSource for SlowLifecycle {
        type Event = ();
        type Metadata = ();
        type Ret = ();
        type Error = calloop::Error;
        fn process_events<F>(
            &mut self,
            _: Readiness,
            _: Token,
            mut callback: F,
        ) -> calloop::Result<PostAction>
        where
            F: FnMut((), &mut ()),
        {
            callback((), &mut ());
            Ok(PostAction::Remove)
        }
        fn register(&mut self, _: &mut Poll, factory: &mut TokenFactory) -> calloop::Result<()> {
            self.0 = Some(factory.token());
            Ok(())
        }
        fn reregister(&mut self, _: &mut Poll, _: &mut TokenFactory) -> calloop::Result<()> {
            Ok(())
        }
        fn unregister(&mut self, _: &mut Poll) -> calloop::Result<()> {
            Ok(())
        }
        fn before_sleep(&mut self) -> calloop::Result<Option<(Readiness, Token)>> {
            SyntheticClock::at(3_000, Some(2_100));
            Ok(Some((Readiness::EMPTY, self.0.unwrap())))
        }
        fn before_handle_events(&mut self, _: EventIterator<'_>) {
            assert!(STATE.with(|state| state.borrow().wait_started.is_none()));
            SyntheticClock::at(519_000, Some(400_110));
        }
    }

    #[test]
    fn calloop_observer_finishes_wait_before_callbacks_without_changing_dispatch() {
        let _clock = SyntheticClock::start();
        let turn = begin_turn(OperationContext::default(), true);
        let mut event_loop = calloop::EventLoop::<usize>::try_new().unwrap();
        event_loop
            .handle()
            .insert_source(ObservedSource(SlowLifecycle(None)), |_, _, count| {
                assert!(STATE.with(|state| state.borrow().wait_started.is_none()));
                let _callback = span(Operation::PointerButton);
                SyntheticClock::at(731_803, Some(500_000));
                *count += 1;
            })
            .unwrap();
        let mut count = 0;
        event_loop.dispatch(Duration::ZERO, &mut count).unwrap();
        drop(turn);
        let report = take().report();
        assert_eq!(count, 1);
        assert_eq!(report["dispatch_wait"].as_ref().unwrap().max_us, 0);
        assert_eq!(report["active_turn"].as_ref().unwrap().max_us, 730_803);
        assert_eq!(report["pointer_button"].as_ref().unwrap().max_us, 212_803);
        assert_eq!(report["wayland_io"].as_ref().unwrap().max_us, 516_000);
    }

    #[test]
    fn toolkit_input_and_hover_feed_the_continuous_recorder_without_selection() {
        seeddesk_test_seal::seal_test!();
        let mut window = super::super::headless::HeadlessMutator::open();
        let _clock = SyntheticClock::start();
        let turn = begin_turn(window.mutator.operation_context(), true);
        window.press_key(super::super::Keysym::a, Some("a"));
        window.click((1.0, 1.0));
        window.mutator.refresh_hover_marks();
        drop(turn);
        let report = take().report();
        assert!(report["key"].as_ref().unwrap().count > 0);
        assert!(report["key_release"].as_ref().unwrap().count > 0);
        assert!(report["pointer_button"].as_ref().unwrap().count > 0);
        assert!(report["hover"].as_ref().unwrap().count > 0);
        assert!(report["hit_test"].as_ref().unwrap().count > 0);
        assert!(report["transcript_ingest"].is_none());
    }

    #[test]
    fn early_exit_and_missing_cpu_remain_explicit_and_disabled_recording_is_empty() {
        let _clock = SyntheticClock::start();
        let turn = begin_turn(OperationContext::default(), true);
        begin_wait();
        SyntheticClock::at(2_000, None);
        // Poll error/EINTR did not deliver before_handle_events.
        finish_wait();
        let work = span(Operation::WorkspaceManagerPoll);
        SyntheticClock::at(502_000, None);
        drop(work);
        drop(turn);
        let report = take().report();
        let active = report["active_turn"].as_ref().unwrap();
        assert_eq!(active.max_us, 500_000);
        assert_eq!(active.cpu_count, 0);
        assert_eq!(active.worst.cpu_us, None);
        assert_eq!(report["dispatch_wait"].as_ref().unwrap().max_us, 1_000);
        let disabled = begin_turn(OperationContext::default(), false);
        drop(span(Operation::Draw));
        drop(disabled);
        assert!(take().0.iter().all(Option::is_none));
    }
}

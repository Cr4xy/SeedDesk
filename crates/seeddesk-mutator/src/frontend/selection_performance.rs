//! Always-on selection observations. No text, ranges or pointer coordinates
//! enter its reports. Its clocks start at client receipt, not at the device.

use seeddesk_core::application_performance_protocol::interactions::{
    InteractionBatch, InteractionContext, InteractionCounter as Counter,
    InteractionTiming as Timing, InteractionView,
};
use smithay_client_toolkit::reexports::protocols::wp::presentation_time::client::{
    wp_presentation::{self, WpPresentation},
    wp_presentation_feedback::{self, WpPresentationFeedback},
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};

use super::{ChatStatus, DragTarget, Mutator};

pub(super) const MAX_FEEDBACK: usize = 16;

/// wp_presentation's clock must explicitly match this clock before its
/// timestamp can be compared with client receipt. Failure is missing coverage.
pub(super) fn monotonic_us() -> u64 {
    u64::try_from(seeddesk_core::clock::measurement_monotonic().as_micros()).unwrap_or(u64::MAX)
}

#[derive(Clone)]
struct Update {
    first: u64,
    latest: u64,
    context: InteractionContext,
    latest_context: InteractionContext,
    gesture: u64,
}

struct Submitted {
    id: u64,
    update: Update,
    submitted: u64,
}

#[derive(Default)]
pub(super) struct SelectionPerformance {
    pub(super) presentation: Option<WpPresentation>,
    monotonic_presentation: bool,
    batch: InteractionBatch,
    motion: Option<Update>,
    pending: Option<Update>,
    callback: Option<Submitted>,
    feedback: Vec<Submitted>,
    next_id: u64,
    gesture: u64,
    last_turn: Option<(u64, InteractionContext)>,
    last_presented: Option<(u64, u64)>,
    // Local comparison only; never part of a performance payload.
    pub(super) pending_signature: Option<(u128, seeddesk_ui::text_edit::LineSelection)>,
}

impl SelectionPerformance {
    pub(super) fn new(presentation: Option<WpPresentation>) -> Self {
        Self {
            presentation,
            ..Default::default()
        }
    }

    pub(super) fn begin(&mut self, now: u64, context: InteractionContext) {
        self.gesture = self.gesture.wrapping_add(1);
        self.last_turn = Some((now, context));
        self.motion = None;
        self.abandon_pending();
        self.last_presented = None;
    }

    pub(super) fn end(&mut self, now: u64) {
        if let Some((last, context)) = self.last_turn.take() {
            self.batch
                .record(Timing::TurnGap, now.saturating_sub(last), &context);
        }
        self.motion = None;
        // The final changed update and already submitted frames still count.
    }

    pub(super) fn received(&mut self, now: u64, context: InteractionContext) {
        self.batch.count(Counter::Motions, 1);
        if let Some(motion) = &mut self.motion {
            motion.latest = now;
            motion.latest_context = context;
            self.batch.count(Counter::CoalescedMotions, 1);
        } else {
            self.motion = Some(Update {
                first: now,
                latest: now,
                latest_context: context.clone(),
                context,
                gesture: self.gesture,
            });
        }
    }

    pub(super) fn handled(&mut self, started: u64, now: u64, changed: bool) {
        let Some(motion) = self.motion.take() else {
            return;
        };
        self.batch.record(
            Timing::Processing,
            now.saturating_sub(started),
            &motion.context,
        );
        if !changed {
            return;
        }
        self.batch.count(Counter::ChangedUpdates, 1);
        if let Some(pending) = &mut self.pending {
            pending.latest = motion.latest;
            pending.latest_context = motion.latest_context;
            // Keep the first update's context: it is the one waiting longest.
        } else {
            self.pending = Some(motion);
        }
    }

    pub(super) fn abandon_pending(&mut self) {
        if self.pending.take().is_some() {
            self.batch.count(Counter::AbandonedUpdates, 1);
        }
        self.pending_signature = None;
    }

    pub(super) fn turn(&mut self, now: u64, context: Option<&InteractionContext>) {
        if let Some(context) = context {
            if let Some((last, previous_context)) = self.last_turn.replace((now, context.clone())) {
                self.batch
                    .record(Timing::TurnGap, now.saturating_sub(last), &previous_context);
            }
        } else {
            self.last_turn = None;
        }
    }

    pub(super) fn background_work(
        &mut self,
        started: u64,
        now: u64,
        context: Option<&InteractionContext>,
    ) {
        if let Some(context) = context {
            self.batch
                .record(Timing::BackgroundWork, now.saturating_sub(started), context);
        }
    }

    /// Call only after successful surface submission so failed draws keep pending work and age
    /// intact.
    pub(super) fn submitted(&mut self, paint_started: u64, now: u64) -> Option<u64> {
        let update = self.pending.take()?;
        self.pending_signature = None;
        self.batch.count(Counter::Submitted, 1);
        self.batch.record(
            Timing::Paint,
            now.saturating_sub(paint_started),
            &update.context,
        );
        self.batch.record(
            Timing::FirstInputToSubmit,
            now.saturating_sub(update.first),
            &update.context,
        );
        self.batch.record(
            Timing::LatestInputToSubmit,
            now.saturating_sub(update.latest),
            &update.latest_context,
        );
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        self.callback = Some(Submitted {
            id,
            update: update.clone(),
            submitted: now,
        });
        if self.presentation.is_none() || self.feedback.len() >= MAX_FEEDBACK {
            self.batch.count(Counter::FeedbackUnavailable, 1);
            return None;
        }
        self.feedback.push(Submitted {
            id,
            update,
            submitted: now,
        });
        Some(id)
    }

    pub(super) fn retire_frame_callback(&mut self) {
        // A replacement renderer's callback does not time the failed frame.
        // Presentation feedback remains independent and reports its own fate.
        self.callback = None;
    }

    pub(super) fn callback(&mut self, now: u64) {
        if let Some(frame) = self.callback.take() {
            self.batch.record(
                Timing::CallbackWait,
                now.saturating_sub(frame.submitted),
                &frame.update.context,
            );
        }
    }

    fn feedback(&mut self, id: u64, presented: Option<u64>, received: u64) {
        let Some(index) = self.feedback.iter().position(|frame| frame.id == id) else {
            return;
        };
        let frame = self.feedback.remove(index);
        let Some(presented) = presented else {
            self.batch.count(Counter::Discarded, 1);
            return;
        };
        if !self.monotonic_presentation || presented < frame.submitted || presented > received {
            self.batch.count(Counter::InvalidClock, 1);
            return;
        }
        self.batch.count(Counter::Presented, 1);
        let update = frame.update;
        self.batch.record(
            Timing::FirstInputToPresent,
            presented.saturating_sub(update.first),
            &update.context,
        );
        self.batch.record(
            Timing::LatestInputToPresent,
            presented.saturating_sub(update.latest),
            &update.latest_context,
        );
        self.batch.record(
            Timing::SubmitToPresent,
            presented - frame.submitted,
            &update.context,
        );
        self.batch.record(
            Timing::FeedbackDelivery,
            received - presented,
            &update.context,
        );
        // Only record gaps when an update was already queued at the prior presentation; ignore
        // reordered feedback.
        if let Some((gesture, previous)) = self.last_presented {
            if gesture == update.gesture && update.first <= previous && presented >= previous {
                self.batch.record(
                    Timing::PresentationGap,
                    presented - previous,
                    &update.context,
                );
            }
        }
        if self
            .last_presented
            .is_none_or(|(_, previous)| presented > previous)
        {
            self.last_presented = Some((update.gesture, presented));
        }
    }

    pub(super) fn take(&mut self, now: u64) -> InteractionBatch {
        // Include in-flight and pending updates so stalled frames are not hidden by survivorship
        // bias.
        let oldest = self
            .pending
            .iter()
            .chain(self.feedback.iter().map(|frame| &frame.update))
            .chain(self.callback.iter().map(|frame| &frame.update))
            .min_by_key(|update| update.first);
        if let Some(update) = oldest {
            self.batch.record(
                Timing::PendingAge,
                now.saturating_sub(update.first),
                &update.context,
            );
        }
        std::mem::take(&mut self.batch)
    }
}

impl Mutator {
    pub(super) fn selection_signature(
        &self,
    ) -> Option<(u128, seeddesk_ui::text_edit::LineSelection)> {
        if self.settings_open
            || self.manager_open
            || self.vm_screen_window.is_some()
            || self.wishlist.is_some()
            || self.test_jobs.is_some()
            || self.flake_hunt.is_some()
            || self.release_gate_open
            || self.chat_search.is_some()
        {
            return None;
        }
        let entry = self.chats.get(self.active_chat?)?;
        Some((
            u128::from_str_radix(entry.identity(), 16).ok()?,
            entry.chat.selection?,
        ))
    }

    pub(super) fn selection_context(&self) -> Option<InteractionContext> {
        if self
            .application_performance
            .as_ref()
            .is_none_or(|recorder| recorder.version() < 3)
        {
            return None;
        }
        if !matches!(self.pointer_drag, Some(DragTarget::Transcript(_))) {
            return None;
        }
        let chat = &self.chats.get(self.active_chat?)?.chat;
        Some(InteractionContext {
            build_id: crate::build_id().to_owned(),
            observed_unix_ms: super::now_unix_ms(),
            view: InteractionView::Conversation,
            logical_width: self.width,
            logical_height: self.height,
            scale_percent: (self.scale * 100.0).round().clamp(1.0, 1_600.0) as u32,
            refresh_millihertz: self.stall_monitor.window_refresh_millihertz(),
            items: u32::try_from(chat.messages.len())
                .unwrap_or(10_000_000)
                .min(10_000_000),
            updating: matches!(
                chat.status,
                ChatStatus::Waiting | ChatStatus::Streaming | ChatStatus::Connecting
            ),
        })
    }
}

impl Dispatch<WpPresentation, ()> for Mutator {
    fn event(
        state: &mut Self,
        _proxy: &WpPresentation,
        event: wp_presentation::Event,
        _data: &(),
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
        if let wp_presentation::Event::ClockId { clk_id } = event {
            state.selection_performance.monotonic_presentation =
                clk_id == libc::CLOCK_MONOTONIC as u32;
        }
    }
}

impl Dispatch<WpPresentationFeedback, u64> for Mutator {
    fn event(
        state: &mut Self,
        _proxy: &WpPresentationFeedback,
        event: wp_presentation_feedback::Event,
        id: &u64,
        _connection: &Connection,
        _queue_handle: &QueueHandle<Self>,
    ) {
        match event {
            wp_presentation_feedback::Event::Presented {
                tv_sec_hi,
                tv_sec_lo,
                tv_nsec,
                ..
            } => {
                let seconds = (u64::from(tv_sec_hi) << 32) | u64::from(tv_sec_lo);
                let presented = seconds
                    .checked_mul(1_000_000)
                    .and_then(|seconds| seconds.checked_add(u64::from(tv_nsec) / 1_000));
                if tv_nsec >= 1_000_000_000 || presented.is_none() {
                    state.selection_performance.monotonic_presentation = false;
                }
                state.selection_performance.feedback(
                    *id,
                    Some(presented.unwrap_or(0)),
                    monotonic_us(),
                );
            }
            wp_presentation_feedback::Event::Discarded => {
                state
                    .selection_performance
                    .feedback(*id, None, monotonic_us());
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> InteractionContext {
        InteractionContext {
            build_id: "a".repeat(40),
            observed_unix_ms: 1,
            view: InteractionView::Conversation,
            logical_width: 1920,
            logical_height: 1046,
            scale_percent: 200,
            refresh_millihertz: 144_000,
            items: 512,
            updating: true,
        }
    }

    fn changed(tracker: &mut SelectionPerformance, first: u64, latest: u64) {
        tracker.received(first, context());
        tracker.received(latest, context());
        tracker.handled(latest, latest + 10, true);
    }

    #[test]
    fn selection_pending_age_survives_release_and_batch_drain() {
        let mut tracker = SelectionPerformance::default();
        tracker.begin(1_000, context());
        changed(&mut tracker, 2_000, 3_000);
        changed(&mut tracker, 400_000, 401_000);
        tracker.end(402_000);
        let batch = tracker.take(500_000).report();
        assert_eq!(batch.timings["pending_age"].max_us, 498_000);
        assert_eq!(batch.counters["motions"], 4);
        assert_eq!(batch.counters["coalesced_motions"], 2);
        // No presentation provider: coverage is explicitly missing, not a
        // fabricated successful presentation at the frame callback.
        assert!(tracker.submitted(500_000, 502_000).is_none());
        tracker.callback(510_000);
        let batch = tracker.take(520_000).report();
        assert_eq!(batch.timings["first_input_to_submit"].max_us, 500_000);
        assert_eq!(batch.timings["latest_input_to_submit"].max_us, 101_000);
        assert_eq!(batch.timings["callback_wait"].max_us, 8_000);
        assert_eq!(batch.counters["feedback_unavailable"], 1);
        assert!(!batch.timings.contains_key("first_input_to_present"));
        assert!(!batch.timings.contains_key("pending_age"));
    }

    #[test]
    fn release_records_a_stall_in_the_final_dispatch_without_another_ui_turn() {
        let mut tracker = SelectionPerformance::default();
        tracker.begin(1_000, context());
        tracker.turn(2_000, Some(&context()));
        tracker.end(502_000);
        tracker.end(602_000);
        tracker.turn(702_000, None);
        let report = tracker.take(802_000).report();
        let gap = &report.timings["turn_gap"];
        assert_eq!((gap.count, gap.total_us, gap.max_us), (2, 501_000, 500_000));
        assert_eq!(gap.worst, context());
    }

    #[test]
    fn presentation_uses_display_timestamp_and_retains_delivery_delay() {
        let mut tracker = SelectionPerformance {
            monotonic_presentation: true,
            ..Default::default()
        };
        tracker.feedback.push(Submitted {
            id: 7,
            update: Update {
                first: 1_000,
                latest: 3_000,
                context: context(),
                latest_context: context(),
                gesture: 1,
            },
            submitted: 5_000,
        });
        tracker.feedback(7, Some(10_000), 510_000);
        let report = tracker.take(520_000).report();
        assert_eq!(report.timings["first_input_to_present"].max_us, 9_000);
        assert_eq!(report.timings["latest_input_to_present"].max_us, 7_000);
        assert_eq!(report.timings["feedback_delivery"].max_us, 500_000);
        assert_eq!(report.counters["presented"], 1);
    }

    #[test]
    fn discarded_and_incompatible_clock_feedback_never_count_as_presented() {
        let mut tracker = SelectionPerformance::default();
        for id in 1..=2 {
            tracker.feedback.push(Submitted {
                id,
                update: Update {
                    first: 1_000,
                    latest: 1_000,
                    context: context(),
                    latest_context: context(),
                    gesture: 1,
                },
                submitted: 2_000,
            });
        }
        tracker.feedback(1, None, 3_000);
        tracker.feedback(2, Some(3_000), 4_000);
        let report = tracker.take(5_000).report();
        assert_eq!(report.counters["discarded"], 1);
        assert_eq!(report.counters["invalid_clock"], 1);
        assert!(!report.timings.contains_key("first_input_to_present"));
    }

    #[test]
    fn new_gestures_abandon_unsent_updates_and_no_change_creates_no_frame() {
        let mut tracker = SelectionPerformance::default();
        tracker.begin(1_000, context());
        changed(&mut tracker, 2_000, 3_000);
        tracker.begin(4_000, context());
        tracker.received(5_000, context());
        tracker.handled(5_000, 5_010, false);
        assert!(tracker.submitted(6_000, 7_000).is_none());
        let report = tracker.take(8_000).report();
        assert_eq!(report.counters["abandoned_updates"], 1);
        assert_eq!(report.timings["processing"].count, 2);
        assert!(!report.timings.contains_key("first_input_to_submit"));
        assert!(!report.timings.contains_key("pending_age"));
    }

    #[test]
    fn coalescing_preserves_context_of_both_first_and_latest_input() {
        let mut tracker = SelectionPerformance::default();
        tracker.begin(1_000, context());
        tracker.received(2_000, context());
        let mut latest = context();
        latest.updating = false;
        latest.items = 513;
        tracker.received(3_000, latest.clone());
        tracker.handled(3_000, 3_010, true);
        tracker.submitted(4_000, 5_000);
        let report = tracker.take(6_000).report();
        assert_eq!(report.timings["first_input_to_submit"].worst, context());
        assert_eq!(report.timings["latest_input_to_submit"].worst, latest);
    }

    #[test]
    fn presentation_gaps_exclude_stationary_pauses_and_separate_gestures() {
        let mut tracker = SelectionPerformance {
            monotonic_presentation: true,
            ..Default::default()
        };
        for (id, first, submitted, presented, gesture) in [
            (1, 100, 200, 1_000, 1),
            (2, 500, 1_500, 5_000, 1),
            (3, 10_000, 11_000, 12_000, 1),
            (4, 11_500, 13_000, 14_000, 2),
        ] {
            tracker.feedback.push(Submitted {
                id,
                update: Update {
                    first,
                    latest: first,
                    context: context(),
                    latest_context: context(),
                    gesture,
                },
                submitted,
            });
            tracker.feedback(id, Some(presented), presented + 100);
        }
        let report = tracker.take(15_000).report();
        assert_eq!(report.timings["presentation_gap"].count, 1);
        assert_eq!(report.timings["presentation_gap"].max_us, 4_000);
    }
}

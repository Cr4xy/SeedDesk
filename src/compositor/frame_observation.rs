//! Output-owned completion of the exact composition submitted to a renderer.
//!
//! Issuing a token is not completion. Only the KMS flip handler or the sealed
//! software renderer after sync and readback may complete one. Dropping it on
//! an empty frame, queue error or abandoned flip publishes nothing.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::desktop_observation::{
    ObservedComposition, ObservedFrameCompletion, ObservedFrameCompletionKind,
    ObservedOutputRendering,
};

static NEXT_INCARNATION: AtomicU64 = AtomicU64::new(1);

fn next_incarnation() -> u64 {
    NEXT_INCARNATION
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
            value.checked_add(1)
        })
        .expect("output observation incarnations exhausted")
}

/// Only the output owner can issue a token for its current render lifetime.
#[derive(Debug)]
pub(super) struct FrameObservationToken {
    incarnation: u64,
    submission: u64,
    composition: ObservedComposition,
}

#[cfg(test)]
impl FrameObservationToken {
    /// Lets a software frame retain the same identity as its pending token,
    /// without granting another way to construct or complete that token.
    pub(super) fn identity(&self) -> (u64, u64) {
        (self.incarnation, self.submission)
    }
}

#[derive(Debug)]
pub(super) struct OutputFrameObservation {
    incarnation: u64,
    next_submission: u64,
    completed: Option<ObservedFrameCompletion>,
}

impl Default for OutputFrameObservation {
    fn default() -> Self {
        Self {
            incarnation: next_incarnation(),
            next_submission: 0,
            completed: None,
        }
    }
}

impl OutputFrameObservation {
    pub(super) fn begin(&mut self, composition: ObservedComposition) -> FrameObservationToken {
        self.next_submission = self
            .next_submission
            .checked_add(1)
            .expect("output submission observation exhausted");
        FrameObservationToken {
            incarnation: self.incarnation,
            submission: self.next_submission,
            composition,
        }
    }

    /// Retains only completion in this lifetime, in submission order. A late
    /// completion cannot roll an observer back to an older scene or output.
    pub(super) fn complete(
        &mut self,
        token: FrameObservationToken,
        completion: ObservedFrameCompletionKind,
    ) -> bool {
        if token.incarnation != self.incarnation
            || self
                .completed
                .as_ref()
                .is_some_and(|previous| previous.submission >= token.submission)
        {
            return false;
        }
        self.completed = Some(ObservedFrameCompletion {
            submission: token.submission,
            composition: token.composition,
            completion,
        });
        true
    }

    /// Resource release and reconfiguration retire previous completion, even
    /// if the same connector name and CRTC are used when drawing resumes.
    pub(super) fn invalidate(&mut self) {
        *self = Self::default();
    }

    pub(super) fn observe(&self) -> ObservedOutputRendering {
        ObservedOutputRendering {
            incarnation: self.incarnation,
            completed: self.completed.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_observation::{
        ObservedInputEvent, ObservedInputGeneration, ObservedInputKind, ObservedInputWatermark,
    };
    use crate::input_thread::InputConsumption;
    use crate::model::Point;

    fn composition(revision: u64) -> ObservedComposition {
        ObservedComposition {
            state_revision: revision,
            scene_revision: revision,
            pointer: Point { x: 41.5, y: 27.0 },
            dispatched_pointer: Point { x: 40.0, y: 27.0 },
            generation_motion_pending: true,
            consumed_input: None,
        }
    }

    fn scanout(raw_sequence: Option<u32>) -> ObservedFrameCompletionKind {
        ObservedFrameCompletionKind::Scanout {
            sequence: 17,
            device: 226,
            connector: 41,
            crtc: 7,
            raw_sequence,
        }
    }

    fn input_event(serial: u64, kind: ObservedInputKind) -> ObservedInputEvent {
        ObservedInputEvent {
            source_epoch: 7,
            serial,
            device_incarnation: 3,
            device_serial: serial,
            kernel_device: Some(123),
            kernel_input_id: Some(456),
            source_micros: (kind != ObservedInputKind::DeviceAdded).then_some(serial * 1000),
            kind,
        }
    }

    fn input_source() -> InputConsumption {
        let mut input = InputConsumption::default();
        assert_eq!(
            input.receive(input_event(1, ObservedInputKind::DeviceAdded)),
            Some(1)
        );
        input.routed(1, ObservedInputGeneration::NotRequired);
        input
    }

    fn sampled_input(revision: u64, input: &InputConsumption) -> ObservedComposition {
        ObservedComposition {
            consumed_input: input.watermark(),
            ..composition(revision)
        }
    }

    fn prefix(serial: u64) -> Option<ObservedInputWatermark> {
        Some(ObservedInputWatermark {
            source_epoch: 7,
            serial,
        })
    }

    #[test]
    fn later_routing_cannot_cross_deferred_input_or_relabel_an_earlier_frame() {
        let mut input = input_source();
        let mut output = OutputFrameObservation::default();
        assert_eq!(
            input.receive(input_event(2, ObservedInputKind::PointerMotion)),
            Some(2)
        );
        input.queue_motion(2);
        input.routed_motion(true);
        let request = input.begin_generation();
        assert_eq!(
            input.receive(input_event(3, ObservedInputKind::Key)),
            Some(3)
        );
        input.routed(3, ObservedInputGeneration::NotRequired);
        assert_eq!(input.watermark(), prefix(1));
        let before_consumption = output.begin(sampled_input(1, &input));

        input.finish_generation(request, true);
        assert_eq!(input.watermark(), prefix(3));
        // The old frame completes after consumption, but sampled the earlier
        // prefix. The live ledger cannot retroactively certify its pixels.
        assert!(output.complete(before_consumption, scanout(Some(10))));
        assert_eq!(
            output
                .observe()
                .completed
                .unwrap()
                .composition
                .consumed_input,
            prefix(1)
        );
        let after_consumption = output.begin(sampled_input(2, &input));
        assert_eq!(
            output
                .observe()
                .completed
                .unwrap()
                .composition
                .consumed_input,
            prefix(1)
        );
        assert!(output.complete(after_consumption, scanout(Some(11))));
        assert_eq!(
            output
                .observe()
                .completed
                .unwrap()
                .composition
                .consumed_input,
            prefix(3)
        );
    }

    #[test]
    fn failed_or_lost_input_does_not_become_a_completed_prefix() {
        for lost in [false, true] {
            let mut input = input_source();
            if !lost {
                assert_eq!(
                    input.receive(input_event(2, ObservedInputKind::PointerMotion)),
                    Some(2)
                );
                input.queue_motion(2);
                input.routed_motion(true);
                let request = input.begin_generation();
                input.finish_generation(request, false);
            }
            let received = input.receive(input_event(3, ObservedInputKind::Key));
            assert_eq!(received, (!lost).then_some(3));
            if let Some(serial) = received {
                input.routed(serial, ObservedInputGeneration::NotRequired);
            }
            let mut output = OutputFrameObservation::default();
            let frame = output.begin(sampled_input(50, &input));
            assert!(output.complete(frame, scanout(Some(12))));
            assert_eq!(
                output
                    .observe()
                    .completed
                    .unwrap()
                    .composition
                    .consumed_input,
                if lost { None } else { prefix(1) }
            );
        }
    }

    #[test]
    fn a_delayed_observer_retains_consumption_across_unrelated_scene_updates() {
        let mut input = input_source();
        assert_eq!(
            input.receive(input_event(2, ObservedInputKind::Key)),
            Some(2)
        );
        input.routed(2, ObservedInputGeneration::Applied);
        let mut output = OutputFrameObservation::default();
        // The observer misses the target's first scene and every intermediate
        // scene. Every newer render keeps the real consumed prefix even when
        // the adopted scene is already another revision ahead of completion.
        let mut current_scene = 1;
        for _ in 0..20 {
            let frame = output.begin(sampled_input(current_scene, &input));
            current_scene += 1;
            assert!(output.complete(frame, scanout(None)));
        }
        let last = output.observe().completed.unwrap();
        assert_eq!(last.composition.scene_revision + 1, current_scene);
        assert_eq!(last.composition.consumed_input, prefix(2));
        assert_eq!(last.submission, 20);
    }

    #[test]
    fn a_queued_or_dropped_frame_never_claims_completion() {
        let mut output = OutputFrameObservation::default();
        let delayed = output.begin(composition(1));
        assert_eq!(delayed.identity(), (output.observe().incarnation, 1));
        assert!(output.observe().completed.is_none());
        let _ = output.begin(composition(2)); // A queue refusal or empty render.
        assert!(output.observe().completed.is_none());
        assert!(output.complete(delayed, scanout(Some(8))));
        let completed = output.observe().completed.unwrap();
        assert_eq!(completed.submission, 1);
        assert_eq!(completed.composition, composition(1));
        assert_eq!(completed.completion, scanout(Some(8)));
    }

    #[test]
    fn a_later_scene_or_pointer_never_relabels_an_in_flight_frame() {
        let mut output = OutputFrameObservation::default();
        let old = output.begin(composition(1));
        let mut new = composition(2);
        new.pointer.x = 90.0;
        new.dispatched_pointer = new.pointer;
        new.generation_motion_pending = false;
        let next = output.begin(new);
        assert!(output.complete(old, scanout(Some(19))));
        assert_eq!(
            output.observe().completed.unwrap().composition,
            composition(1)
        );
        assert!(output.complete(next, scanout(None)));
        assert_eq!(output.observe().completed.unwrap().composition, new);
    }

    #[test]
    fn reordered_or_foreign_completions_cannot_replace_the_latest_frame() {
        let mut output = OutputFrameObservation::default();
        let old = output.begin(composition(1));
        let newest = output.begin(composition(2));
        assert!(output.complete(newest, scanout(Some(20))));
        assert!(!output.complete(old, scanout(Some(21))));
        let mut other = OutputFrameObservation::default();
        assert!(!output.complete(other.begin(composition(3)), scanout(Some(22))));
        assert_eq!(
            output.observe().completed.unwrap().composition,
            composition(2)
        );
    }

    #[test]
    fn release_retires_completed_and_abandoned_frames_before_reuse() {
        let mut output = OutputFrameObservation::default();
        let old_incarnation = output.observe().incarnation;
        let shown = output.begin(composition(1));
        assert!(output.complete(shown, scanout(Some(23))));
        let abandoned = output.begin(composition(2));
        output.invalidate();
        assert_ne!(output.observe().incarnation, old_incarnation);
        assert!(output.observe().completed.is_none());
        assert!(!output.complete(abandoned, scanout(Some(24))));
        let resumed = output.begin(composition(3));
        assert!(output.complete(resumed, scanout(Some(0))));
        assert_eq!(
            output.observe().completed.unwrap().composition,
            composition(3)
        );
    }

    #[test]
    fn software_readback_does_not_supply_a_kernel_scanout_identity() {
        let mut output = OutputFrameObservation::default();
        let token = output.begin(composition(1));
        assert!(output.complete(token, ObservedFrameCompletionKind::Readback));
        assert_eq!(
            output.observe().completed.unwrap().completion,
            ObservedFrameCompletionKind::Readback
        );
    }
}

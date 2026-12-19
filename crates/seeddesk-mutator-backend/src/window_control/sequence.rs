//! Provider-neutral composition of existing, window-scoped broker operations.

use super::*;
use seeddesk_core::window_access::{
    WindowGeometry, WindowInput, WindowInputDelivery, WindowInputUnit,
};
use serde::{Deserialize, Serialize};

pub const MAX_STEPS: usize = 16;
pub const MAX_OBSERVE_MS: u64 = 5_000;
const SEQUENCE_BUDGET: Duration = Duration::from_secs(30);
const SAMPLE_INTERVAL: Duration = Duration::from_millis(100);
#[cfg(any(test, feature = "test-support", feature = "fault-injection"))]
#[path = "sequence_checkpoint.rs"]
mod checkpoint;
/// The whole sequence waits on the broker and a real application, either of
/// which may stop answering.
const WINDOW_SEQUENCE: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.window_sequence");

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WindowControlRequest {
    Primitive(WindowOperation),
    Sequence(WindowSequence),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowSequence {
    pub window: u64,
    pub geometry: WindowGeometry,
    pub steps: Vec<WindowStep>,
    #[serde(default)]
    pub observe_timeout_ms: u64,
    #[cfg(any(test, feature = "test-support", feature = "fault-injection"))]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fault_checkpoint: Option<checkpoint::Request>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WindowStep {
    KeyChord { codes: Vec<u32> },
    Click { x: u32, y: u32, button: u32 },
    Text { text: String },
}

impl WindowStep {
    fn operation(&self, sequence: &WindowSequence) -> WindowOperation {
        let events = match self {
            Self::KeyChord { codes } => codes
                .iter()
                .map(|code| WindowInput::Key {
                    code: *code,
                    pressed: true,
                })
                .chain(codes.iter().rev().map(|code| WindowInput::Key {
                    code: *code,
                    pressed: false,
                }))
                .collect(),
            Self::Click { x, y, button } => vec![
                WindowInput::Motion { x: *x, y: *y },
                WindowInput::Button {
                    button: *button,
                    pressed: true,
                },
                WindowInput::Button {
                    button: *button,
                    pressed: false,
                },
            ],
            Self::Text { text } => {
                return WindowOperation::TypeText {
                    window: sequence.window,
                    geometry: sequence.geometry,
                    text: text.clone(),
                }
            }
        };
        WindowOperation::Input {
            window: sequence.window,
            geometry: sequence.geometry,
            events,
        }
    }
}

impl WindowSequence {
    pub fn validate(&self) -> Result<()> {
        #[cfg(any(test, feature = "test-support", feature = "fault-injection"))]
        if let Some(request) = &self.fault_checkpoint {
            request.validate()?;
            ensure!(
                self.steps.is_empty() && self.observe_timeout_ms > 0,
                "A window checkpoint requires an observation-only sequence."
            );
        }
        ensure!(
            self.steps.len() <= MAX_STEPS,
            "A window sequence may contain at most 16 steps."
        );
        ensure!(
            self.observe_timeout_ms <= MAX_OBSERVE_MS,
            "A window observation may wait at most 5 seconds."
        );
        // Validate the complete shape, even for an observation-only request.
        WindowOperation::TypeText {
            window: self.window,
            geometry: self.geometry,
            text: String::new(),
        }
        .validate()?;
        ensure!(
            self.geometry.epoch != 0,
            "Take a fresh snapshot before starting a sequence."
        );
        for step in &self.steps {
            if let WindowStep::KeyChord { codes } = step {
                ensure!(
                    !codes.is_empty() && codes.len() <= 8,
                    "A chord must contain between 1 and 8 key codes."
                );
                ensure!(
                    codes
                        .iter()
                        .collect::<std::collections::BTreeSet<_>>()
                        .len()
                        == codes.len(),
                    "A chord must not repeat a key code."
                );
            }
            step.operation(self).validate()?;
        }
        Ok(())
    }

    fn check_state(&self, reply: &WindowSessionReply, step: Option<&WindowStep>) -> Result<()> {
        ensure!(
            reply.error.is_none(),
            "{}",
            reply.error.as_deref().unwrap_or_default()
        );
        ensure!(
            reply.state.phase == "active",
            "Window control is no longer active. Check status before continuing."
        );
        let window = reply
            .state
            .windows
            .iter()
            .find(|window| window.window == self.window)
            .context("The target window is no longer shared. Check status before continuing.")?;
        ensure!(window.geometry == self.geometry, "The shared window changed size or control changed. Take a fresh snapshot before continuing.");
        ensure!(
            reply.state.held_keys.is_empty() && reply.state.held_buttons.is_empty(),
            "Release held input before starting or continuing a sequence."
        );
        let ready = match step {
            Some(WindowStep::KeyChord { .. }) => window.input.keyboard,
            Some(WindowStep::Click { .. }) => window.input.pointer,
            Some(WindowStep::Text { .. }) => window.input.text,
            None => true,
        };
        ensure!(ready, "The input device needed by the next step is not ready. Check status before continuing.");
        Ok(())
    }
}

/// A bounded serial runner. The transport still checks the person's grant on
/// every operation; the caller's fence also catches stop followed by a new grant.
fn run_sequence(
    sequence: &WindowSequence,
    mut exchange: impl FnMut(WindowOperation) -> Result<WindowSessionReply>,
    fence: impl Fn() -> Result<()>,
) -> VmPortalReply {
    run_sequence_observed(sequence, &mut exchange, fence, |baseline, deadline| {
        #[cfg(any(test, feature = "test-support", feature = "fault-injection"))]
        checkpoint::after_baseline(sequence, baseline, deadline)?;
        #[cfg(not(any(test, feature = "test-support", feature = "fault-injection")))]
        let _ = (baseline, deadline);
        Ok(())
    })
}

fn run_sequence_observed(
    sequence: &WindowSequence,
    mut exchange: impl FnMut(WindowOperation) -> Result<WindowSessionReply>,
    fence: impl Fn() -> Result<()>,
    mut after_baseline: impl FnMut(&WindowSessionStatus, Instant) -> Result<()>,
) -> VmPortalReply {
    let deadline = WINDOW_SEQUENCE.deadline(SEQUENCE_BUDGET);
    let mut receipts: Vec<WindowInputDelivery> = Vec::new();
    let mut attempted_step = None;
    let mut delivery = None;
    let mut last = None;
    let mut observation = "unavailable";
    let mut samples = 0;
    let mut changed = None;
    let mut baseline = None;
    #[cfg(any(test, feature = "test-support", feature = "fault-injection"))]
    let mut baseline_state = None;
    #[cfg(not(any(test, feature = "test-support", feature = "fault-injection")))]
    let _ = &mut after_baseline;
    let mut observe_started = None;
    let mut delivery_unknown = false;
    let result = (|| -> Result<()> {
        sequence.validate()?;
        let mut call = |operation| -> Result<WindowSessionReply> {
            fence()?;
            ensure!(!WINDOW_SEQUENCE.expired(deadline), "The window sequence reached its time limit. Observe before continuing; do not repeat it automatically.");
            exchange(operation)
        };
        for (index, step) in sequence.steps.iter().enumerate() {
            attempted_step = Some(index);
            let status = call(WindowOperation::Status)?;
            sequence.check_state(&status, Some(step))?;
            if index + 1 == sequence.steps.len() && sequence.observe_timeout_ms > 0 {
                let reply = call(WindowOperation::Snapshot {
                    window: sequence.window,
                })?;
                sequence.check_state(&reply, Some(step))?;
                ensure!(
                    reply.captured == Some(sequence.window),
                    "The snapshot did not capture the requested window."
                );
                #[cfg(any(test, feature = "test-support", feature = "fault-injection"))]
                {
                    baseline_state = Some(reply.state.clone());
                }
                baseline = Some(
                    reply
                        .image_png_base64
                        .context("The snapshot contained no image.")?,
                );
            }
            let operation = step.operation(sequence);
            let (unit, requested) = match &operation {
                WindowOperation::Input { events, .. } => (WindowInputUnit::Events, events.len()),
                WindowOperation::TypeText { text, .. } => {
                    (WindowInputUnit::Characters, text.chars().count())
                }
                _ => unreachable!(),
            };
            let reply = call(operation)?;
            delivery = reply.delivery.clone();
            ensure!(
                reply.error.is_none(),
                "{}",
                reply.error.as_deref().unwrap_or_default()
            );
            let receipt = delivery.as_ref().context(WindowDeliveryUnknown)?;
            ensure!(receipt.complete && receipt.unit == unit && receipt.requested == requested && receipt.completed == requested,
                "Only part of the input was confirmed. Observe before continuing; do not repeat this sequence automatically.");
            receipts.push(receipt.clone());
            delivery = None;
            fence()?;
            sequence.check_state(&reply, None)?;
        }
        attempted_step = None;
        if sequence.steps.is_empty() && sequence.observe_timeout_ms > 0 {
            let reply = call(WindowOperation::Snapshot {
                window: sequence.window,
            })?;
            sequence.check_state(&reply, None)?;
            ensure!(
                reply.captured == Some(sequence.window),
                "The snapshot did not capture the requested window."
            );
            #[cfg(any(test, feature = "test-support", feature = "fault-injection"))]
            {
                baseline_state = Some(reply.state.clone());
            }
            baseline = Some(
                reply
                    .image_png_base64
                    .context("The snapshot contained no image.")?,
            );
        }
        #[cfg(any(test, feature = "test-support", feature = "fault-injection"))]
        if let Some(state) = &baseline_state {
            after_baseline(state, deadline)?;
            fence()?;
        }
        // The observation window the caller asked for is behaviour time.
        let observing = seeddesk_core::clock::behaviour();
        observe_started = Some(observing);
        let observe_deadline = observing + Duration::from_millis(sequence.observe_timeout_ms);
        loop {
            if samples > 0 && seeddesk_core::clock::behaviour() >= observe_deadline {
                // Sleeping can reach the deadline. Recheck the grant before
                // returning the last image, without starting a late capture.
                let status = call(WindowOperation::Status)?;
                sequence.check_state(&status, None)?;
                observation = "timed_out";
                break;
            }
            let reply = call(WindowOperation::Snapshot {
                window: sequence.window,
            })?;
            sequence.check_state(&reply, None)?;
            ensure!(
                reply.captured == Some(sequence.window),
                "The snapshot did not capture the requested window."
            );
            let png = reply
                .image_png_base64
                .as_ref()
                .context("The snapshot contained no image.")?;
            samples += 1;
            changed = baseline.as_ref().map(|before| before != png);
            last = Some(reply);
            if baseline.is_none() {
                observation = "immediate";
                break;
            }
            if changed == Some(true) {
                observation = "changed";
                break;
            }
            if seeddesk_core::clock::behaviour() >= observe_deadline {
                observation = "timed_out";
                break;
            }
            #[allow(clippy::disallowed_methods)]
            // sleep: exempt a window's pixels changing is announced to no one; they are
            // sampled again after the sample interval
            let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(
                observe_deadline
                    .saturating_duration_since(seeddesk_core::clock::behaviour())
                    .min(SAMPLE_INTERVAL),
            ));
        }
        fence()?;
        Ok(())
    })();
    let (outcome, summary) = match result {
        Ok(()) => (
            VmPortalOutcome::Ok,
            "Window sequence finished. Inspect the image to determine the application outcome."
                .to_owned(),
        ),
        Err(error) => {
            delivery_unknown = error.is::<WindowDeliveryUnknown>();
            // Never return an old capture after pause, resize, stop, or uncertainty.
            last = None;
            observation = "interrupted";
            (
                if receipts.is_empty()
                    && delivery.as_ref().is_none_or(|d| d.completed == 0)
                    && !error.is::<WindowDeliveryUnknown>()
                {
                    VmPortalOutcome::Refused
                } else {
                    VmPortalOutcome::Failed
                },
                format!("Window sequence stopped: {error:#}"),
            )
        }
    };
    let mut answer = VmPortalReply::new(
        outcome,
        summary,
        json!({
            "tool": "window_control", "operation": "sequence",
            "requested_steps": sequence.steps.len(), "completed_steps": receipts.len(),
            "attempted_step": attempted_step, "receipts": receipts, "delivery": delivery,
            "delivery_unknown": delivery_unknown,
            "observation": {"status": observation, "changed": changed,
                "samples": samples, "timeout_ms": sequence.observe_timeout_ms,
                "elapsed_ms": observe_started.map(|at| seeddesk_core::clock::behaviour_since(at).as_millis() as u64)},
            "state": last.as_ref().map(|reply| &reply.state),
            "captured": last.as_ref().and_then(|reply| reply.captured),
        }),
    );
    if let Some(png) = last.and_then(|reply| reply.image_png_base64) {
        answer = answer.with_image(png);
    }
    answer
}

impl WindowGateway {
    pub fn answer_control(&self, request: &WindowControlRequest) -> VmPortalReply {
        let started_ns = seeddesk_core::window_access::timing::now_ns();
        let mut reply = self.answer_control_measured(request);
        reply.data["gateway_timing"] = json!({
            "started_ns": started_ns,
            "finished_ns": seeddesk_core::window_access::timing::now_ns(),
        });
        reply
    }

    fn answer_control_measured(&self, request: &WindowControlRequest) -> VmPortalReply {
        // Status and release stay available while a sequence is running.
        if let WindowControlRequest::Primitive(WindowOperation::Status | WindowOperation::Release) =
            request
        {
            let WindowControlRequest::Primitive(request) = request else {
                unreachable!()
            };
            return self.answer(request);
        }
        let Ok(_operation) = self.operation.try_lock() else {
            let data = match request {
                WindowControlRequest::Sequence(sequence) => json!({
                    "tool": "window_control", "operation": "sequence",
                    "requested_steps": sequence.steps.len(), "completed_steps": 0,
                    "attempted_step": null, "receipts": [], "delivery": null,
                    "delivery_unknown": false, "observation": {"status": "interrupted"},
                    "state": null, "captured": null,
                }),
                WindowControlRequest::Primitive(_) => {
                    json!({"tool": "window_control", "delivery_unknown": false})
                }
            };
            return VmPortalReply::new(
                VmPortalOutcome::Refused,
                "Window control is busy. Wait for the current operation to finish.",
                data,
            );
        };
        match request {
            WindowControlRequest::Primitive(request) => self.answer(request),
            WindowControlRequest::Sequence(sequence) => {
                let revocation = self.revocation.load(Ordering::SeqCst);
                run_sequence(
                    sequence,
                    |request| self.request(WindowSessionCommand::Operate { request }),
                    || {
                        ensure!(!self.revoked.load(Ordering::SeqCst) && self.revocation.load(Ordering::SeqCst) == revocation,
                        "Window control was stopped. Observe again before starting any new sequence.");
                        Ok(())
                    },
                )
            }
        }
    }
}

#[cfg(test)]
#[path = "sequence_tests.rs"]
mod tests;

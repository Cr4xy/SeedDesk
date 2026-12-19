//! Credentialed request revalidation and central operation dispatch.

use std::time::{Duration, Instant};

use anyhow::{ensure, Result};
use serde_json::json;

use super::guest::Guest;
use super::operations::apps::close_application;
use super::operations::apps::launch_application;
use super::operations::diagnostics::guest_diagnostics;
use super::operations::diagnostics::guest_exec;
use super::operations::exchange::clipboard_read;
use super::operations::exchange::clipboard_write;
use super::operations::exchange::fixture_download;
use super::operations::exchange::fixture_upload;
use super::operations::inspection::{
    click_ui, inspect_ui_at, inventory_ui, wait_for_ui, wait_for_ui_inventory, InventorySelector,
};
use super::operations::keyboard::interruptible_input_wait;
use super::operations::keyboard::key_chord;
use super::operations::keyboard::keyboard_sequence;
use super::operations::keyboard::press_key;
use super::operations::keyboard::type_text;
use super::operations::lifecycle::restart_guest;
use super::operations::lifecycle::restart_seeddesk;
use super::operations::media::capture_audio;
use super::operations::media::capture_frames;
use super::operations::observation::measure_fps;
use super::operations::observation::observe_windows;
use super::operations::observation::wait_for_observation;
use super::operations::pointer::click;
use super::operations::pointer::pointer_button;
use super::operations::pointer::pointer_fields;
use super::operations::pointer::scroll;
use super::operations::touch::touch;
use super::operations::touch::touchpad_gesture;
pub(super) use crate::vm_bridge::validate_clipboard_mimes;
use crate::vm_bridge::{VmPortalOutcome, VmPortalReply, VmToolRequest};

/// Cancellation boundaries: lease flag (human-authority) stops the whole worker, while call flag
/// and `VM_EXPERIMENT_BUDGET` replay deadline only stop the current operation at coherent safe
/// boundaries.
pub(super) const VM_EXPERIMENT_BUDGET: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.vm_experiment_budget");

#[derive(Clone, Copy)]
pub(super) struct VmRequestStop<'a> {
    pub(super) lease: &'a std::sync::atomic::AtomicBool,
    pub(super) call: Option<&'a std::sync::atomic::AtomicBool>,
    pub(super) deadline: Option<Instant>,
}

impl VmRequestStop<'_> {
    pub(super) fn stopped(self) -> bool {
        use std::sync::atomic::Ordering;
        self.lease.load(Ordering::Acquire)
            || self.call.is_some_and(|call| call.load(Ordering::Acquire))
            || self
                .deadline
                .is_some_and(|deadline| VM_EXPERIMENT_BUDGET.expired(deadline))
    }

    pub(super) fn ensure_running(self, context: &str) -> Result<()> {
        ensure!(
            self.deadline
                .is_none_or(|deadline| !VM_EXPERIMENT_BUDGET.expired(deadline)),
            "the experiment reached its execution deadline {context}"
        );
        ensure!(!self.stopped(), "the VM call was cancelled {context}");
        Ok(())
    }
}

/// Revalidate deserialized requests from the provider peer via the shared MCP validation contract
/// so bypassing the bridge cannot enlarge durations, payloads, or paths.
pub(super) fn validate_exchange_request(request: &VmToolRequest) -> Result<()> {
    request.validate()
}

pub(super) fn execute_vm_request(
    guest: &mut Guest,
    request: &VmToolRequest,
    stop: &VmRequestStop<'_>,
) -> Result<VmPortalReply> {
    validate_exchange_request(request)?;
    match request {
        VmToolRequest::WindowControl { .. } | VmToolRequest::AppCall { .. } => {
            anyhow::bail!("Host window control cannot enter a guest worker.")
        }
        VmToolRequest::CompareExperiments { base, candidate, base_revision, candidate_revision } => Ok(VmPortalReply::new(VmPortalOutcome::Ok, "The replay fixtures, profiles and coverage are comparable. Both results remain diagnostic.", crate::vm_experiment::compare(base, candidate, base_revision, candidate_revision)?)),
        VmToolRequest::StartInteractionCapture { spec } => guest.arm_interaction(spec),
        VmToolRequest::FinishInteractionCapture => guest.finish_interaction(stop),
        VmToolRequest::CancelInteractionCapture => { guest.cancel_interaction(); Ok(VmPortalReply::new(VmPortalOutcome::Ok, "Interaction capture stopped and its worker was joined.", json!({"capture":"cancelled"}))) }
        VmToolRequest::RunExperiment { experiment, revision_oid } => super::operations::experiment::run_experiment(guest, experiment, revision_oid, stop),
        VmToolRequest::ExportExperiment { experiment } => Ok(VmPortalReply::new(VmPortalOutcome::Ok, "Save this portable experiment document in the worktree. Its export can be registered in the existing scenario graph.", experiment.export()?)),
        VmToolRequest::Status => Ok(VmPortalReply::new(
            VmPortalOutcome::Ok,
            format!(
                "This chat's VM is ready. {} application(s) can be launched in it.",
                guest.applications.len()
            ),
            json!({
                "phase": "ready",
                "desktop": if guest.desktop_ready { "ready" } else { "failed" },
                "desktop_failure": guest.desktop_failure,
                "revision_oid": guest.revision_oid,
                "accepted": guest.accepted,
                "profile": guest.profile.wire(),
                "devices": {
                    "touchscreen": guest.touchscreen_available,
                    "touchpad": guest.touchpad_available,
                    "guest_output_audio": guest.audio_output_available,
                    "absolute_pointer": true,
                    "relative_pointer": guest.relative_pointer_available,
                    "stylus": false,
                },
                "source_root": guest.source_root,
                "pointer": pointer_fields(guest),
                "pointer_held": guest.pointer_held,
                "pointer_spaces": guest.pointer_spaces_fields(),
                "viewport": {"width": guest.viewport.0, "height": guest.viewport.1},
                "applications": guest.applications.keys().collect::<Vec<_>>(),
            }),
        )),
        VmToolRequest::Snapshot { output } => guest.snapshot_reply(
            *output,
            format!("Guest output {output} right now."),
            json!({}),
        ),
        VmToolRequest::WaitAndSnapshot { wait_ms, output } => {
            interruptible_input_wait(Duration::from_millis(*wait_ms), Some(stop))?;
            guest.snapshot_reply(
                *output,
                format!("Guest output {output} after letting it settle for {wait_ms} ms."),
                json!({"waited_ms": wait_ms}),
            )
        }
        VmToolRequest::CaptureFrames {
            duration_ms,
            fps,
            output,
        } => capture_frames(guest, *duration_ms, *fps, *output, stop),
        VmToolRequest::CaptureAudio { duration_ms } => capture_audio(guest, *duration_ms, stop),
        VmToolRequest::StartScreenRecording {
            duration_ms,
            frames_per_second,
            output,
        } => guest.arm_screen_recording(*duration_ms, *frames_per_second, *output),
        VmToolRequest::FinishScreenRecording => guest.finish_screen_recording(),
        VmToolRequest::MoveMouse {
            output,
            x,
            y,
            duration_ms,
            steps,
        } => guest.move_pointer(*output, *x, *y, *duration_ms, *steps, stop),
        VmToolRequest::MoveMouseBy {
            dx,
            dy,
            duration_ms,
            steps,
        } => guest.move_pointer_by(*dx, *dy, *duration_ms, *steps, stop),
        VmToolRequest::Click {
            output,
            x,
            y,
            button,
            count,
        } => click(guest, *output, *x, *y, *button, *count, stop),
        VmToolRequest::Scroll {
            output,
            x,
            y,
            horizontal,
            vertical,
        } => scroll(guest, *output, *x, *y, *horizontal, *vertical, stop),
        VmToolRequest::TypeText { text } => type_text(guest, text, stop),
        VmToolRequest::PressKey { key, times } => press_key(guest, key, *times, stop),
        VmToolRequest::KeyChord { keys } => key_chord(guest, keys, stop),
        VmToolRequest::KeyboardSequence { steps } => keyboard_sequence(guest, steps, stop),
        VmToolRequest::PointerButton { button, pressed } => {
            pointer_button(guest, *button, *pressed, stop)
        }
        VmToolRequest::ClipboardWrite {
            mime_type,
            data_base64,
            input_encoding,
        } => clipboard_write(guest, mime_type, data_base64, *input_encoding, stop),
        VmToolRequest::ClipboardRead {
            mime_types,
            max_bytes,
        } => clipboard_read(guest, mime_types, *max_bytes, stop),
        VmToolRequest::FixtureUpload {
            path,
            data_base64,
            input_encoding,
        } => fixture_upload(guest, path, data_base64, *input_encoding),
        VmToolRequest::FixtureDownload { path, max_bytes } => {
            fixture_download(guest, path, *max_bytes)
        }
        VmToolRequest::Touch { events } => touch(guest, events, stop),
        VmToolRequest::TouchpadGesture {
            kind,
            direction,
            amount,
            duration_ms,
            steps,
            fingers,
        } => touchpad_gesture(
            guest,
            *kind,
            *direction,
            *amount,
            *duration_ms,
            *steps,
            *fingers,
            stop,
        ),
        VmToolRequest::Exec {
            command,
            timeout_ms,
            max_output_bytes,
            root,
        } => guest_exec(guest, command, *timeout_ms, *max_output_bytes, *root, stop),
        VmToolRequest::Diagnostics {
            kind,
            max_bytes,
            query,
        } => guest_diagnostics(guest, *kind, *max_bytes, query),
        VmToolRequest::RestartGuest => {
            guest.cancel_interaction();
            guest.release_all_input()?;
            restart_guest(guest)
        }
        VmToolRequest::RestartSeedDesk { log_filter } => {
            guest.cancel_interaction();
            guest.release_all_input()?;
            restart_seeddesk(guest, log_filter.as_deref())
        }
        VmToolRequest::LaunchApp { application_id } => {
            launch_application(guest, application_id, stop)
        }
        VmToolRequest::CloseApp { application_id } => close_application(guest, application_id),
        VmToolRequest::ObserveWindows => observe_windows(guest),
        VmToolRequest::InventoryUi => inventory_ui(guest, stop),
        VmToolRequest::InspectUiAt { output, x, y } => inspect_ui_at(guest, *output, *x, *y, stop),
        VmToolRequest::WaitForUi {
            output,
            x,
            y,
            application_id,
            role,
            label,
            interactive,
            enabled,
            supports_press,
            focused,
            checked,
            selected,
            expanded,
            condition,
            timeout_ms,
            poll_ms,
        } => match (x, y) {
            (Some(x), Some(y)) => wait_for_ui(
                guest,
                output.unwrap_or(0),
                *x,
                *y,
                application_id.as_deref(),
                role.as_deref(),
                label.as_deref(),
                *interactive,
                *condition,
                *timeout_ms,
                *poll_ms,
                stop,
            ),
            (None, None) => wait_for_ui_inventory(
                guest,
                InventorySelector {
                    application_id: application_id.as_deref(),
                    role: role.as_deref(),
                    label: label.as_deref(),
                    interactive: *interactive,
                    enabled: *enabled,
                    supports_press: *supports_press,
                    focused: *focused,
                    checked: *checked,
                    selected: *selected,
                    expanded: *expanded,
                },
                *condition,
                *timeout_ms,
                *poll_ms,
                stop,
            ),
            _ => unreachable!("semantic UI wait coordinates were revalidated"),
        },
        VmToolRequest::ClickUi { handle } => click_ui(guest, handle, stop),
        VmToolRequest::WaitForObservation {
            condition,
            window_handle,
            launch_handle,
            application_id,
            output,
            timeout_ms,
            stable_ms,
        } => wait_for_observation(
            guest,
            *condition,
            window_handle.as_deref(),
            launch_handle.as_deref(),
            application_id.as_deref(),
            *output,
            *timeout_ms,
            *stable_ms,
            stop,
        ),
        VmToolRequest::MeasureFps {
            application_id,
            duration_ms,
        } => measure_fps(guest, application_id.as_deref(), *duration_ms, stop),
        VmToolRequest::BootRevision { .. }
        | VmToolRequest::BootCurrent { .. }
        | VmToolRequest::Pause
        | VmToolRequest::Reprovision { .. }
        | VmToolRequest::WaitLifecycle { .. }
        | VmToolRequest::WaitCall { .. }
        | VmToolRequest::HarnessWishlist { .. }
        | VmToolRequest::RemoteRun { .. }
        | VmToolRequest::InspectGate { .. }
        | VmToolRequest::ParkGate { .. }
        | VmToolRequest::CancelGate { .. }
        | VmToolRequest::DeclareFlakyTest { .. }
        | VmToolRequest::OpenWorktree { .. }
        | VmToolRequest::ParkUntilChildren
        | VmToolRequest::ParkUntilCoordinator
        | VmToolRequest::ParkUntilLanded { .. }
        | VmToolRequest::ParkUntilRestarted { .. }
        | VmToolRequest::ParkFor { .. }
        | VmToolRequest::ParkUntilReleaseCheck { .. }
        | VmToolRequest::QuestionTool { .. }
        | VmToolRequest::CancelCall { .. } => Ok(VmPortalReply::new(
            VmPortalOutcome::Failed,
            "a VM lifecycle request reached a guest worker instead of the lab supervisor",
            json!({"tool": request.tool()}),
        )),
    }
}

pub(super) fn wait_while_authorized(stop: &VmRequestStop<'_>, duration: Duration) -> Result<()> {
    let deadline = seeddesk_core::clock::behaviour() + duration;
    loop {
        stop.ensure_running("while the operation was running")?;
        let now = seeddesk_core::clock::behaviour();
        if now >= deadline {
            return Ok(());
        }
        #[allow(clippy::disallowed_methods)]
        // sleep: exempt the operation lasting this long is the request itself, which only time
        // ends; the request's stop is a flag looked at every 20 ms
        let _ = seeddesk_wait::pause(&seeddesk_wait::Once::after(
            deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(20)),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm_bridge::{
        VmKeyAction, VmKeyboardStep, VmPayloadEncoding, VmToolRequest, MAX_DISPLAY_INDEX,
        MAX_FRAME_CAPTURE_FPS, MAX_FRAME_CAPTURE_MS, MAX_GUEST_COMMAND_BYTES,
        MAX_GUEST_COMMAND_OUTPUT_BYTES, MAX_GUEST_COMMAND_TIMEOUT_MS, MAX_MOVE_DURATION_MS,
        MAX_MOVE_STEPS, MAX_POINTER_MOTION, MIN_FRAME_CAPTURE_FPS, MIN_FRAME_CAPTURE_MS,
        MIN_MOVE_STEPS,
    };

    #[test]
    fn deserialized_exchange_requests_are_rechecked_before_guest_io() {
        let invalid = [
            VmToolRequest::Exec {
                command: String::new(),
                timeout_ms: 1,
                max_output_bytes: 1,
                root: false,
            },
            VmToolRequest::Exec {
                command: "é".repeat(MAX_GUEST_COMMAND_BYTES / 2 + 1),
                timeout_ms: 1,
                max_output_bytes: 1,
                root: false,
            },
            VmToolRequest::Exec {
                command: "true".to_owned(),
                timeout_ms: 0,
                max_output_bytes: 1,
                root: false,
            },
            VmToolRequest::Exec {
                command: "true".to_owned(),
                timeout_ms: MAX_GUEST_COMMAND_TIMEOUT_MS + 1,
                max_output_bytes: 1,
                root: false,
            },
            VmToolRequest::Exec {
                command: "true".to_owned(),
                timeout_ms: 1,
                max_output_bytes: 0,
                root: false,
            },
            VmToolRequest::Exec {
                command: "true".to_owned(),
                timeout_ms: 1,
                max_output_bytes: MAX_GUEST_COMMAND_OUTPUT_BYTES + 1,
                root: false,
            },
            VmToolRequest::CaptureFrames {
                duration_ms: MIN_FRAME_CAPTURE_MS - 1,
                fps: 1,
                output: 0,
            },
            VmToolRequest::CaptureFrames {
                duration_ms: MAX_FRAME_CAPTURE_MS + 1,
                fps: 1,
                output: 0,
            },
            VmToolRequest::CaptureFrames {
                duration_ms: MAX_FRAME_CAPTURE_MS,
                fps: 0,
                output: 0,
            },
            VmToolRequest::CaptureFrames {
                duration_ms: MAX_FRAME_CAPTURE_MS,
                fps: MAX_FRAME_CAPTURE_FPS + 1,
                output: 0,
            },
            VmToolRequest::CaptureFrames {
                duration_ms: MAX_FRAME_CAPTURE_MS,
                fps: 1,
                output: MAX_DISPLAY_INDEX + 1,
            },
            VmToolRequest::MoveMouse {
                output: MAX_DISPLAY_INDEX + 1,
                x: 0,
                y: 0,
                duration_ms: None,
                steps: None,
            },
            VmToolRequest::MoveMouse {
                output: 0,
                x: 0,
                y: 0,
                duration_ms: Some(MAX_MOVE_DURATION_MS + 1),
                steps: None,
            },
            VmToolRequest::MoveMouse {
                output: 0,
                x: 0,
                y: 0,
                duration_ms: None,
                steps: Some(0),
            },
            VmToolRequest::MoveMouse {
                output: 0,
                x: 0,
                y: 0,
                duration_ms: None,
                steps: Some(MAX_MOVE_STEPS + 1),
            },
            VmToolRequest::MoveMouseBy {
                dx: MAX_POINTER_MOTION + 1,
                dy: 0,
                duration_ms: None,
                steps: None,
            },
            VmToolRequest::MoveMouseBy {
                dx: 0,
                dy: -MAX_POINTER_MOTION - 1,
                duration_ms: None,
                steps: None,
            },
            VmToolRequest::MoveMouseBy {
                dx: 0,
                dy: 0,
                duration_ms: Some(MAX_MOVE_DURATION_MS + 1),
                steps: None,
            },
            VmToolRequest::MoveMouseBy {
                dx: 0,
                dy: 0,
                duration_ms: None,
                steps: Some(0),
            },
            VmToolRequest::MoveMouseBy {
                dx: 0,
                dy: 0,
                duration_ms: None,
                steps: Some(MAX_MOVE_STEPS + 1),
            },
            VmToolRequest::TypeText {
                text: "x".repeat(crate::vm_bridge::MAX_TYPED_CHARACTERS + 1),
            },
            VmToolRequest::KeyboardSequence {
                steps: vec![VmKeyboardStep {
                    key: "a".to_owned(),
                    action: VmKeyAction::Repeat,
                    duration_ms: Some(crate::vm_bridge::MAX_KEY_REPEAT_DURATION_MS + 1),
                }],
            },
            VmToolRequest::InspectUiAt {
                output: MAX_DISPLAY_INDEX + 1,
                x: 0,
                y: 0,
            },
            VmToolRequest::WaitForUi {
                output: None,
                x: None,
                y: None,
                application_id: None,
                role: None,
                label: None,
                interactive: None,
                enabled: None,
                supports_press: None,
                focused: None,
                checked: None,
                selected: None,
                expanded: None,
                condition: crate::vm_bridge::VmUiCondition::Present,
                timeout_ms: 100,
                poll_ms: crate::vm_bridge::DEFAULT_UI_POLL_MS,
            },
            VmToolRequest::ClipboardWrite {
                mime_type: "application/x-unbounded".to_owned(),
                data_base64: "eA==".to_owned(),
                input_encoding: VmPayloadEncoding::Utf8,
            },
            VmToolRequest::ClipboardWrite {
                mime_type: "text/plain".to_owned(),
                data_base64: "/w==".to_owned(),
                input_encoding: VmPayloadEncoding::Utf8,
            },
            VmToolRequest::ClipboardRead {
                mime_types: vec!["text/plain".to_owned(), "text/plain".to_owned()],
                max_bytes: 64,
            },
            VmToolRequest::FixtureUpload {
                path: "../escape".to_owned(),
                data_base64: "eA==".to_owned(),
                input_encoding: VmPayloadEncoding::Base64,
            },
            VmToolRequest::FixtureDownload {
                path: "bounded.bin".to_owned(),
                max_bytes: u32::try_from(crate::vm_bridge::MAX_VM_EXCHANGE_BYTES).unwrap() + 1,
            },
        ];
        for request in invalid {
            let request: VmToolRequest =
                serde_json::from_value(serde_json::to_value(request).unwrap()).unwrap();
            if matches!(request, VmToolRequest::Exec { .. }) {
                assert!(super::super::gateway::validate_gateway_request(&request).is_err());
            }
            assert!(
                validate_exchange_request(&request).is_err(),
                "{request:?} bypassed its deserialized boundary"
            );
        }
    }

    #[test]
    fn bounded_frame_and_pointer_requests_keep_the_parser_limits() {
        for request in [
            VmToolRequest::Exec {
                command: "true".to_owned(),
                timeout_ms: 1,
                max_output_bytes: 1,
                root: false,
            },
            VmToolRequest::Exec {
                command: "x".repeat(MAX_GUEST_COMMAND_BYTES),
                timeout_ms: MAX_GUEST_COMMAND_TIMEOUT_MS,
                max_output_bytes: MAX_GUEST_COMMAND_OUTPUT_BYTES,
                root: true,
            },
            VmToolRequest::CaptureFrames {
                duration_ms: MIN_FRAME_CAPTURE_MS,
                fps: MIN_FRAME_CAPTURE_FPS,
                output: 0,
            },
            VmToolRequest::CaptureFrames {
                duration_ms: MAX_FRAME_CAPTURE_MS,
                fps: MAX_FRAME_CAPTURE_FPS,
                output: MAX_DISPLAY_INDEX,
            },
            VmToolRequest::MoveMouse {
                output: MAX_DISPLAY_INDEX,
                x: u32::MAX,
                y: u32::MAX,
                duration_ms: Some(0),
                steps: Some(MIN_MOVE_STEPS),
            },
            VmToolRequest::MoveMouseBy {
                dx: -MAX_POINTER_MOTION,
                dy: MAX_POINTER_MOTION,
                duration_ms: Some(MAX_MOVE_DURATION_MS),
                steps: Some(MAX_MOVE_STEPS),
            },
            VmToolRequest::MoveMouseBy {
                dx: 0,
                dy: 0,
                duration_ms: None,
                steps: None,
            },
        ] {
            validate_exchange_request(&request).unwrap();
            super::super::gateway::validate_gateway_request(&request).unwrap();
        }
    }

    #[test]
    fn legacy_point_waits_still_default_to_output_zero() {
        let request = serde_json::from_value::<VmToolRequest>(serde_json::json!({
            "operation": "wait_for_ui",
            "x": 12,
            "y": 34,
            "role": "button",
            "condition": "present",
            "timeout_ms": 100,
            "poll_ms": crate::vm_bridge::DEFAULT_UI_POLL_MS,
        }))
        .unwrap();
        assert!(matches!(
            request,
            VmToolRequest::WaitForUi {
                output: None,
                x: Some(12),
                y: Some(34),
                ..
            }
        ));
        validate_exchange_request(&request).unwrap();
    }
}

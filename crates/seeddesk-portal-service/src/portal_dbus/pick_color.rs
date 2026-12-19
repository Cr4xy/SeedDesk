//! A single approved color, never a screenshot capability.

use super::*;
use std::{fs::File, os::unix::fs::FileExt};

#[cfg(test)]
mod tests;

pub enum ColorResult {
    Picked([u8; 3]),
    Refused(Refusal),
    Failed,
}

impl PortalService {
    pub fn handle_pick_color(&mut self, call: &Message, caller_pid: Option<u32>) -> Message {
        if !has_signature(call, "sa{sv}") {
            return invalid(
                call,
                "PickColor requires a parent-window string and option dictionary",
            );
        }
        let Some(owner) = call.sender.clone() else {
            return invalid(call, "the session bus did not identify the caller");
        };
        let Some(parent_window) = call.body.first().and_then(Value::as_str) else {
            return invalid(call, "PickColor requires a parent-window string");
        };
        if parent_window.len() > seeddesk_core::desktop_protocol::MAX_WINDOW_PARENT_HANDLE_BYTES
            || parent_window.chars().any(char::is_control)
        {
            return invalid(call, "the parent-window identifier is invalid");
        }
        let Some(options) = exact_dictionary(call.body.get(1)) else {
            return invalid(call, "PickColor requires an option dictionary");
        };
        let request_token = match option_token(options, "handle_token") {
            Ok(token) => token,
            Err(()) => return invalid(call, "handle_token is not a valid handle token"),
        };
        let Some(origin_pid) = caller_pid.filter(|pid| *pid != 0) else {
            return not_allowed(call, "the color picker caller could not be identified");
        };
        let request = handle_path(REQUEST_PREFIX, &owner, &request_token);
        if self.requests.len() >= portal::MAX_PORTAL_REQUESTS {
            return not_allowed(call, "the application has reached the portal request limit");
        }
        if !self.handles_available([request.as_str()]) {
            return invalid(call, "the portal request handle token was already used");
        }
        let Some(worker) = self.worker_permit() else {
            return not_allowed(call, "the portal worker or cleanup limit was reached");
        };
        self.remember_handles([request.as_str()]);
        let origin_pid = Some(origin_pid);
        let cancelled = Arc::new(AtomicBool::new(false));
        self.requests.insert(
            request.clone(),
            PortalRequest {
                owner,
                origin_pid,
                kind: RequestKind::PickColor,
                cancelled: cancelled.clone(),
            },
        );
        spawn_worker(
            WorkerContext {
                policy: self.policy.clone(),
                answers: self.answers.clone(),
                request: request.clone(),
                origin_pid,
                cancelled,
                worker,
                cleanup: self.cleanup.clone(),
            },
            parent_window.to_owned(),
        );
        Message::reply_to(call, vec![Value::ObjectPath(request)])
    }
}

fn check_cancelled(cancelled: &AtomicBool) -> std::result::Result<(), WorkFailure> {
    if cancelled.load(Ordering::Acquire) {
        Err(WorkFailure::Refused(Refusal::Cancelled))
    } else {
        Ok(())
    }
}

fn spawn_worker(context: WorkerContext, parent_window: String) {
    let WorkerContext {
        policy,
        answers,
        request,
        origin_pid,
        cancelled,
        worker,
        cleanup,
    } = context;
    thread::spawn(move || {
        let work = || -> std::result::Result<[u8; 3], WorkFailure> {
            check_cancelled(&cancelled)?;
            let approval = policy_call_cancellable(
                &policy,
                &PolicyCall::PickColor {
                    request_handle: request.clone(),
                    parent_window,
                },
                origin_pid,
                portal::PORTAL_POLICY_TIMEOUT,
                &cancelled,
            )
            .map_err(WorkFailure::Failed)?;
            let capture = match approval {
                PolicyReply::ColorApproved { capture } => capture,
                PolicyReply::Refused { reason } => return Err(WorkFailure::Refused(reason)),
                _ => return Err(WorkFailure::Failed(anyhow!("unexpected color approval"))),
            };
            check_cancelled(&cancelled)?;
            // Only a 1x1 image can reach this destination. It is never returned
            // to the public caller and is deleted on every exit path.
            let (destination, path) =
                portal::create_image_readback_destination().map_err(WorkFailure::Failed)?;
            let _pixel_file = WrittenScreenshot {
                uri: String::new(),
                path: Some(path),
            };
            let written = policy_call(
                &policy,
                &PolicyCall::WriteColor {
                    request_handle: request.clone(),
                    capture,
                },
                Some(&destination),
                origin_pid,
            )
            .map_err(WorkFailure::Failed)?;
            match written {
                PolicyReply::ColorWritten => {}
                PolicyReply::Refused { reason } => return Err(WorkFailure::Refused(reason)),
                _ => {
                    return Err(WorkFailure::Failed(anyhow!(
                        "unexpected color write result"
                    )))
                }
            }
            check_cancelled(&cancelled)?;
            let color = read_pixel(&destination).map_err(WorkFailure::Failed)?;
            // Lock, caller loss and cancellation can withdraw the approved
            // marker while the descriptor was being written or decoded.
            let completed = policy_call_cancellable(
                &policy,
                &PolicyCall::CompletePickColor {
                    request_handle: request.clone(),
                    capture,
                },
                origin_pid,
                portal::PORTAL_TRANSPORT_TIMEOUT,
                &cancelled,
            )
            .map_err(WorkFailure::Failed)?;
            match completed {
                PolicyReply::Accepted => {}
                PolicyReply::Refused { reason } => return Err(WorkFailure::Refused(reason)),
                _ => return Err(WorkFailure::Failed(anyhow!("unexpected color completion"))),
            }
            check_cancelled(&cancelled)?;
            Ok(color)
        };
        let outcome = match work() {
            Ok(rgb) => ColorResult::Picked(rgb),
            Err(_) if cancelled.load(Ordering::Acquire) => ColorResult::Refused(Refusal::Cancelled),
            Err(WorkFailure::Refused(reason)) => ColorResult::Refused(reason),
            Err(WorkFailure::Failed(_)) => ColorResult::Failed,
        };
        // Also retires failed or uncertain intermediate policy work. Handles
        // are one-use, so this can never cancel a later request.
        cleanup.submit(
            &policy,
            PolicyCall::CancelRequest {
                request_handle: request.clone(),
            },
            origin_pid,
        );
        let _ = answers.send(WorkerAnswer {
            request,
            outcome: WorkerOutcome::Color(outcome),
            _worker: worker,
        });
    });
}

fn read_pixel(descriptor: &OwnedFd) -> Result<[u8; 3]> {
    let file = File::from(
        descriptor
            .try_clone()
            .context("retain the selected pixel")?,
    );
    let len = file.metadata().context("inspect the selected pixel")?.len();
    if !(1..=4096).contains(&len) {
        return Err(anyhow!("the selected pixel has an invalid encoded size"));
    }
    let mut bytes = vec![0; len as usize];
    file.read_exact_at(&mut bytes, 0)
        .context("read the selected pixel")?;
    let image = seeddesk_core::icon::decode_png_with_max_pixels(&bytes, 1)?;
    if image.width != 1 || image.height != 1 || image.pixels.len() != 1 {
        return Err(anyhow!("the selected color is not one pixel"));
    }
    let [r, g, b, alpha] = image.pixels[0];
    if alpha != 255 {
        return Err(anyhow!("a public desktop pixel must be opaque"));
    }
    Ok([r, g, b])
}

pub fn response(color: ColorResult) -> (u32, Value) {
    match color {
        ColorResult::Picked(rgb) => (
            RESPONSE_SUCCESS,
            dictionary(vec![(
                "color",
                Value::Struct(
                    rgb.into_iter()
                        .map(|value| Value::Double(f64::from(value) / 255.0))
                        .collect(),
                ),
            )]),
        ),
        ColorResult::Refused(Refusal::Cancelled | Refusal::Locked) => {
            (RESPONSE_CANCELLED, empty_dictionary())
        }
        ColorResult::Refused(_) | ColorResult::Failed => (RESPONSE_OTHER, empty_dictionary()),
    }
}

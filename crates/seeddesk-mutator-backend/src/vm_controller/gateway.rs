//! Human-authority publication and the credentialed VM portal.

use std::{io::Write, os::unix::net::UnixStream, sync::Arc, time::Duration};

use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

use super::calls::{VmCallActivity, VM_CALL_WAIT};
use super::operations::observation::waited_millis;
use super::worker::VmLifecycleJob;
use super::worker::VmWorkJob;
use crate::vm_bridge::{VmPortalOutcome, VmPortalReply, VmToolRequest};
use crate::vm_lease::{VmAuthority, VmLifecycleOperation, VmLifecycleOutcome};

const VM_LIFECYCLE_WAIT: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.vm_lifecycle_wait");

/// Revalidate requests at the gateway via [`VmToolRequest::validate`]: a credentialed provider need
/// not use the bundled MCP parser, so deserialization alone cannot be trusted.
pub(super) fn validate_gateway_request(request: &VmToolRequest) -> Result<()> {
    request.validate()
}

/// Gateway state for privileged VM requests: the chat host's serial loop is the sole writer after
/// every lease transition, while portal threads read concurrently so slow snapshots never stall the
/// chat event loop.
#[derive(Debug)]
pub struct VmGateway {
    pub window_control: Arc<crate::window_control::WindowGateway>,
    pub quarantine_guard: Option<(crate::ChatStore, String)>,
    pub harness_wishlist: Option<crate::harness_wishlist::tools::Gateway>,
    pub gate_inspector: Option<std::sync::Arc<crate::gate::GateInspector>>,
    pub remote_runs: Option<crate::remote_runs::Gateway>,
    /// Declarations waiting for the chat host, the transcript's one writer.
    pub flake_declarations: Option<Arc<crate::flake_declaration::FlakeDeclarations>>,
    /// Worktree openings waiting for the chat host, the one writer of the
    /// chat's workspace.
    pub worktree_openings: Option<Arc<crate::worktree_opening::WorktreeOpenings>>,
    /// Requests to park until other chats land, waiting for the chat host,
    /// which owns the provider they park.
    pub landing_parks: Option<Arc<crate::landing_wait::LandingParks>>,
    pub restart_parks: Option<Arc<crate::restart_wait::RestartParks>>,
    pub release_check_parks: Option<Arc<crate::release_check_wait::ReleaseCheckParks>>,
    /// Calls of the tools for questions between chats, waiting for the chat
    /// host, which owns the cards, the questions it holds and its messages.
    pub question_tools: Option<Arc<crate::question_routing::QuestionTools>>,
    /// True while an accepted park is waiting for its asking turn to finish
    /// and be reaped; refuses every MCP tool call for every provider.
    pub parked_turn_finishing: Arc<std::sync::atomic::AtomicBool>,
    pub(super) inner: std::sync::Mutex<VmGatewayState>,
    /// A lifecycle long poll sleeps on this exact status publication instead
    /// of guessing when to ask again. The chat host remains the only writer.
    pub(super) lifecycle_changed: std::sync::Condvar,
    pub(super) call_activity: std::sync::Arc<VmCallActivity>,
    /// In-flight screen snapshot whose watcher timed out: retained here so the next poll awaits the
    /// same reply instead of queueing redundant snapshots that would fill the shared guest queue
    /// and block agent calls.
    pub(super) outstanding_picture: std::sync::Mutex<Option<OutstandingPicture>>,
}

/// One picture the guest was asked for and has not yet answered, and the
/// exact grant and guest incarnation it was asked under.
#[derive(Debug)]
pub(super) struct OutstandingPicture {
    pub(super) authority: VmAuthority,
    pub(super) reply: crate::events::mpsc::Receiver<VmPortalReply>,
}

#[derive(Debug)]
pub(super) struct VmGatewayState {
    pub(super) authority: Option<VmAuthority>,
    pub(super) jobs: Option<crate::events::mpsc::SyncSender<VmWorkJob>>,
    /// Lifecycle authority belongs to the human grant, not to the current
    /// QEMU incarnation, and therefore remains published while the lab is
    /// idle, waiting, booting, degraded, or pausing.
    pub(super) lifecycle_epoch: Option<u64>,
    pub(super) lifecycle_jobs: Option<crate::events::mpsc::SyncSender<VmLifecycleJob>>,
    pub(super) refusal: Option<(VmPortalOutcome, String)>,
    /// What `vm_status` answers while there is no guest to ask.
    pub(super) status: Value,
}

/// Initial VM state before the chat host publishes: providers start while the chat host is still
/// constructing, so this must already truthfully report `Off`/`Unavailable` from millisecond zero.
pub(super) fn no_vm_yet() -> (VmPortalOutcome, String, Value) {
    (
        VmPortalOutcome::Unavailable,
        crate::vm_lease::VmAccessRefusal::Unavailable(crate::vm_lease::VmPhase::Off).to_string(),
        json!({
            "phase": crate::vm_lease::VmPhase::Off.wire(),
            "granted": false,
            "detail": Value::Null,
            "revision_oid": Value::Null,
            "failure": Value::Null,
            "how_to_get_one":
                "Only the person reading this chat can grant or take away its VM lab, with the \
                 control at the top of the chat. Lifecycle tools can replace guests only while \
                 that grant remains.",
        }),
    )
}

impl Default for VmGatewayState {
    fn default() -> Self {
        let (outcome, message, status) = no_vm_yet();
        Self {
            authority: None,
            jobs: None,
            lifecycle_epoch: None,
            lifecycle_jobs: None,
            refusal: Some((outcome, message)),
            status,
        }
    }
}

impl Default for VmGateway {
    fn default() -> Self {
        Self {
            window_control: Arc::new(crate::window_control::WindowGateway::default()),
            quarantine_guard: None,
            harness_wishlist: None,
            gate_inspector: None,
            remote_runs: None,
            flake_declarations: None,
            worktree_openings: None,
            landing_parks: None,
            restart_parks: None,
            release_check_parks: None,
            question_tools: None,
            parked_turn_finishing: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            inner: std::sync::Mutex::new(VmGatewayState::default()),
            lifecycle_changed: std::sync::Condvar::new(),
            call_activity: std::sync::Arc::new(VmCallActivity::default()),
            outstanding_picture: std::sync::Mutex::new(None),
        }
    }
}

impl VmGateway {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Publish the lease's current answer. Called on the chat host's loop
    /// after every transition, including the one that invalidates a lease.
    pub fn publish(
        &self,
        authorized: Option<(VmAuthority, crate::events::mpsc::SyncSender<VmWorkJob>)>,
        lifecycle: Option<(u64, crate::events::mpsc::SyncSender<VmLifecycleJob>)>,
        refusal: Option<(VmPortalOutcome, String)>,
        status: Value,
    ) {
        if let Ok(mut state) = self.inner.lock() {
            match authorized {
                Some((authority, jobs)) => {
                    state.authority = Some(authority);
                    state.jobs = Some(jobs);
                }
                None => {
                    state.authority = None;
                    state.jobs = None;
                }
            }
            match lifecycle {
                Some((epoch, jobs)) => {
                    state.lifecycle_epoch = Some(epoch);
                    state.lifecycle_jobs = Some(jobs);
                }
                None => {
                    state.lifecycle_epoch = None;
                    state.lifecycle_jobs = None;
                }
            }
            state.refusal = refusal;
            state.status = status;
        }
        self.lifecycle_changed.notify_all();
    }

    pub fn answer(&self, request: &VmToolRequest) -> VmPortalReply {
        if let Some((store, chat)) = self.quarantine_guard.as_ref() {
            if let Some(role) = crate::coordination::tool_roles(store, chat).quarantine {
                let allowed = matches!(
                    (role, request),
                    (
                        crate::coordinator_tools::QuarantineToolRole::Active,
                        VmToolRequest::QuestionTool {
                            call: crate::question_routing::QuestionToolCall::MarkDone { .. },
                        }
                    )
                );
                if !allowed {
                    return VmPortalReply::new(
                        VmPortalOutcome::Refused,
                        role.refusal(),
                        json!({"tool": request.tool()}),
                    );
                }
            }
        }
        if self
            .parked_turn_finishing
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return VmPortalReply::new(
                VmPortalOutcome::Refused,
                crate::host::runtime::parked_turn::ALREADY_PARKED,
                json!({"tool": request.tool()}),
            );
        }
        if matches!(request, VmToolRequest::HarnessWishlist { .. })
            && !self
                .harness_wishlist
                .as_ref()
                .is_some_and(|gateway| crate::maintainer_mode(&gateway.shared_directory))
        {
            return VmPortalReply::new(
                VmPortalOutcome::Refused,
                crate::coordinator_tools::unoffered_tool_refusal(request.tool()),
                json!({"tool": request.tool()}),
            );
        }
        if let VmToolRequest::HarnessWishlist { request } = request {
            return self.harness_wishlist.as_ref().map_or_else(
                || {
                    VmPortalReply::new(
                        VmPortalOutcome::Unavailable,
                        "This chat host does not provide the harness wishlist.",
                        json!({}),
                    )
                },
                |gateway| gateway.answer(request),
            );
        }
        if let VmToolRequest::WindowControl { request } = request {
            return self.window_control.answer_control(request);
        }
        if let VmToolRequest::AppCall { request } = request {
            return self.window_control.answer_app_call(request);
        }
        if let Err(error) = validate_gateway_request(request) {
            return VmPortalReply::new(
                VmPortalOutcome::Refused,
                format!("The VM request is outside its bounded contract: {error}"),
                json!({"tool": request.tool()}),
            );
        }
        if let VmToolRequest::OpenWorktree { repository } = request {
            return self.worktree_openings.as_ref().map_or_else(
                || {
                    VmPortalReply::new(
                        VmPortalOutcome::Unavailable,
                        "This chat host does not open worktrees.",
                        json!({"tool": request.tool()}),
                    )
                },
                |openings| openings.open(repository),
            );
        }
        if let VmToolRequest::DeclareFlakyTest { test } = request {
            return self.flake_declarations.as_ref().map_or_else(
                || {
                    VmPortalReply::new(
                        VmPortalOutcome::Unavailable,
                        "This chat host does not record flaky-test declarations.",
                        json!({"tool": request.tool()}),
                    )
                },
                |declarations| declarations.declare(test),
            );
        }
        if let VmToolRequest::ParkUntilRestarted { commit } = request {
            return self.restart_parks.as_ref().map_or_else(
                || {
                    VmPortalReply::new(
                        VmPortalOutcome::Unavailable,
                        "This chat host cannot park until SeedDesk restarts.",
                        json!({"tool": request.tool()}),
                    )
                },
                |parks| parks.park(commit.as_deref()),
            );
        }
        if let VmToolRequest::ParkFor { minutes, reason } = request {
            return self.restart_parks.as_ref().map_or_else(
                || {
                    VmPortalReply::new(
                        VmPortalOutcome::Unavailable,
                        "This chat host cannot park for a fixed time.",
                        json!({"tool": request.tool()}),
                    )
                },
                |parks| {
                    parks.park_for(crate::timed_park::TimedParkRequest {
                        minutes: *minutes,
                        reason: reason.clone(),
                    })
                },
            );
        }
        if let VmToolRequest::ParkUntilReleaseCheck { runs, wake_on } = request {
            return self.release_check_parks.as_ref().map_or_else(
                || {
                    VmPortalReply::new(
                        VmPortalOutcome::Unavailable,
                        "This chat host cannot park until Release Gate runs finish.",
                        json!({"tool": request.tool()}),
                    )
                },
                |parks| parks.park(runs, *wake_on),
            );
        }
        if let VmToolRequest::RemoteRun { request: remote } = request {
            return self.remote_runs.as_ref().map_or_else(
                || {
                    VmPortalReply::new(
                        VmPortalOutcome::Unavailable,
                        "This chat host does not reach gate runner servers.",
                        json!({"tool": request.tool()}),
                    )
                },
                |gateway| gateway.answer(remote),
            );
        }
        if let VmToolRequest::QuestionTool { call } = request {
            return self.question_tools.as_ref().map_or_else(
                || {
                    VmPortalReply::new(
                        VmPortalOutcome::Unavailable,
                        "This chat host does not take questions between chats.",
                        json!({"tool": request.tool()}),
                    )
                },
                |tools| tools.call(call),
            );
        }
        if matches!(
            request,
            VmToolRequest::ParkUntilChildren | VmToolRequest::ParkUntilCoordinator
        ) {
            return self.landing_parks.as_ref().map_or_else(
                || {
                    VmPortalReply::new(
                        VmPortalOutcome::Unavailable,
                        "This chat host cannot wait for chat messages.",
                        json!({"tool": request.tool()}),
                    )
                },
                |parks| parks.park_news(matches!(request, VmToolRequest::ParkUntilCoordinator)),
            );
        }
        if let VmToolRequest::ParkUntilLanded {
            chats,
            wake_on,
            until,
        } = request
        {
            return self.landing_parks.as_ref().map_or_else(
                || {
                    VmPortalReply::new(
                        VmPortalOutcome::Unavailable,
                        "This chat host cannot park until other chats land.",
                        json!({"tool": request.tool()}),
                    )
                },
                |parks| parks.park(chats, *wake_on, *until),
            );
        }
        if matches!(
            request,
            VmToolRequest::InspectGate { .. }
                | VmToolRequest::CancelGate { .. }
                | VmToolRequest::ParkGate { .. }
        ) {
            let Some(inspector) = &self.gate_inspector else {
                return VmPortalReply::new(
                    VmPortalOutcome::Unavailable,
                    "This chat host does not provide gate inspection.",
                    json!({"tool": request.tool()}),
                );
            };
            return match request {
                VmToolRequest::CancelGate { attempt_id } => inspector.cancel(attempt_id),
                VmToolRequest::ParkGate { attempt_id } => inspector.park(attempt_id),
                VmToolRequest::InspectGate {
                    process_id,
                    commit,
                    view,
                    park,
                } => {
                    let inspection = crate::gate::GateInspectionRequest {
                        view: *view,
                        process_id: *process_id,
                        commit: commit.as_deref(),
                    };
                    if *park {
                        inspector.inspect_and_park(&inspection)
                    } else {
                        inspector.inspect(&inspection)
                    }
                }
                _ => unreachable!("gate request checked above"),
            };
        }
        debug_assert_eq!(
            request.answers_without_a_guest(),
            matches!(
                request,
                VmToolRequest::Status
                    | VmToolRequest::WaitLifecycle { .. }
                    | VmToolRequest::WaitCall { .. }
                    | VmToolRequest::CancelCall { .. }
            ) || request.is_lifecycle()
        );
        if let VmToolRequest::WaitLifecycle {
            operation_id,
            timeout_ms,
        } = request
        {
            return self.wait_for_lifecycle(operation_id, *timeout_ms);
        }
        let (authority, jobs, lifecycle_epoch, lifecycle_jobs, refusal, status) = {
            let Ok(state) = self.inner.lock() else {
                return VmPortalReply::new(
                    VmPortalOutcome::Failed,
                    "this chat's VM state could not be read",
                    json!({}),
                );
            };
            (
                state.authority,
                state.jobs.clone(),
                state.lifecycle_epoch,
                state.lifecycle_jobs.clone(),
                state.refusal.clone(),
                state.status.clone(),
            )
        };
        if matches!(request, VmToolRequest::Status) {
            let mut status = status;
            status["guest_calls"] = self.call_activity.status(authority);
            return VmPortalReply::new(VmPortalOutcome::Ok, status_summary(&status), status);
        }
        if matches!(
            request,
            VmToolRequest::WaitCall { .. } | VmToolRequest::CancelCall { .. }
        ) {
            let Some(authority) = authority else {
                let (outcome, message) = refusal.unwrap_or_else(|| {
                    let (outcome, message, _) = no_vm_yet();
                    (outcome, message)
                });
                return VmPortalReply::new(outcome, message, status);
            };
            if let VmToolRequest::WaitCall {
                operation_id,
                timeout_ms,
            } = request
            {
                return self.wait_for_call(operation_id, authority, *timeout_ms);
            }
            if let VmToolRequest::CancelCall { operation_id } = request {
                return self.cancel_call(operation_id, authority);
            }
        }
        if request.is_lifecycle() {
            let Some((epoch, lifecycle_jobs)) = lifecycle_epoch.zip(lifecycle_jobs) else {
                let (outcome, message) = refusal.unwrap_or_else(|| {
                    let (outcome, message, _) = no_vm_yet();
                    (outcome, message)
                });
                return VmPortalReply::new(outcome, message, status);
            };
            let (sender, receiver) = crate::events::mpsc::sync_channel(1);
            if lifecycle_jobs
                .try_send(VmLifecycleJob {
                    epoch,
                    request: request.clone(),
                    reply: sender,
                })
                .is_err()
            {
                return VmPortalReply::new(
                    VmPortalOutcome::Failed,
                    "this chat's VM lab is already changing lifecycle state",
                    json!({"tool": request.tool()}),
                );
            }
            let reply = recv_watched(
                &receiver,
                VM_LIFECYCLE_ANSWER,
                crate::vm_bridge::VM_PORTAL_TIMEOUT,
            )
            .unwrap_or_else(|| {
                VmPortalReply::new(
                    VmPortalOutcome::Failed,
                    "this chat's VM lab did not answer the lifecycle request in time",
                    json!({"tool": request.tool()}),
                )
            });
            if !self.still_holds_lifecycle(epoch) {
                return VmPortalReply::new(
                    VmPortalOutcome::Revoked,
                    "this chat's VM lab grant ended while the call was running, so its result was discarded",
                    json!({"tool": request.tool()}),
                );
            }
            return reply;
        }
        let Some((authority, jobs)) = authority.zip(jobs) else {
            let (outcome, message) = refusal.unwrap_or_else(|| {
                let (outcome, message, _) = no_vm_yet();
                (outcome, message)
            });
            return VmPortalReply::new(outcome, message, status);
        };
        let call = self.call_activity.register(authority, request.tool());
        let (sender, receiver) = crate::events::mpsc::sync_channel(1);
        if let Err(_error) = jobs.try_send(VmWorkJob {
            authority,
            request: request.clone(),
            reply: sender,
            call: Some(call.clone()),
        }) {
            let summary = "This chat's VM already has as many queued calls as it accepts. Wait for the active call or cancel a queued one.";
            self.call_activity
                .fail_to_queue(&call.operation_id, summary);
            return with_call_record(
                VmPortalReply::new(
                    VmPortalOutcome::Failed,
                    summary,
                    json!({"guest_calls": self.call_activity.status(Some(authority))}),
                ),
                self.call_activity.record(&call.operation_id, authority),
            );
        }
        let mut reply = match recv_watched(
            &receiver,
            VM_CALL_ANSWER,
            crate::vm_bridge::VM_PORTAL_TIMEOUT,
        ) {
            Some(reply) => reply,
            None => {
                let _ = self.call_activity.cancel(&call.operation_id, authority);
                VmPortalReply::new(
                    VmPortalOutcome::Failed,
                    "This chat's VM did not answer within the bounded call deadline; cancellation was requested.",
                    json!({"tool": request.tool()}),
                )
            }
        };
        // A result produced under a lease the person has since taken away is
        // late, not valid. Recheck before it is handed over.
        if !self.still_holds(authority) {
            return VmPortalReply::new(
                VmPortalOutcome::Revoked,
                "this chat's VM lease ended while the call was running, so its result was \
                 discarded rather than returned",
                json!({"tool": request.tool()}),
            );
        }
        reply = with_call_record(
            reply,
            self.call_activity.record(&call.operation_id, authority),
        );
        reply
    }

    pub(super) fn wait_for_call(
        &self,
        operation_id: &str,
        authority: VmAuthority,
        timeout_ms: u64,
    ) -> VmPortalReply {
        let started = VM_CALL_WAIT.now();
        let deadline = started + Duration::from_millis(timeout_ms);
        loop {
            if !self.still_holds(authority) {
                return VmPortalReply::new(
                    VmPortalOutcome::Revoked,
                    "this chat's VM lease or guest incarnation ended while the call receipt was being waited for",
                    json!({"operation_id": operation_id}),
                );
            }
            let remaining = deadline
                .saturating_duration_since(VM_CALL_WAIT.now())
                .min(Duration::from_millis(250));
            let wait_ms = u64::try_from(remaining.as_millis()).unwrap_or(250).max(1);
            let Some((call, completed, _)) =
                self.call_activity.wait(operation_id, authority, wait_ms)
            else {
                return VmPortalReply::new(
                    VmPortalOutcome::Refused,
                    "No recent guest call has that identity.",
                    json!({"operation_id": operation_id}),
                );
            };
            if !self.still_holds(authority) {
                return VmPortalReply::new(
                    VmPortalOutcome::Revoked,
                    "this chat's VM lease or guest incarnation ended while the call receipt was being waited for",
                    json!({"operation_id": operation_id}),
                );
            }
            if completed || VM_CALL_WAIT.expired(deadline) {
                return VmPortalReply::new(
                    VmPortalOutcome::Ok,
                    if completed {
                        "The guest call reached a terminal state."
                    } else {
                        "The guest call is still queued or running after the bounded wait."
                    },
                    json!({
                        "operation_id": operation_id,
                        "completed": completed,
                        "waited_ms": waited_millis(VM_CALL_WAIT, started),
                        "call": call,
                    }),
                );
            }
        }
    }

    pub(super) fn cancel_call(&self, operation_id: &str, authority: VmAuthority) -> VmPortalReply {
        if !self.still_holds(authority) {
            return VmPortalReply::new(
                VmPortalOutcome::Revoked,
                "this chat's VM lease or guest incarnation ended before the call could be cancelled",
                json!({"operation_id": operation_id}),
            );
        }
        let Some((call, requested_now)) = self.call_activity.cancel(operation_id, authority) else {
            return VmPortalReply::new(
                VmPortalOutcome::Refused,
                "No recent guest call has that identity.",
                json!({"operation_id": operation_id}),
            );
        };
        if !self.still_holds(authority) {
            return VmPortalReply::new(
                VmPortalOutcome::Revoked,
                "this chat's VM lease or guest incarnation ended while the cancellation was being requested",
                json!({"operation_id": operation_id}),
            );
        }
        let phase = call
            .get("phase")
            .and_then(Value::as_str)
            .unwrap_or("unknown");
        VmPortalReply::new(
            VmPortalOutcome::Ok,
            if !requested_now {
                "The guest call is already in a terminal state."
            } else if phase == "cancelled" {
                "The queued guest call was cancelled before it started."
            } else {
                "Cancellation was requested; the running call will stop at its next safe boundary."
            },
            json!({"operation_id": operation_id, "call": call}),
        )
    }

    /// Wait for one host-owned lifecycle receipt without occupying the chat
    /// host's serial loop. Status publications wake the condition variable;
    /// only a terminal operation or the caller's own bounded deadline returns.
    pub(super) fn wait_for_lifecycle(&self, operation_id: &str, timeout_ms: u64) -> VmPortalReply {
        let started = VM_LIFECYCLE_WAIT.now();
        let deadline = started + Duration::from_millis(timeout_ms);
        let state = match self.inner.lock() {
            Ok(state) => state,
            Err(_) => {
                return VmPortalReply::new(
                    VmPortalOutcome::Failed,
                    "this chat's VM lifecycle progress could not be read",
                    json!({"operation_id": operation_id}),
                )
            }
        };
        let (state, _) = seeddesk_wait::wait_condvar_until(
            &self.lifecycle_changed,
            state,
            &|| {
                let now = VM_LIFECYCLE_WAIT.now();
                (now < deadline).then(|| deadline.saturating_duration_since(now))
            },
            |state| {
                retained_lifecycle_operation(&state.status, operation_id)
                    .is_none_or(|operation| operation.final_outcome.is_some())
            },
        );
        let Some(operation) = retained_lifecycle_operation(&state.status, operation_id) else {
            return VmPortalReply::new(
                VmPortalOutcome::Refused,
                "No recent VM operation has that identity.",
                json!({"operation_id": operation_id}),
            );
        };
        if let Some(outcome) = operation.final_outcome {
            return lifecycle_wait_reply(&operation, outcome, VM_LIFECYCLE_WAIT.since(started));
        }
        VmPortalReply::new(
            VmPortalOutcome::Ok,
            format!(
                "The {} operation is still {} after the bounded wait.",
                operation.operation.wire(),
                operation.phase.wire().replace('_', " ")
            ),
            lifecycle_progress_data(&operation, false, VM_LIFECYCLE_WAIT.since(started)),
        )
    }

    /// Bounded (`wait`) snapshot of output 0 for the live viewer with no caller-supplied action or
    /// params; keeps at most one `outstanding_picture` across timeouts so slow guests never stall
    /// connection workers or queue-starve agent calls.
    pub fn answer_screen_within(&self, wait: Duration) -> VmPortalReply {
        let request = VmToolRequest::Snapshot { output: 0 };
        let (authority, jobs, refusal) = {
            let Ok(state) = self.inner.lock() else {
                return VmPortalReply::new(
                    VmPortalOutcome::Failed,
                    "this chat's VM state could not be read",
                    json!({}),
                );
            };
            (state.authority, state.jobs.clone(), state.refusal.clone())
        };
        let Some((authority, jobs)) = authority.zip(jobs) else {
            let (outcome, message) = refusal.unwrap_or_else(|| {
                let (outcome, message, _) = no_vm_yet();
                (outcome, message)
            });
            return VmPortalReply::new(outcome, message, json!({"tool": request.tool()}));
        };
        let mut outstanding = match self.outstanding_picture.try_lock() {
            Ok(outstanding) => outstanding,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            // Another window is watching the same guest and is waiting for
            // the picture this one would have waited for. It will ask again.
            Err(std::sync::TryLockError::WouldBlock) => {
                return VmPortalReply::new(
                    VmPortalOutcome::Failed,
                    "a picture of this chat's VM is already being taken",
                    json!({"tool": request.tool()}),
                )
            }
        };
        // A picture asked for under a lease that has since been replaced is
        // not this one's to wait for.
        if outstanding
            .as_ref()
            .is_some_and(|picture| picture.authority != authority)
        {
            *outstanding = None;
        }
        if outstanding.is_none() {
            let (sender, receiver) = crate::events::mpsc::sync_channel(1);
            if jobs
                .try_send(VmWorkJob {
                    authority,
                    request: request.clone(),
                    reply: sender,
                    call: None,
                })
                .is_err()
            {
                return VmPortalReply::new(
                    VmPortalOutcome::Failed,
                    "this chat's VM is already answering as many calls as it accepts at once",
                    json!({"tool": request.tool()}),
                );
            }
            *outstanding = Some(OutstandingPicture {
                authority,
                reply: receiver,
            });
        }
        let waited = outstanding
            .as_ref()
            .expect("a picture is outstanding by now")
            .reply
            .recv_timeout(wait);
        let reply = match waited {
            Ok(reply) => {
                *outstanding = None;
                reply
            }
            // Deliberately left standing: this is the picture the next
            // request waits for instead of asking for a second one.
            Err(crate::events::mpsc::RecvTimeoutError::Timeout) => {
                return VmPortalReply::new(
                    VmPortalOutcome::Failed,
                    "this chat's VM has not taken this picture yet",
                    json!({"tool": request.tool()}),
                )
            }
            Err(crate::events::mpsc::RecvTimeoutError::Disconnected) => {
                *outstanding = None;
                return VmPortalReply::new(
                    VmPortalOutcome::Failed,
                    "this chat's VM stopped before it took this picture",
                    json!({"tool": request.tool()}),
                );
            }
        };
        drop(outstanding);
        // A picture produced under a lease the person has since taken away is
        // late, not valid, exactly as any other late answer is.
        if !self.still_holds(authority) {
            return VmPortalReply::new(
                VmPortalOutcome::Revoked,
                "this chat's VM lease ended while the call was running, so its result was \
                 discarded rather than returned",
                json!({"tool": request.tool()}),
            );
        }
        reply
    }

    pub(super) fn still_holds(&self, authority: VmAuthority) -> bool {
        self.inner
            .lock()
            .is_ok_and(|state| state.authority == Some(authority))
    }

    pub(super) fn still_holds_lifecycle(&self, epoch: u64) -> bool {
        self.inner
            .lock()
            .is_ok_and(|state| state.lifecycle_epoch == Some(epoch))
    }
}

pub(super) fn with_call_record(mut reply: VmPortalReply, call: Option<Value>) -> VmPortalReply {
    if let (Some(object), Some(call)) = (reply.data.as_object_mut(), call) {
        object.insert("call".to_owned(), call);
    }
    reply
}

pub(super) fn status_summary(status: &Value) -> String {
    match status.get("phase").and_then(Value::as_str) {
        Some("ready") => "This chat's VM and candidate SeedDesk desktop are ready.".to_owned(),
        Some("degraded") => status
            .get("failure")
            .and_then(Value::as_str)
            .map_or_else(
                || {
                    "The guest is reachable, but candidate SeedDesk needs attention; diagnostics remain available."
                        .to_owned()
                },
                |failure| {
                    format!(
                        "The guest is reachable, but candidate SeedDesk needs attention: {failure}"
                    )
                },
            ),
        Some("idle") => {
            "The VM lab is granted and idle; no shared VM slot is held.".to_owned()
        }
        Some(phase) => format!("This chat's VM lab is {phase}."),
        None => "This chat's VM status is unavailable.".to_owned(),
    }
}

pub(super) fn retained_lifecycle_operation(
    status: &Value,
    operation_id: &str,
) -> Option<VmLifecycleOperation> {
    status
        .get("lifecycle_operations")?
        .as_array()?
        .iter()
        .rev()
        .filter_map(|operation| serde_json::from_value(operation.clone()).ok())
        .find(|operation: &VmLifecycleOperation| operation.operation_id == operation_id)
}

pub(super) fn lifecycle_progress_data(
    operation: &VmLifecycleOperation,
    completed: bool,
    waited: Duration,
) -> Value {
    json!({
        "operation_id": operation.operation_id,
        "operation": operation.operation.wire(),
        "phase": operation.phase.wire(),
        "detail": operation.detail,
        "incarnation": operation.incarnation,
        "completed": completed,
        "final_outcome": operation.final_outcome.map(VmLifecycleOutcome::wire),
        "waited_ms": u64::try_from(waited.as_millis()).unwrap_or(u64::MAX),
        "lifecycle_operation": operation,
    })
}

pub(super) fn lifecycle_wait_reply(
    operation: &VmLifecycleOperation,
    outcome: VmLifecycleOutcome,
    waited: Duration,
) -> VmPortalReply {
    let (portal_outcome, summary) = match outcome {
        VmLifecycleOutcome::Ready => (
            VmPortalOutcome::Ok,
            "The VM operation finished with the guest and SeedDesk ready.",
        ),
        VmLifecycleOutcome::Idle => (
            VmPortalOutcome::Ok,
            "The VM operation finished with the granted lab idle.",
        ),
        VmLifecycleOutcome::Degraded => (
            VmPortalOutcome::Failed,
            "The guest is reachable, but SeedDesk did not become ready; diagnostics remain available.",
        ),
        VmLifecycleOutcome::Failed => (
            VmPortalOutcome::Failed,
            "The VM operation failed before reaching a usable final state.",
        ),
        VmLifecycleOutcome::Revoked => (
            VmPortalOutcome::Revoked,
            "The VM lab grant ended while the VM operation was running.",
        ),
    };
    VmPortalReply::new(
        portal_outcome,
        summary,
        lifecycle_progress_data(operation, true, waited),
    )
}

/// Leave headroom for inspection and cancellation alongside concurrent VM
/// operations and their long polls. Each chat has its own allowance.
pub const MAX_VM_PORTAL_CONNECTIONS: usize = 32;

/// Serve the credentialed VM portal until stop; agent sandboxes can only send grant-scoped
/// lifecycle messages to replace disposable incarnations and can never create, retain, or reacquire
/// a human-authorized lab.
pub fn serve_vm_portal(
    listener: std::os::unix::net::UnixListener,
    credential: String,
    gateway: std::sync::Arc<VmGateway>,
    stop: std::sync::Arc<seeddesk_wait::Flag>,
) {
    // Ending this loop ends the listener itself, so it refuses at once even
    // while a child another thread is forking still holds a copy of it.
    let listener = seeddesk_core::socket_end::EndOnDrop::new(listener);
    let slots = crate::portals::PortalSlots::new(MAX_VM_PORTAL_CONNECTIONS);
    while !stop.is_raised() {
        match listener.accept() {
            Ok((stream, _)) => {
                let Ok(connection) = slots.admit(stream) else {
                    continue;
                };
                let credential = credential.clone();
                let gateway = std::sync::Arc::clone(&gateway);
                let _ = std::thread::Builder::new()
                    .name("mutator-vm-portal".to_owned())
                    .spawn(move || {
                        let mut stream = connection;
                        let reply = answer_vm_portal_connection(&mut stream, &credential, &gateway);
                        if let Some(reply) = reply {
                            let _ = write_vm_portal_reply(&mut stream, &reply);
                        }
                    });
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                let _ = crate::await_connection_or_stop(&*listener, &stop);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

pub(super) fn answer_vm_portal_connection(
    stream: &mut UnixStream,
    credential: &str,
    gateway: &VmGateway,
) -> Option<VmPortalReply> {
    if crate::unix_peer_uid(stream).ok() != Some(unsafe { libc::geteuid() }) {
        return None;
    }
    let _ = stream.set_write_timeout(Some(crate::vm_bridge::VM_PORTAL_TIMEOUT));
    // The socket's read timeout only ends one wait early: whether the bridge
    // sent its request in time is decided on the watchdog.
    let Ok(request) = seeddesk_core::unix_socket::Watched::new(
        stream,
        VM_PORTAL_REQUEST,
        Some(VM_PORTAL_REQUEST_TIMEOUT),
        None,
    ) else {
        return None;
    };
    let encoded = crate::read_content_bytes(request).ok()?;
    let prefix = format!("{}\n", crate::vm_bridge::VM_PORTAL_PROTOCOL_MAGIC);
    let rest = encoded.strip_prefix(prefix.as_bytes())?;
    let separator = rest.iter().position(|byte| *byte == b'\n')?;
    let offered = std::str::from_utf8(&rest[..separator]).ok()?;
    if offered.len() != credential.len()
        || !constant_time_equal(offered.as_bytes(), credential.as_bytes())
    {
        return None;
    }
    let request: crate::vm_bridge::VmPortalRequest =
        serde_json::from_slice(&rest[separator + 1..]).ok()?;
    if !crate::vm_bridge::portal_request_fits(&request.request, encoded.len()) {
        return None;
    }
    if request.version != crate::vm_bridge::VM_PORTAL_VERSION {
        return Some(VmPortalReply::new(
            VmPortalOutcome::Failed,
            "this chat's VM portal does not speak that protocol version",
            json!({}),
        ));
    }
    Some(gateway.answer(&request.request))
}

pub(super) fn constant_time_equal(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0_u8, |difference, (left, right)| {
            difference | (left ^ right)
        })
        == 0
}

pub(super) fn write_vm_portal_reply(stream: &mut UnixStream, reply: &VmPortalReply) -> Result<()> {
    let encoded = crate::encode_content_json(reply).context("encode a VM portal answer")?;
    ensure!(
        crate::vm_bridge::is_coordinator_reply(reply)
            || encoded.len() <= crate::vm_bridge::VM_PORTAL_RESPONSE_MAX_BYTES,
        "the VM portal answer exceeds its size limit"
    );
    // The socket's write timeout only ends one wait early: whether the bridge
    // took its answer in time is decided on the watchdog.
    seeddesk_core::unix_socket::Watched::new(
        stream,
        VM_PORTAL_RESPONSE,
        None,
        Some(crate::vm_bridge::VM_PORTAL_TIMEOUT),
    )
    .and_then(|mut writer| writer.write_all(&encoded).and_then(|()| writer.flush()))
    .context("write a VM portal answer")
}

const VM_LIFECYCLE_ANSWER: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.vm_lifecycle_answer");
const VM_CALL_ANSWER: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.vm_call_answer");

/// Waits for a VM worker's answer for at most `timeout` on `watchdog`, or
/// until the worker is gone. The channel's own timeout only ends one wait
/// early: whether the worker took too long is decided on the watchdog.
fn recv_watched<T>(
    receiver: &crate::events::mpsc::Receiver<T>,
    watchdog: seeddesk_core::clock::Watchdog,
    timeout: Duration,
) -> Option<T> {
    let deadline = watchdog.deadline(timeout);
    loop {
        let remaining = watchdog.remaining(deadline);
        if remaining.is_zero() {
            return None;
        }
        match receiver.recv_timeout(remaining) {
            Ok(answer) => return Some(answer),
            Err(crate::events::mpsc::RecvTimeoutError::Timeout) => {}
            Err(crate::events::mpsc::RecvTimeoutError::Disconnected) => return None,
        }
    }
}

const VM_PORTAL_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const VM_PORTAL_REQUEST: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.vm_portal_request");
const VM_PORTAL_RESPONSE: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.vm_portal_response");

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::test_budget;
    use crate::{
        vm_bridge::{
            VmGestureDirection, VmGestureKind, VmKeyAction, VmKeyboardStep, VmPayloadEncoding,
            VmPortalOutcome, VmPortalReply, VmProfile, VmToolRequest, VmTouchAction, VmTouchEvent,
        },
        vm_lease::{
            VmAuthority, VmLifecycleKind, VmLifecycleOperation, VmLifecycleOutcome,
            VmLifecyclePhase,
        },
    };

    use serde_json::json;
    use std::time::Duration;

    #[test]
    fn the_gateway_refuses_every_call_until_a_person_has_granted_one() {
        let gateway = VmGateway::new();
        gateway.publish(
            None,
            None,
            Some((
                VmPortalOutcome::Unavailable,
                "this chat has no VM".to_owned(),
            )),
            json!({"phase": "off"}),
        );
        assert_eq!(
            gateway
                .answer(&VmToolRequest::Snapshot { output: 0 })
                .outcome,
            VmPortalOutcome::Unavailable
        );
        // Asking what the VM is doing is how an agent learns it has none, so
        // that one question answers rather than refusing.
        let status = gateway.answer(&VmToolRequest::Status);
        assert_eq!(status.outcome, VmPortalOutcome::Ok);
        assert_eq!(status.data["phase"], json!("off"));
    }

    #[test]
    fn a_gateway_nobody_has_published_to_already_says_the_chat_has_no_vm() {
        // A provider is started while its chat host is still constructing
        // itself, so the very first question an agent asks must be answered
        // truthfully rather than emptily.
        let gateway = VmGateway::new();
        let status = gateway.answer(&VmToolRequest::Status);
        assert_eq!(status.outcome, VmPortalOutcome::Ok);
        assert_eq!(status.data["phase"], json!("off"));
        assert_eq!(status.data["granted"], json!(false));
        assert!(status
            .data
            .get("how_to_get_one")
            .and_then(|value| value.as_str())
            .is_some_and(|text| text.contains("Only the person")));
        let snapshot = gateway.answer(&VmToolRequest::Snapshot { output: 0 });
        assert_eq!(snapshot.outcome, VmPortalOutcome::Unavailable);
        assert!(snapshot.summary.contains("no VM"), "{}", snapshot.summary);
    }

    #[test]
    fn lifecycle_calls_work_while_the_lab_is_idle_and_are_fenced_by_its_grant() {
        let gateway = std::sync::Arc::new(VmGateway::new());
        let (jobs, incoming) = crate::events::mpsc::sync_channel(2);
        gateway.publish(
            None,
            Some((7, jobs.clone())),
            Some((
                VmPortalOutcome::Unavailable,
                "the granted lab is idle".to_owned(),
            )),
            json!({"phase": "idle", "granted": true}),
        );

        let first_gateway = std::sync::Arc::clone(&gateway);
        let first = std::thread::spawn(move || {
            first_gateway.answer(&VmToolRequest::BootCurrent {
                profile: VmProfile::Full,
            })
        });
        let first_job = incoming
            .recv_timeout(test_budget(Duration::from_secs(1)))
            .expect("the idle lab forwards a lifecycle request");
        assert_eq!(first_job.epoch, 7);
        assert!(matches!(
            first_job.request,
            VmToolRequest::BootCurrent {
                profile: VmProfile::Full
            }
        ));
        first_job
            .reply
            .try_send(VmPortalReply::new(
                VmPortalOutcome::Ok,
                "the guest is waiting",
                json!({"phase": "waiting"}),
            ))
            .unwrap();
        assert_eq!(first.join().unwrap().outcome, VmPortalOutcome::Ok);

        let stale_gateway = std::sync::Arc::clone(&gateway);
        let stale = std::thread::spawn(move || stale_gateway.answer(&VmToolRequest::Pause));
        let stale_job = incoming
            .recv_timeout(test_budget(Duration::from_secs(1)))
            .expect("the second lifecycle request reaches the supervisor");
        assert_eq!(stale_job.epoch, 7);
        // The person takes this grant away and a later one is published before
        // the old supervisor answers. The old success must not cross epochs.
        gateway.publish(
            None,
            Some((8, jobs)),
            Some((VmPortalOutcome::Unavailable, "a later grant".to_owned())),
            json!({"phase": "idle", "granted": true}),
        );
        stale_job
            .reply
            .try_send(VmPortalReply::new(
                VmPortalOutcome::Ok,
                "the old guest stopped",
                json!({"phase": "idle"}),
            ))
            .unwrap();
        assert_eq!(stale.join().unwrap().outcome, VmPortalOutcome::Revoked);
    }

    #[test]
    fn lifecycle_wait_wakes_on_the_exact_operations_terminal_publication() {
        let gateway = std::sync::Arc::new(VmGateway::new());
        let operation_id = "0123456789abcdef0123456789abcdef";
        let operation = VmLifecycleOperation {
            operation_id: operation_id.to_owned(),
            operation: VmLifecycleKind::Boot,
            epoch: 7,
            incarnation: Some(11),
            phase: VmLifecyclePhase::InstallingCandidate,
            detail: "Installing the exact candidate revision inside the guest.".to_owned(),
            final_outcome: None,
        };
        gateway.publish(
            None,
            None,
            Some((VmPortalOutcome::Unavailable, "booting".to_owned())),
            json!({"phase": "booting", "lifecycle_operations": [operation]}),
        );

        let waiter_gateway = std::sync::Arc::clone(&gateway);
        let (entered, entered_receiver) = crate::events::mpsc::sync_channel(1);
        let waiter = std::thread::spawn(move || {
            entered.send(()).unwrap();
            waiter_gateway.answer(&VmToolRequest::WaitLifecycle {
                operation_id: operation_id.to_owned(),
                timeout_ms: 2_000,
            })
        });
        entered_receiver.recv().unwrap();

        let finished = VmLifecycleOperation {
            phase: VmLifecyclePhase::Ready,
            detail: "The guest and SeedDesk are ready.".to_owned(),
            final_outcome: Some(VmLifecycleOutcome::Ready),
            ..operation
        };
        gateway.publish(
            None,
            None,
            Some((VmPortalOutcome::Unavailable, "ready".to_owned())),
            json!({"phase": "ready", "lifecycle_operations": [finished]}),
        );
        let answer = waiter.join().unwrap();
        assert_eq!(answer.outcome, VmPortalOutcome::Ok);
        assert_eq!(answer.data["operation_id"], json!(operation_id));
        assert_eq!(answer.data["completed"], json!(true));
        assert_eq!(answer.data["phase"], json!("ready"));
        assert_eq!(answer.data["final_outcome"], json!("ready"));
    }

    #[test]
    fn lifecycle_wait_deadline_returns_current_progress_without_optimistic_success() {
        let gateway = VmGateway::new();
        let operation_id = "fedcba9876543210fedcba9876543210";
        let operation = VmLifecycleOperation {
            operation_id: operation_id.to_owned(),
            operation: VmLifecycleKind::Reprovision,
            epoch: 4,
            incarnation: None,
            phase: VmLifecyclePhase::StoppingGuest,
            detail: "Reaping the previous guest before creating a fresh overlay.".to_owned(),
            final_outcome: None,
        };
        gateway.publish(
            None,
            None,
            Some((VmPortalOutcome::Unavailable, "pausing".to_owned())),
            json!({"phase": "pausing", "lifecycle_operations": [operation]}),
        );
        let answer = gateway.answer(&VmToolRequest::WaitLifecycle {
            operation_id: operation_id.to_owned(),
            timeout_ms: 1,
        });
        assert_eq!(answer.outcome, VmPortalOutcome::Ok);
        assert_eq!(answer.data["completed"], json!(false));
        assert_eq!(answer.data["phase"], json!("stopping_guest"));
        assert_eq!(answer.data["final_outcome"], serde_json::Value::Null);
    }

    #[test]
    fn lifecycle_wait_reports_revocation_and_refuses_unknown_receipts() {
        let gateway = VmGateway::new();
        let operation_id = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let operation = VmLifecycleOperation {
            operation_id: operation_id.to_owned(),
            operation: VmLifecycleKind::Pause,
            epoch: 9,
            incarnation: Some(3),
            phase: VmLifecyclePhase::Revoked,
            detail: "The VM lab grant ended before pause finished.".to_owned(),
            final_outcome: Some(VmLifecycleOutcome::Revoked),
        };
        gateway.publish(
            None,
            None,
            Some((VmPortalOutcome::Revoked, "taken away".to_owned())),
            json!({"phase": "off", "lifecycle_operations": [operation]}),
        );
        let revoked = gateway.answer(&VmToolRequest::WaitLifecycle {
            operation_id: operation_id.to_owned(),
            timeout_ms: 100,
        });
        assert_eq!(revoked.outcome, VmPortalOutcome::Revoked);
        assert_eq!(revoked.data["completed"], json!(true));
        assert_eq!(revoked.data["final_outcome"], json!("revoked"));

        let unknown = gateway.answer(&VmToolRequest::WaitLifecycle {
            operation_id: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".to_owned(),
            timeout_ms: 100,
        });
        assert_eq!(unknown.outcome, VmPortalOutcome::Refused);
    }

    #[test]
    fn a_revoked_lease_makes_every_call_say_so() {
        let gateway = VmGateway::new();
        gateway.publish(
            None,
            None,
            Some((
                VmPortalOutcome::Revoked,
                "this chat's VM lease was taken away".to_owned(),
            )),
            json!({"phase": "off"}),
        );
        for request in [
            VmToolRequest::Snapshot { output: 0 },
            VmToolRequest::CaptureFrames {
                duration_ms: 500,
                fps: 2,
                output: 0,
            },
            VmToolRequest::CaptureAudio { duration_ms: 500 },
            VmToolRequest::StartScreenRecording {
                duration_ms: 1_000,
                frames_per_second: 5,
                output: 0,
            },
            VmToolRequest::FinishScreenRecording,
            VmToolRequest::MoveMouse {
                output: 0,
                x: 1,
                y: 1,
                duration_ms: None,
                steps: None,
            },
            VmToolRequest::Scroll {
                output: None,
                x: None,
                y: None,
                horizontal: 0,
                vertical: 3,
            },
            VmToolRequest::Touch {
                events: vec![
                    VmTouchEvent {
                        at_ms: 0,
                        action: VmTouchAction::Begin,
                        contact: 0,
                        x: 1,
                        y: 1,
                    },
                    VmTouchEvent {
                        at_ms: 1,
                        action: VmTouchAction::End,
                        contact: 0,
                        x: 1,
                        y: 1,
                    },
                ],
            },
            VmToolRequest::TouchpadGesture {
                kind: VmGestureKind::Swipe,
                direction: VmGestureDirection::Left,
                amount: 3,
                duration_ms: 300,
                steps: 12,
                fingers: 3,
            },
            VmToolRequest::LaunchApp {
                application_id: "app-notepad".to_owned(),
            },
            VmToolRequest::MeasureFps {
                application_id: None,
                duration_ms: 2_000,
            },
            VmToolRequest::KeyboardSequence {
                steps: vec![
                    VmKeyboardStep {
                        key: "ctrl".to_owned(),
                        action: VmKeyAction::Down,
                        duration_ms: None,
                    },
                    VmKeyboardStep {
                        key: "ctrl".to_owned(),
                        action: VmKeyAction::Up,
                        duration_ms: None,
                    },
                ],
            },
            VmToolRequest::ClipboardWrite {
                mime_type: "text/plain;charset=utf-8".to_owned(),
                data_base64: "cmV2b2tlZA==".to_owned(),
                input_encoding: VmPayloadEncoding::Utf8,
            },
            VmToolRequest::ClipboardRead {
                mime_types: vec!["text/plain;charset=utf-8".to_owned()],
                max_bytes: 64,
            },
            VmToolRequest::FixtureUpload {
                path: "revoked.txt".to_owned(),
                data_base64: "cmV2b2tlZA==".to_owned(),
                input_encoding: VmPayloadEncoding::Utf8,
            },
            VmToolRequest::FixtureDownload {
                path: "revoked.txt".to_owned(),
                max_bytes: 64,
            },
        ] {
            assert_eq!(
                gateway.answer(&request).outcome,
                VmPortalOutcome::Revoked,
                "{request:?} reached a revoked lease"
            );
        }
    }

    #[test]
    fn a_pointer_result_produced_under_an_old_incarnation_is_discarded() {
        let gateway = std::sync::Arc::new(VmGateway::new());
        let (jobs, incoming) = crate::events::mpsc::sync_channel(1);
        let authority = VmAuthority {
            epoch: 7,
            incarnation: 11,
        };
        gateway.publish(
            Some((authority, jobs)),
            None,
            None,
            json!({"phase": "ready"}),
        );
        let worker_gateway = std::sync::Arc::clone(&gateway);
        let worker = std::thread::spawn(move || {
            let job = incoming.recv().expect("the gateway forwards one job");
            // A freshly provisioned guest takes over under the same human
            // grant while the old guest's pointer move is still running.
            let (later_jobs, _later_incoming) = crate::events::mpsc::sync_channel(1);
            worker_gateway.publish(
                Some((
                    VmAuthority {
                        epoch: 7,
                        incarnation: 12,
                    },
                    later_jobs,
                )),
                None,
                None,
                json!({"phase": "ready"}),
            );
            let _ = job.reply.try_send(VmPortalReply::new(
                VmPortalOutcome::Ok,
                "a pointer move from a guest that no longer exists",
                json!({"pointer": {"output": 1, "x": 20, "y": 30}}),
            ));
        });
        let answer = gateway.answer(&VmToolRequest::MoveMouse {
            output: 1,
            x: 20,
            y: 30,
            duration_ms: Some(200),
            steps: Some(8),
        });
        worker.join().unwrap();
        assert_eq!(
            answer.outcome,
            VmPortalOutcome::Revoked,
            "a late result must never be handed over as if the lease still stood"
        );
    }

    #[test]
    fn a_result_from_a_replaced_guest_incarnation_is_discarded() {
        let gateway = std::sync::Arc::new(VmGateway::new());
        let (old_jobs, old_incoming) = crate::events::mpsc::sync_channel(1);
        let old_authority = VmAuthority {
            epoch: 7,
            incarnation: 11,
        };
        gateway.publish(
            Some((old_authority, old_jobs)),
            None,
            None,
            json!({"phase": "ready"}),
        );
        let worker_gateway = std::sync::Arc::clone(&gateway);
        let worker = std::thread::spawn(move || {
            let job = old_incoming.recv().expect("the old guest receives one job");
            let (new_jobs, _new_incoming) = crate::events::mpsc::sync_channel(1);
            worker_gateway.publish(
                Some((
                    VmAuthority {
                        epoch: old_authority.epoch,
                        incarnation: old_authority.incarnation + 1,
                    },
                    new_jobs,
                )),
                None,
                None,
                json!({"phase": "ready"}),
            );
            let _ = job.reply.try_send(VmPortalReply::new(
                VmPortalOutcome::Ok,
                "bytes from the replaced guest",
                json!({"data_base64": "b2xk"}),
            ));
        });
        let answer = gateway.answer(&VmToolRequest::FixtureDownload {
            path: "incarnation.bin".to_owned(),
            max_bytes: 64,
        });
        worker.join().unwrap();
        assert_eq!(answer.outcome, VmPortalOutcome::Revoked);
        assert_eq!(answer.data["tool"], json!("fixture_download"));
    }

    #[test]
    fn watching_a_busy_guest_asks_it_for_one_picture_and_waits_for_that_one() {
        // Guards against viewer polling flooding the shared guest queue during long agent work or
        // blocking the caller thread past its requested `wait` timeout.
        let gateway = std::sync::Arc::new(VmGateway::new());
        let (jobs, incoming) = crate::events::mpsc::sync_channel(4);
        gateway.publish(
            Some((
                VmAuthority {
                    epoch: 5,
                    incarnation: 1,
                },
                jobs,
            )),
            None,
            None,
            json!({"phase": "ready"}),
        );
        let release = std::sync::Arc::new(seeddesk_wait::Flag::new().unwrap());
        let worker_release = std::sync::Arc::clone(&release);
        let worker = std::thread::spawn(move || {
            let held = incoming.recv().expect("the gateway forwards one job");
            assert_eq!(held.request, VmToolRequest::Snapshot { output: 0 });
            let held_for = crate::tests_prelude::test_deadline(Duration::from_secs(30));
            assert!(seeddesk_wait::ready(
                &*worker_release,
                seeddesk_wait::Interest::Readable,
                &|| seeddesk_test_seal::hang_guard::remaining(held_for),
            )
            .unwrap());
            let _ = held.reply.try_send(
                VmPortalReply::new(
                    VmPortalOutcome::Ok,
                    "the guest's screen, at last",
                    json!({}),
                )
                .with_image("Zm9v".to_owned()),
            );
            let mut extra = 0;
            while incoming.recv_timeout(Duration::from_millis(50)).is_ok() {
                extra += 1;
            }
            extra
        });

        let started = seeddesk_test_seal::hang_guard::now();
        for attempt in 0..5 {
            let answer = gateway.answer_screen_within(Duration::from_millis(40));
            assert_eq!(
                answer.outcome,
                VmPortalOutcome::Failed,
                "attempt {attempt} was answered by a guest that has not finished"
            );
            assert!(answer.image_png_base64.is_none());
        }
        assert!(
            seeddesk_test_seal::hang_guard::since(started) < crate::vm_bridge::VM_PORTAL_TIMEOUT,
            "a watcher's bounded wait ran into the portal timeout"
        );

        release.raise();
        let answered = gateway.answer_screen_within(Duration::from_secs(5));
        assert_eq!(answered.outcome, VmPortalOutcome::Ok);
        assert_eq!(answered.image_png_base64.as_deref(), Some("Zm9v"));
        assert_eq!(
            worker.join().unwrap(),
            0,
            "watching a busy guest asked it for more than the one picture it owes"
        );
    }

    #[test]
    fn a_picture_asked_for_under_a_lease_that_ended_is_never_handed_over() {
        let gateway = std::sync::Arc::new(VmGateway::new());
        let (jobs, incoming) = crate::events::mpsc::sync_channel(1);
        gateway.publish(
            Some((
                VmAuthority {
                    epoch: 11,
                    incarnation: 1,
                },
                jobs,
            )),
            None,
            None,
            json!({"phase": "ready"}),
        );
        let worker_gateway = std::sync::Arc::clone(&gateway);
        let worker = std::thread::spawn(move || {
            let job = incoming.recv().expect("the gateway forwards one job");
            worker_gateway.publish(
                None,
                None,
                Some((VmPortalOutcome::Revoked, "taken away".to_owned())),
                json!({"phase": "off"}),
            );
            let _ = job.reply.try_send(
                VmPortalReply::new(
                    VmPortalOutcome::Ok,
                    "a screen from a lease that no longer exists",
                    json!({}),
                )
                .with_image("Zm9v".to_owned()),
            );
        });

        let answer = gateway.answer_screen_within(Duration::from_secs(5));

        worker.join().unwrap();
        assert_eq!(answer.outcome, VmPortalOutcome::Revoked);
        assert!(answer.image_png_base64.is_none());
    }

    #[test]
    fn a_chat_with_no_vm_is_told_so_rather_than_shown_an_empty_screen() {
        let gateway = VmGateway::new();
        let answer = gateway.answer_screen_within(Duration::from_secs(1));
        assert_eq!(answer.outcome, VmPortalOutcome::Unavailable);
        assert!(answer.summary.contains("no VM"), "{}", answer.summary);
        assert!(answer.image_png_base64.is_none());
    }
}

#[cfg(test)]
mod quarantine_tests {
    use super::*;
    use crate::tests_prelude::test_repository;

    #[test]
    fn quarantine_gateway_refuses_all_tools_except_active_mark_done_and_fails_closed() {
        let (_temporary, repository) = test_repository();
        let store = crate::ChatStore::open(&repository).unwrap();
        let chat = "a".repeat(32);
        let other = "b".repeat(32);
        store
            .write_quarantine_record(
                &chat,
                &crate::store::QuarantineRecord {
                    schema: 1,
                    role: crate::store::QuarantineRole::CodeReview,
                    source: crate::store::QuarantineSource::ExternalBundle {
                        label: "PR bundle".into(),
                    },
                    bundle_id: "c".repeat(32),
                    review_group_id: None,
                    model: seeddesk_workflow::agent_models::MODELS[0].key.into(),
                    created_unix_ms: 100,
                },
            )
            .unwrap();

        let question_tools = Arc::new(crate::question_routing::QuestionTools::default());
        let mut gateway = VmGateway::new();
        gateway.quarantine_guard = Some((store.clone(), chat.clone()));
        gateway.question_tools = Some(Arc::clone(&question_tools));
        let gateway = Arc::new(gateway);

        for forbidden in [
            VmToolRequest::Snapshot { output: 0 },
            VmToolRequest::Status,
            VmToolRequest::OpenWorktree {
                repository: "SeedDesk".into(),
            },
            VmToolRequest::DeclareFlakyTest {
                test: "example::test".into(),
            },
            VmToolRequest::InspectGate {
                view: crate::vm_bridge::GateInspectionView::Summary,
                process_id: None,
                commit: None,
                park: false,
            },
            VmToolRequest::HarnessWishlist {
                request: serde_json::from_value(json!({"action": "list"})).unwrap(),
            },
            VmToolRequest::WindowControl {
                request: crate::window_control::WindowControlRequest::Primitive(
                    serde_json::from_value(json!({"operation": "status"})).unwrap(),
                ),
            },
            VmToolRequest::QuestionTool {
                call: crate::question_routing::QuestionToolCall::MessageChat {
                    chat: other.clone(),
                    text: "ping".into(),
                    options: Default::default(),
                },
            },
            VmToolRequest::QuestionTool {
                call: crate::question_routing::QuestionToolCall::Ask {
                    questions: vec![crate::questions::Question {
                        id: "q1".into(),
                        header: "Check".into(),
                        text: "Proceed?".into(),
                        options: vec![crate::questions::QuestionOption {
                            label: "Yes".into(),
                            description: "Confirm".into(),
                        }],
                    }],
                    needs_person: false,
                    to: None,
                },
            },
        ] {
            let reply = gateway.answer(&forbidden);
            assert_eq!(reply.outcome, VmPortalOutcome::Refused, "{forbidden:?}");
            assert!(
                reply.summary.contains("Quarantine"),
                "{forbidden:?}: {}",
                reply.summary
            );
        }

        // Active Quarantine allows mark_done through the gateway to question_tools.
        let mark_done = VmToolRequest::QuestionTool {
            call: crate::question_routing::QuestionToolCall::MarkDone { done: true },
        };
        let host_thread = std::thread::spawn({
            let tools = Arc::clone(&question_tools);
            move || {
                let req = loop {
                    if let Some(req) = tools.take() {
                        break req;
                    }
                    std::thread::yield_now();
                };
                assert_eq!(
                    req.call,
                    crate::question_routing::QuestionToolCall::MarkDone { done: true }
                );
                req.reply
                    .send(VmPortalReply::new(
                        VmPortalOutcome::Ok,
                        "Marked done.",
                        json!({ "done": true }),
                    ))
                    .unwrap();
            }
        });
        let allowed_reply = gateway.answer(&mark_done);
        host_thread.join().unwrap();
        assert_eq!(
            allowed_reply.outcome,
            VmPortalOutcome::Ok,
            "{}",
            allowed_reply.summary
        );

        // Corrupt/unreadable sidecar fails closed and refuses even mark_done.
        seeddesk_atomic_file::write(
            store
                .directory
                .join(format!("{chat}{}", crate::store::QUARANTINE_SUFFIX)),
            b"{",
        )
        .unwrap();
        let refused = gateway.answer(&mark_done);
        assert_eq!(refused.outcome, VmPortalOutcome::Refused);
        assert!(
            refused.summary.contains("cannot be read"),
            "{}",
            refused.summary
        );
    }
}

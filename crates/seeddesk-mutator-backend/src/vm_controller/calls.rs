//! Bounded queued-call activity, cancellation, progress, and retention.

use std::{collections::VecDeque, time::Duration};

use serde_json::{json, Value};

use super::process::bounded;
use super::process::now_unix_ms;
use crate::vm_bridge::{VmPortalOutcome, VmPortalReply};
use crate::vm_lease::VmAuthority;

pub(super) const VM_CALL_WAIT: seeddesk_core::clock::Watchdog =
    seeddesk_core::clock::Watchdog::named("mutator.vm_call_wait");

/// One call may run while a bounded number wait behind it. The live viewer
/// contributes at most one request, leaving the remaining places to agents.
pub(super) const VM_WORK_QUEUE_CAPACITY: usize = 8;
pub(super) const MAX_RETAINED_VM_CALLS: usize = 16;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum VmCallPhase {
    Queued,
    Running,
    Completed,
    Cancelled,
}

impl VmCallPhase {
    pub(super) const fn wire(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Cancelled => "cancelled",
        }
    }

    pub(super) const fn terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled)
    }
}

#[derive(Debug)]
pub(super) struct VmCallEntry {
    pub(super) operation_id: String,
    pub(super) authority: VmAuthority,
    pub(super) tool: &'static str,
    pub(super) phase: VmCallPhase,
    pub(super) cancellation_requested: bool,
    pub(super) requested_at_ms: u64,
    pub(super) started_at_ms: Option<u64>,
    pub(super) finished_at_ms: Option<u64>,
    pub(super) outcome: Option<&'static str>,
    pub(super) summary: Option<String>,
    pub(super) cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl VmCallEntry {
    pub(super) fn json(&self) -> Value {
        json!({
            "operation_id": self.operation_id,
            "tool": self.tool,
            "phase": self.phase.wire(),
            "cancellation_requested": self.cancellation_requested,
            "requested_at_ms": self.requested_at_ms,
            "started_at_ms": self.started_at_ms,
            "finished_at_ms": self.finished_at_ms,
            "outcome": self.outcome,
            "summary": self.summary,
            "scope": {
                "epoch": self.authority.epoch,
                "incarnation": self.authority.incarnation,
            },
        })
    }
}

#[derive(Debug, Default)]
pub(super) struct VmCallActivityState {
    pub(super) calls: VecDeque<VmCallEntry>,
}

/// Bounded coordination evidence for guest calls. The worker remains the only
/// executor; this records which call it is serving and lets later portal
/// threads wait or request cancellation without entering the guest queue.
#[derive(Debug)]
pub(super) struct VmCallActivity {
    pub(super) state: std::sync::Mutex<VmCallActivityState>,
    pub(super) changed: std::sync::Condvar,
    pub(super) next: std::sync::atomic::AtomicU64,
}

impl Default for VmCallActivity {
    fn default() -> Self {
        Self {
            state: std::sync::Mutex::new(VmCallActivityState::default()),
            changed: std::sync::Condvar::new(),
            next: std::sync::atomic::AtomicU64::new(1),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct VmCallTicket {
    pub(super) operation_id: String,
    pub(super) cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(super) activity: std::sync::Arc<VmCallActivity>,
}

impl VmCallTicket {
    pub(super) fn cancelled(&self) -> bool {
        self.cancel.load(std::sync::atomic::Ordering::Acquire)
    }

    pub(super) fn begin(&self) -> bool {
        self.activity.begin(&self.operation_id)
    }

    pub(super) fn finish(&self, reply: &VmPortalReply, cancellation_observed: bool) {
        self.activity
            .finish(&self.operation_id, reply, cancellation_observed);
    }
}

impl VmCallActivity {
    pub(super) fn register(
        self: &std::sync::Arc<Self>,
        authority: VmAuthority,
        tool: &'static str,
    ) -> VmCallTicket {
        use std::sync::atomic::Ordering;
        let serial = self.next.fetch_add(1, Ordering::Relaxed);
        let operation_id = format!("{:016x}{serial:016x}", now_unix_ms());
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        if let Ok(mut state) = self.state.lock() {
            while state.calls.len() >= MAX_RETAINED_VM_CALLS {
                let removable = state.calls.iter().position(|entry| entry.phase.terminal());
                if let Some(index) = removable {
                    state.calls.remove(index);
                } else {
                    break;
                }
            }
            state.calls.push_back(VmCallEntry {
                operation_id: operation_id.clone(),
                authority,
                tool,
                phase: VmCallPhase::Queued,
                cancellation_requested: false,
                requested_at_ms: now_unix_ms(),
                started_at_ms: None,
                finished_at_ms: None,
                outcome: None,
                summary: None,
                cancel: std::sync::Arc::clone(&cancel),
            });
        }
        self.changed.notify_all();
        VmCallTicket {
            operation_id,
            cancel,
            activity: std::sync::Arc::clone(self),
        }
    }

    /// Mark a call running. `false` means cancellation won while it was still
    /// queued and the worker must not execute it.
    pub(super) fn begin(&self, operation_id: &str) -> bool {
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        let Some(entry) = state
            .calls
            .iter_mut()
            .find(|entry| entry.operation_id == operation_id)
        else {
            return false;
        };
        if entry.cancel.load(std::sync::atomic::Ordering::Acquire) {
            entry.phase = VmCallPhase::Cancelled;
            entry.cancellation_requested = true;
            entry.finished_at_ms = Some(now_unix_ms());
            entry.outcome = Some(VmPortalOutcome::Refused.wire());
            entry.summary = Some("The queued VM call was cancelled before it started.".to_owned());
            self.changed.notify_all();
            return false;
        }
        entry.phase = VmCallPhase::Running;
        entry.started_at_ms = Some(now_unix_ms());
        self.changed.notify_all();
        true
    }

    pub(super) fn finish(
        &self,
        operation_id: &str,
        reply: &VmPortalReply,
        cancellation_observed: bool,
    ) {
        if let Ok(mut state) = self.state.lock() {
            if let Some(entry) = state
                .calls
                .iter_mut()
                .find(|entry| entry.operation_id == operation_id)
            {
                entry.cancellation_requested |=
                    entry.cancel.load(std::sync::atomic::Ordering::Acquire);
                // Cancellation can race with the worker's final safe boundary; only worker-observed
                // cancellation marks Cancelled, so late requests are recorded without relabeling
                // completed results.
                entry.phase = if cancellation_observed {
                    VmCallPhase::Cancelled
                } else {
                    VmCallPhase::Completed
                };
                entry.finished_at_ms = Some(now_unix_ms());
                entry.outcome = Some(reply.outcome.wire());
                entry.summary = Some(bounded(&reply.summary, 256));
            }
        }
        self.changed.notify_all();
    }

    pub(super) fn fail_to_queue(&self, operation_id: &str, summary: &str) {
        if let Ok(mut state) = self.state.lock() {
            if let Some(entry) = state
                .calls
                .iter_mut()
                .find(|entry| entry.operation_id == operation_id)
            {
                entry.phase = VmCallPhase::Completed;
                entry.finished_at_ms = Some(now_unix_ms());
                entry.outcome = Some(VmPortalOutcome::Failed.wire());
                entry.summary = Some(summary.to_owned());
            }
        }
        self.changed.notify_all();
    }

    pub(super) fn record(&self, operation_id: &str, authority: VmAuthority) -> Option<Value> {
        self.state.lock().ok()?.calls.iter().find_map(|entry| {
            (entry.operation_id == operation_id && entry.authority == authority)
                .then(|| entry.json())
        })
    }

    pub(super) fn status(&self, authority: Option<VmAuthority>) -> Value {
        let Some(authority) = authority else {
            return json!({
                "capacity": VM_WORK_QUEUE_CAPACITY,
                "active": null,
                "queued": [],
                "recent": [],
            });
        };
        let Ok(state) = self.state.lock() else {
            return json!({"capacity": VM_WORK_QUEUE_CAPACITY, "active": null, "queued": [], "recent": []});
        };
        let relevant = state
            .calls
            .iter()
            .filter(|entry| entry.authority == authority)
            .collect::<Vec<_>>();
        let active = relevant
            .iter()
            .find(|entry| entry.phase == VmCallPhase::Running)
            .map(|entry| entry.json());
        let queued = relevant
            .iter()
            .filter(|entry| entry.phase == VmCallPhase::Queued)
            .map(|entry| entry.json())
            .collect::<Vec<_>>();
        let recent = relevant
            .iter()
            .rev()
            .filter(|entry| entry.phase.terminal())
            .take(4)
            .map(|entry| entry.json())
            .collect::<Vec<_>>();
        json!({
            "capacity": VM_WORK_QUEUE_CAPACITY,
            "active": active,
            "queued": queued,
            "recent": recent,
        })
    }

    pub(super) fn cancel(
        &self,
        operation_id: &str,
        authority: VmAuthority,
    ) -> Option<(Value, bool)> {
        let mut state = self.state.lock().ok()?;
        let entry = state
            .calls
            .iter_mut()
            .find(|entry| entry.operation_id == operation_id && entry.authority == authority)?;
        let requested_now = !entry.phase.terminal();
        if requested_now {
            entry
                .cancel
                .store(true, std::sync::atomic::Ordering::Release);
            entry.cancellation_requested = true;
            if entry.phase == VmCallPhase::Queued {
                entry.phase = VmCallPhase::Cancelled;
                entry.finished_at_ms = Some(now_unix_ms());
                entry.outcome = Some(VmPortalOutcome::Refused.wire());
                entry.summary =
                    Some("The queued VM call was cancelled before it started.".to_owned());
            }
        }
        let answer = entry.json();
        drop(state);
        self.changed.notify_all();
        Some((answer, requested_now))
    }

    pub(super) fn wait(
        &self,
        operation_id: &str,
        authority: VmAuthority,
        timeout_ms: u64,
    ) -> Option<(Value, bool, Duration)> {
        let started = VM_CALL_WAIT.now();
        let deadline = started + Duration::from_millis(timeout_ms);
        let state = self.state.lock().ok()?;
        let (state, _) = seeddesk_wait::wait_condvar_until(
            &self.changed,
            state,
            &|| {
                let now = VM_CALL_WAIT.now();
                (now < deadline).then(|| deadline.saturating_duration_since(now))
            },
            |state| {
                state
                    .calls
                    .iter()
                    .find(|entry| {
                        entry.operation_id == operation_id && entry.authority == authority
                    })
                    .is_none_or(|entry| entry.phase.terminal())
            },
        );
        let entry = state
            .calls
            .iter()
            .find(|entry| entry.operation_id == operation_id && entry.authority == authority)?;
        Some((
            entry.json(),
            entry.phase.terminal(),
            VM_CALL_WAIT.since(started),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::{test_budget, test_deadline};
    use crate::{
        vm_bridge::{VmPortalOutcome, VmPortalReply, VmToolRequest},
        vm_lease::VmAuthority,
    };

    use crate::vm_controller::gateway::VmGateway;
    use serde_json::{json, Value};
    use std::{sync::Arc, time::Duration};

    #[test]
    fn guest_calls_queue_report_progress_and_cancel_before_execution() {
        let gateway = Arc::new(VmGateway::new());
        let authority = VmAuthority {
            epoch: 7,
            incarnation: 11,
        };
        let (jobs, incoming) = crate::events::mpsc::sync_channel(VM_WORK_QUEUE_CAPACITY);
        gateway.publish(
            Some((authority, jobs)),
            None,
            None,
            json!({"phase": "ready"}),
        );

        let first_gateway = Arc::clone(&gateway);
        let first = std::thread::spawn(move || {
            first_gateway.answer(&VmToolRequest::Snapshot { output: 0 })
        });
        let first_job = incoming
            .recv_timeout(test_budget(Duration::from_secs(1)))
            .unwrap();
        let first_call = first_job.call.as_ref().expect("agent jobs carry a receipt");
        assert!(first_call.begin());

        let second_gateway = Arc::clone(&gateway);
        let second = std::thread::spawn(move || {
            second_gateway.answer(&VmToolRequest::Snapshot { output: 0 })
        });
        let deadline = test_deadline(Duration::from_secs(1));
        let queued_id = loop {
            let status = gateway.answer(&VmToolRequest::Status);
            assert_eq!(status.data["guest_calls"]["active"]["tool"], "snapshot");
            if let Some(id) = status.data["guest_calls"]["queued"]
                .as_array()
                .and_then(|queued| queued.first())
                .and_then(|call| call["operation_id"].as_str())
            {
                break id.to_owned();
            }
            assert!(
                seeddesk_test_seal::hang_guard::now() < deadline,
                "the second call was never queued"
            );
            std::thread::yield_now();
        };

        let cancelled = gateway.answer(&VmToolRequest::CancelCall {
            operation_id: queued_id.clone(),
        });
        assert_eq!(cancelled.outcome, VmPortalOutcome::Ok);
        assert_eq!(cancelled.data["call"]["phase"], "cancelled");
        assert!(cancelled.summary.contains("before it started"));

        let first_reply = VmPortalReply::new(VmPortalOutcome::Ok, "first complete", json!({}));
        first_call.finish(&first_reply, false);
        first_job.reply.try_send(first_reply).unwrap();
        let first_answer = first.join().unwrap();
        assert_eq!(first_answer.outcome, VmPortalOutcome::Ok);
        let first_id = first_answer.data["call"]["operation_id"]
            .as_str()
            .unwrap()
            .to_owned();

        let second_job = incoming
            .recv_timeout(test_budget(Duration::from_secs(1)))
            .unwrap();
        assert!(
            !second_job.call.as_ref().unwrap().begin(),
            "a cancelled queued call reached execution"
        );
        second_job
            .reply
            .try_send(VmPortalReply::new(
                VmPortalOutcome::Refused,
                "cancelled before start",
                json!({}),
            ))
            .unwrap();
        assert_eq!(second.join().unwrap().outcome, VmPortalOutcome::Refused);

        let waited = gateway.answer(&VmToolRequest::WaitCall {
            operation_id: first_id.clone(),
            timeout_ms: 10,
        });
        assert_eq!(waited.outcome, VmPortalOutcome::Ok);
        assert_eq!(waited.data["completed"], true);
        assert_eq!(waited.data["call"]["phase"], "completed");

        gateway.publish(
            None,
            None,
            Some((
                VmPortalOutcome::Revoked,
                "the VM lab grant ended".to_owned(),
            )),
            json!({"phase": "off", "granted": false}),
        );
        let stale = gateway.answer(&VmToolRequest::WaitCall {
            operation_id: first_id,
            timeout_ms: 10,
        });
        assert_eq!(stale.outcome, VmPortalOutcome::Revoked);
        let status = gateway.answer(&VmToolRequest::Status);
        assert_eq!(status.data["guest_calls"]["active"], Value::Null);
        assert_eq!(status.data["guest_calls"]["queued"], json!([]));
        assert_eq!(status.data["guest_calls"]["recent"], json!([]));
    }

    #[test]
    fn gateway_wait_receipts_are_revalidated_without_the_mcp_parser() {
        let gateway = VmGateway::new();
        let invalid_id = gateway.answer(&VmToolRequest::WaitCall {
            operation_id: "not-a-receipt".to_owned(),
            timeout_ms: 10,
        });
        assert_eq!(invalid_id.outcome, VmPortalOutcome::Refused);

        let oversized = gateway.answer(&VmToolRequest::WaitCall {
            operation_id: "a".repeat(crate::vm_bridge::VM_CALL_OPERATION_ID_BYTES),
            timeout_ms: crate::vm_bridge::MAX_VM_CALL_WAIT_MS + 1,
        });
        assert_eq!(oversized.outcome, VmPortalOutcome::Refused);
    }
}

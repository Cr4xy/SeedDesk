//! Per-chat lanes on a worker pool serialize each chat's exchanges in admission order (as hosts
//! expect) without blocking other chats—a shared worker let a hung host stall all chats for 20s
//! (status) or 15m (merge). Within a chat, person decisions jump ahead of queued status checks.

use super::chat_catalog::execute_frontend_host_operation;
use super::*;
use crate::{diagnostic_timing, report_preview_step, PreviewStep};
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
};

pub(crate) struct HostOperationQueue {
    lanes: Arc<HostLanes>,
}

/// Workers' end of the lanes (or held by a test using Self::try_recv). Dropping the last worker's
/// intake notifies the window that no worker remains to carry exchanges out.
pub(crate) struct HostOperationIntake {
    lanes: Arc<HostLanes>,
}

struct HostLanes {
    table: Mutex<LaneTable>,
    /// Raised when an exchange is admitted or a lane comes free, and when the
    /// window has gone.
    ready: Condvar,
}

#[derive(Default)]
pub(crate) struct LaneTable {
    lanes: BTreeMap<String, Lane>,
    next_sequence: u64,
    window_gone: bool,
    workers_gone: bool,
}

#[derive(Default)]
struct Lane {
    waiting: VecDeque<Waiting>,
    /// A worker is carrying one of this chat's exchanges out, so nothing else
    /// of this chat's may start until it has handed that result back.
    busy: bool,
}

struct Waiting {
    /// When the window admitted it, among every chat's exchanges: the lanes
    /// a worker could take up next are served oldest first.
    sequence: u64,
    request: FrontendHostOperationRequest,
}

pub(crate) fn host_operation_queue() -> (HostOperationQueue, HostOperationIntake) {
    let lanes = Arc::new(HostLanes {
        table: Mutex::new(LaneTable::default()),
        ready: Condvar::new(),
    });
    (
        HostOperationQueue {
            lanes: Arc::clone(&lanes),
        },
        HostOperationIntake { lanes },
    )
}

/// Whether `command` is a status check the window repeats on its own, rather
/// than something a person or an agent asked for.
pub(crate) fn is_routine_host_operation(command: &ChatHostWireCommand) -> bool {
    matches!(command, ChatHostWireCommand::Snapshot { .. })
}

impl HostLanes {
    fn table(&self) -> MutexGuard<'_, LaneTable> {
        // Nothing holds the table across anything that can panic half way
        // through a change to it, so what a panicking holder left is whole.
        self.table.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl LaneTable {
    /// Admit `request` to its chat's lane, or hand it back: `Full` when that
    /// lane already holds [`MAX_WAITING_HOST_OPERATIONS_PER_CHAT`], or a
    /// status check while one is already waiting there; `Disconnected` once
    /// no worker is left.
    #[allow(clippy::result_large_err)] // Hands the request back as `SyncSender::try_send` does.
    pub(crate) fn admit(
        &mut self,
        request: FrontendHostOperationRequest,
    ) -> Result<(), TrySendError<FrontendHostOperationRequest>> {
        if self.workers_gone {
            return Err(TrySendError::Disconnected(request));
        }
        let routine = is_routine_host_operation(&request.command);
        let lane = self.lanes.entry(request.identity.clone()).or_default();
        if lane.waiting.len() >= MAX_WAITING_HOST_OPERATIONS_PER_CHAT
            || (routine
                && lane
                    .waiting
                    .iter()
                    .any(|waiting| is_routine_host_operation(&waiting.request.command)))
        {
            return Err(TrySendError::Full(request));
        }
        let sequence = self.next_sequence;
        self.next_sequence += 1;
        lane.waiting.push_back(Waiting { sequence, request });
        Ok(())
    }

    /// Returns the earliest-admitted exchange among non-busy chats. Workers pass claim=true until
    /// Self::finish; tests pass claim=false because they answer in any order.
    pub(crate) fn take(&mut self, claim: bool) -> Option<FrontendHostOperationRequest> {
        let (identity, position) = self
            .lanes
            .iter()
            .filter(|(_, lane)| !lane.busy)
            .filter_map(|(identity, lane)| {
                let position = lane.next()?;
                Some((lane.waiting[position].sequence, identity, position))
            })
            .min_by_key(|(sequence, _, _)| *sequence)
            .map(|(_, identity, position)| (identity.clone(), position))?;
        let lane = self.lanes.get_mut(&identity)?;
        let waiting = lane.waiting.remove(position)?;
        if claim {
            lane.busy = true;
        } else if lane.waiting.is_empty() {
            self.lanes.remove(&identity);
        }
        Some(waiting.request)
    }

    pub(crate) fn finish(&mut self, identity: &str) {
        let Some(lane) = self.lanes.get_mut(identity) else {
            return;
        };
        lane.busy = false;
        if lane.waiting.is_empty() {
            self.lanes.remove(identity);
        }
    }
}

impl Lane {
    /// Where the exchange to carry out next waits: the oldest, unless a
    /// person's decision waits behind nothing but status checks, which it
    /// goes ahead of.
    fn next(&self) -> Option<usize> {
        let first_asked = self
            .waiting
            .iter()
            .position(|waiting| !is_routine_host_operation(&waiting.request.command));
        match first_asked {
            Some(position)
                if super::decisions::is_person_decision(
                    &self.waiting[position].request.command,
                ) =>
            {
                Some(position)
            }
            _ => (!self.waiting.is_empty()).then_some(0),
        }
    }
}

impl HostOperationQueue {
    /// Admit `request`, or hand it back as [`LaneTable::admit`] says. Never
    /// waits for a host: the table is only ever held for a moment.
    #[allow(clippy::result_large_err)] // Hands the request back as `SyncSender::try_send` does.
    pub(crate) fn try_send(
        &self,
        request: FrontendHostOperationRequest,
    ) -> Result<(), TrySendError<FrontendHostOperationRequest>> {
        let admitted = self.lanes.table().admit(request);
        if admitted.is_ok() {
            self.lanes.ready.notify_one();
        }
        admitted
    }
}

impl Drop for HostOperationQueue {
    fn drop(&mut self) {
        self.lanes.table().window_gone = true;
        self.lanes.ready.notify_all();
    }
}

impl HostOperationIntake {
    #[cfg(test)]
    pub(crate) fn try_recv(&self) -> Option<FrontendHostOperationRequest> {
        self.lanes.table().take(false)
    }

    /// Wait for the next exchange this worker may carry out, claiming its
    /// chat; `None` once the window has gone.
    fn next_exchange(&self) -> Option<LaneClaim<'_>> {
        let mut table = self.lanes.table();
        loop {
            if let Some(request) = table.take(true) {
                return Some(LaneClaim {
                    lanes: self.lanes.as_ref(),
                    identity: request.identity.clone(),
                    request: Some(request),
                });
            }
            if table.window_gone {
                return None;
            }
            table = self
                .lanes
                .ready
                .wait(table)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl Drop for HostOperationIntake {
    fn drop(&mut self) {
        self.lanes.table().workers_gone = true;
    }
}

/// One worker's hold on one chat's lane. Letting it go — after the result
/// is handed back, or when the worker ends some other way — lets the chat's
/// next exchange start.
struct LaneClaim<'a> {
    lanes: &'a HostLanes,
    identity: String,
    request: Option<FrontendHostOperationRequest>,
}

impl Drop for LaneClaim<'_> {
    fn drop(&mut self) {
        self.lanes.table().finish(&self.identity);
        self.lanes.ready.notify_one();
    }
}

pub(crate) fn spawn_frontend_host_operation_pump(
    store: ChatStore,
    requests: HostOperationIntake,
    results: SyncSender<FrontendHostOperationResult>,
) -> Result<()> {
    let intake = Arc::new(requests);
    for _ in 0..HOST_OPERATION_WORKERS {
        let intake = Arc::clone(&intake);
        let store = store.clone();
        let results = results.clone();
        thread::Builder::new()
            .name("mutator-host-operations".to_owned())
            .spawn(move || serve_host_lanes(&intake, &store, &results))
            .context("start the window's chat-host workers")?;
    }
    Ok(())
}

fn serve_host_lanes(
    intake: &HostOperationIntake,
    store: &ChatStore,
    results: &SyncSender<FrontendHostOperationResult>,
) {
    while let Some(mut claim) = intake.next_exchange() {
        let Some(request) = claim.request.take() else {
            continue;
        };
        let taken_at = seeddesk_core::clock::measurement();
        let admitted_at = request.admitted_at;
        let kind = request.command.kind();
        let previewing = matches!(
            request.command,
            ChatHostWireCommand::Candidate {
                action: CandidateAction::Try,
                ..
            }
        );
        if previewing {
            report_preview_step(&request.identity, PreviewStep::Queued, admitted_at, true);
        }
        let result = execute_frontend_host_operation(store, request);
        if previewing {
            report_preview_step(
                &result.identity,
                PreviewStep::Answered,
                admitted_at,
                result.response.as_ref().is_ok_and(|response| response.ok),
            );
        }
        let outcome = match &result.response {
            Ok(response) if response.ok => "answered",
            Ok(_) => "refused",
            Err(_) => "failed",
        };
        if let Some(line) = slow_host_exchange_line(
            &result.identity,
            kind,
            taken_at.saturating_duration_since(admitted_at),
            seeddesk_core::clock::measured_since(taken_at),
            outcome,
        ) {
            let _ = diagnostic_timing(line);
        }
        // The result goes back before the lane comes free, so a chat's
        // results reach the window in the order its exchanges were made.
        if results.send(result).is_err() {
            return;
        }
        drop(claim);
    }
}

/// Formats a journal line when wait >= HOST_EXCHANGE_SLOW_AFTER (lane wait, host duration, kind,
/// outcome), or None. The safe diagnostic feed keeps these metrics and drops the chat identity.
pub(crate) fn slow_host_exchange_line(
    identity: &str,
    kind: &'static str,
    queue: Duration,
    exchange: Duration,
    outcome: &'static str,
) -> Option<String> {
    let elapsed = queue.saturating_add(exchange);
    (elapsed >= HOST_EXCHANGE_SLOW_AFTER).then(|| {
        format!(
            "mutator_host_exchange_slow elapsed_ms={} queue_ms={} exchange_ms={} kind={kind} outcome={outcome} chat={identity}\n",
            elapsed.as_millis(),
            queue.as_millis(),
            exchange.as_millis(),
        )
    })
}

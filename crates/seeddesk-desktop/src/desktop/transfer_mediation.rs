//! File-transfer policy and leases stay in this generation. The broker only
//! owns exact receives, bounded payload delivery and its delivery receipts.
use super::*;
use seeddesk_core::desktop_protocol::{
    TransferBytes, TransferMediationDelivery, TransferMediationRequest, TransferMediationResult,
    MAX_TRANSFER_MEDIATIONS,
};
use std::{
    os::fd::AsFd,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::JoinHandle,
};

pub(super) const TRANSFER_WAKE: &[u8] = br#"{"service":"transfer_mediation_turn","version":1}"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TransferPhase {
    Preparing,
    Asking,
    AwaitingReceipt { bytes: usize },
    Delivered,
    Retiring,
}
impl TransferPhase {
    fn asking(&mut self) -> bool {
        if *self != Self::Preparing {
            return false;
        }
        *self = Self::Asking;
        true
    }
    fn answered(&mut self) -> bool {
        if *self != Self::Asking {
            return false;
        }
        *self = Self::Preparing;
        true
    }
    fn prepared(&mut self, bytes: usize) -> bool {
        if *self != Self::Preparing || bytes == 0 {
            return false;
        }
        *self = Self::AwaitingReceipt { bytes };
        true
    }
    fn delivered(&mut self, outcome: TransferMediationDelivery) -> bool {
        let Self::AwaitingReceipt { bytes } = *self else {
            return false;
        };
        if outcome
            == (TransferMediationDelivery::Delivered {
                bytes_written: bytes,
            })
        {
            *self = Self::Delivered;
            true
        } else {
            *self = Self::Retiring;
            false
        }
    }
}
struct TransferControl {
    cancelled: AtomicBool,
    approved: AtomicBool,
    stop: seeddesk_wait::Flag,
    answered: seeddesk_wait::Flag,
    delivered: seeddesk_wait::Flag,
}
impl TransferControl {
    fn new() -> std::io::Result<Self> {
        Ok(Self {
            cancelled: AtomicBool::new(false),
            approved: AtomicBool::new(false),
            stop: seeddesk_wait::Flag::new()?,
            answered: seeddesk_wait::Flag::new()?,
            delivered: seeddesk_wait::Flag::new()?,
        })
    }
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        self.stop.raise();
    }
}
enum TransferResult {
    Asks {
        recipient: String,
        places: Vec<OwnFilesTransferPlace>,
        more: usize,
        strongest: Option<seeddesk_core::protected_places::Standing>,
    },
    Prepared(TransferBytes),
    Refused,
    Closed,
}
struct TransferWorker {
    request: u64,
    phase: TransferPhase,
    control: Arc<TransferControl>,
    results: mpsc::Receiver<TransferResult>,
    thread: JoinHandle<()>,
}
thread_local! {
    static TRANSFER_WORKERS: RefCell<Vec<TransferWorker>> = const { RefCell::new(Vec::new()) };
}

pub(super) fn notify_transfer_turn(cancelled: &AtomicBool) {
    // No payload or token travels through this nudge. The broker authenticates
    // the caller against the exact active generation process.
    let uid = unsafe { libc::getuid() };
    let _ = seeddesk_core::desktop_service::call_from_active_desktop(
        &seeddesk_core::desktop_service::socket_path(uid),
        TRANSFER_WAKE,
        None,
        Duration::from_secs(5),
        cancelled,
    );
}

fn run_transfer(
    request: TransferMediationRequest,
    recipient_label: String,
    control: Arc<TransferControl>,
    results: mpsc::SyncSender<TransferResult>,
) {
    let pin = || -> Result<(
        crate::portal_documents::DocumentEndpoint,
        crate::portal_documents::file_transfer::PinnedTransfer,
    )> {
        let source = crate::portal_documents::DocumentEndpoint::registered(&request.source.bus)?;
        let recipient =
            crate::portal_documents::DocumentEndpoint::registered(&request.recipient.bus)?;
        let key = std::str::from_utf8(request.bytes.as_slice())?;
        let places = protected_places();
        let pinned = crate::portal_documents::file_transfer::pin_source(
            &source,
            &recipient,
            key,
            &control.cancelled,
            &places,
        )?;
        Ok((recipient, pinned))
    };
    let Ok((recipient, mut pinned)) = pin() else {
        drop(request);
        let _ = results.send(TransferResult::Refused);
        notify_transfer_turn(&control.cancelled);
        return;
    };
    // Release the original key immediately; it is never read or submitted again.
    drop(request);
    if !pinned.protected_places().is_empty() {
        let (places, more, strongest) = summarize_transfer_places(pinned.protected_places());
        if control.cancelled.load(Ordering::Acquire)
            || results
                .send(TransferResult::Asks {
                    recipient: recipient_label,
                    places,
                    more,
                    strongest,
                })
                .is_err()
        {
            return;
        }
        notify_transfer_turn(&control.cancelled);
        loop {
            if control.cancelled.load(Ordering::Acquire)
                || pinned.source_is_closed().unwrap_or(true)
            {
                let _ = results.send(TransferResult::Refused);
                notify_transfer_turn(&control.cancelled);
                return;
            }
            if control.answered.is_raised() {
                break;
            }
            let waits = [
                (control.stop.as_fd(), seeddesk_wait::Interest::Readable),
                (control.answered.as_fd(), seeddesk_wait::Interest::Readable),
                (pinned.source_wait_fd(), seeddesk_wait::Interest::Readable),
            ];
            if seeddesk_wait::first_ready(&waits, &seeddesk_wait::Forever).is_err() {
                let _ = results.send(TransferResult::Refused);
                notify_transfer_turn(&control.cancelled);
                return;
            }
        }
        if control.cancelled.load(Ordering::Acquire) || !control.approved.load(Ordering::Acquire) {
            let _ = results.send(TransferResult::Refused);
            notify_transfer_turn(&control.cancelled);
            return;
        }
    }
    let Ok(prepared) = pinned.deliver_to(&recipient, &control.cancelled) else {
        let _ = results.send(TransferResult::Refused);
        notify_transfer_turn(&control.cancelled);
        return;
    };
    let bytes = TransferBytes::new(prepared.key().as_bytes().to_vec());
    let mut lease = prepared.into_lease();
    let Ok(bytes) = bytes else {
        let _ = lease.stop();
        return;
    };
    if control.cancelled.load(Ordering::Acquire)
        || results.send(TransferResult::Prepared(bytes)).is_err()
    {
        let _ = lease.stop();
        return;
    }
    notify_transfer_turn(&control.cancelled);
    let mut delivered = false;
    loop {
        if control.cancelled.load(Ordering::Acquire) || lease.is_closed().unwrap_or(true) {
            break;
        }
        if !delivered && control.delivered.is_raised() {
            delivered = true;
        }
        let descriptors = lease.wait_fds();
        let mut waits = vec![(control.stop.as_fd(), seeddesk_wait::Interest::Readable)];
        if !delivered {
            waits.push((control.delivered.as_fd(), seeddesk_wait::Interest::Readable));
        }
        waits.extend(
            descriptors
                .into_iter()
                .map(|fd| (fd, seeddesk_wait::Interest::Readable)),
        );
        if seeddesk_wait::first_ready(&waits, &seeddesk_wait::Forever).is_err() {
            break;
        }
    }
    let _ = lease.stop();
    let _ = results.send(TransferResult::Closed);
    notify_transfer_turn(&control.cancelled);
}

fn refuse_transfer(request: u64) -> DesktopAction {
    DesktopAction::CompleteTransferMediation {
        request,
        result: TransferMediationResult::Refused,
    }
}
fn release_transfer(request: u64) -> DesktopAction {
    DesktopAction::ReleaseTransferMediation { request }
}

pub(super) fn begin_transfer_mediation(
    state: &DesktopState,
    request: TransferMediationRequest,
) -> DesktopAction {
    let id = request.request;
    if request.validate().is_err()
        || generation_state(state).locked()
        || request.rule.mime_type != crate::portal_documents::file_transfer::MIME_TYPE
        || seeddesk_core::authentication::forbid_core_dumps().is_err()
        || TRANSFER_WORKERS.with(|workers| {
            workers.borrow().len() >= MAX_TRANSFER_MEDIATIONS
                || workers.borrow().iter().any(|worker| worker.request == id)
        })
    {
        return refuse_transfer(id);
    }
    let Ok(control) = TransferControl::new().map(Arc::new) else {
        return refuse_transfer(id);
    };
    let recipient_label = seeddesk_ui::hidden_characters::on_one_line(&shortcut_application_label(
        &request.recipient.application_id,
    ))
    .into_owned();
    let (send, results) = mpsc::sync_channel(4);
    let stop = control.clone();
    let thread = std::thread::Builder::new()
        .name("file-transfer".into())
        .spawn(move || run_transfer(request, recipient_label, stop, send));
    let Ok(thread) = thread else {
        return refuse_transfer(id);
    };
    TRANSFER_WORKERS.with(|workers| {
        workers.borrow_mut().push(TransferWorker {
            request: id,
            phase: TransferPhase::Preparing,
            control,
            results,
            thread,
        })
    });
    DesktopAction::None
}

pub(super) fn transfer_mediation_delivered(
    request: u64,
    outcome: TransferMediationDelivery,
) -> DesktopAction {
    TRANSFER_WORKERS.with(|workers| {
        let mut workers = workers.borrow_mut();
        let Some(worker) = workers.iter_mut().find(|worker| worker.request == request) else {
            return release_transfer(request);
        };
        if worker.control.cancelled.load(Ordering::Acquire) {
            return release_transfer(request);
        }
        if worker.phase.delivered(outcome) {
            worker.control.delivered.raise();
            DesktopAction::None
        } else {
            worker.control.cancel();
            worker.phase = TransferPhase::Retiring;
            release_transfer(request)
        }
    })
}

fn remove_own_files_transfer(state: &mut DesktopState, request: u64) -> bool {
    if !generation_state(state)
        .own_files_transfers
        .iter()
        .any(|entry| entry.request == request)
    {
        return false;
    }
    update_generation_state(state, |generation| {
        generation
            .own_files_transfers
            .retain(|entry| entry.request != request);
    });
    true
}

/// Drops any drag-transfer cards that have no live worker in this process
/// (for example after a generation reload).
pub(super) fn clear_orphaned_own_files_transfers(state: &mut DesktopState) {
    let live: BTreeSet<u64> = TRANSFER_WORKERS.with(|workers| {
        workers
            .borrow()
            .iter()
            .filter(|worker| worker.phase == TransferPhase::Asking)
            .map(|worker| worker.request)
            .collect()
    });
    if generation_state(state)
        .own_files_transfers
        .iter()
        .any(|entry| !live.contains(&entry.request))
    {
        update_generation_state(state, |generation| {
            generation
                .own_files_transfers
                .retain(|entry| live.contains(&entry.request));
        });
    }
}

/// Carries out the person's answer on a dragged-files card: **Allow** unblocks
/// the waiting worker to deliver descriptors to the destination portal; **Don't
/// allow** ends the transfer without ever contacting the destination portal.
pub(super) fn decide_own_files_transfer(
    state: &mut DesktopState,
    request: u64,
    allow: bool,
) -> DesktopAction {
    if !remove_own_files_transfer(state, request) {
        return DesktopAction::None;
    }
    TRANSFER_WORKERS.with(|workers| {
        let mut workers = workers.borrow_mut();
        if let Some(worker) = workers.iter_mut().find(|worker| worker.request == request) {
            if worker.phase == TransferPhase::Asking {
                if allow && worker.phase.answered() {
                    worker.control.approved.store(true, Ordering::Release);
                    worker.control.answered.raise();
                    return DesktopAction::None;
                }
                worker.phase = TransferPhase::Retiring;
                worker.control.cancel();
                return refuse_transfer(request);
            }
        }
        if allow {
            DesktopAction::None
        } else {
            refuse_transfer(request)
        }
    })
}

pub(super) fn end_transfer_mediation(state: &mut DesktopState, request: u64) {
    remove_own_files_transfer(state, request);
    TRANSFER_WORKERS.with(|workers| {
        for worker in workers
            .borrow_mut()
            .iter_mut()
            .filter(|worker| worker.request == request)
        {
            worker.phase = TransferPhase::Retiring;
            worker.control.cancel();
        }
    });
}

pub(super) fn poll_transfer_mediations(state: &mut DesktopState) -> DesktopAction {
    let locked = generation_state(state).locked();
    let mut added_cards: Vec<OwnFilesTransfer> = Vec::new();
    let mut removed_cards: Vec<u64> = Vec::new();
    let actions = TRANSFER_WORKERS.with(|workers| {
        let mut workers = workers.borrow_mut();
        let mut actions = Vec::new();
        let mut index = 0;
        while index < workers.len() {
            let worker = &mut workers[index];
            if locked && worker.phase != TransferPhase::Retiring {
                worker.phase = TransferPhase::Retiring;
                worker.control.cancel();
                removed_cards.push(worker.request);
                actions.push(release_transfer(worker.request));
            }
            while let Ok(result) = worker.results.try_recv() {
                if worker.phase == TransferPhase::Retiring
                    || worker.control.cancelled.load(Ordering::Acquire)
                {
                    continue;
                }
                match result {
                    TransferResult::Asks {
                        recipient,
                        places,
                        more,
                        strongest,
                    } if worker.phase.asking() => {
                        added_cards.push(OwnFilesTransfer {
                            request: worker.request,
                            recipient,
                            places,
                            more,
                            strongest,
                        });
                    }
                    TransferResult::Prepared(bytes) if worker.phase.prepared(bytes.len()) => {
                        removed_cards.push(worker.request);
                        actions.push(DesktopAction::CompleteTransferMediation {
                            request: worker.request,
                            result: TransferMediationResult::Prepared { bytes },
                        });
                    }
                    TransferResult::Refused => {
                        worker.phase = TransferPhase::Retiring;
                        removed_cards.push(worker.request);
                        actions.push(refuse_transfer(worker.request));
                    }
                    TransferResult::Closed => {
                        worker.phase = TransferPhase::Retiring;
                        removed_cards.push(worker.request);
                        actions.push(release_transfer(worker.request));
                    }
                    _ => {
                        worker.control.cancel();
                        worker.phase = TransferPhase::Retiring;
                        removed_cards.push(worker.request);
                        actions.push(release_transfer(worker.request));
                    }
                }
            }
            if workers[index].thread.is_finished() {
                let worker = workers.remove(index);
                let _ = worker.thread.join();
                removed_cards.push(worker.request);
                if worker.phase != TransferPhase::Retiring {
                    actions.push(release_transfer(worker.request));
                }
            } else {
                index += 1;
            }
        }
        desktop_actions(actions)
    });
    if !added_cards.is_empty() || !removed_cards.is_empty() {
        update_generation_state(state, |generation| {
            for request in &removed_cards {
                generation
                    .own_files_transfers
                    .retain(|entry| entry.request != *request);
            }
            for card in added_cards {
                if !removed_cards.contains(&card.request)
                    && !generation
                        .own_files_transfers
                        .iter()
                        .any(|entry| entry.request == card.request)
                {
                    generation.own_files_transfers.push(card);
                }
            }
        });
    }
    actions
}

pub(super) fn transfer_mediation_wake_pending() -> bool {
    TRANSFER_WORKERS.with(|workers| {
        workers.borrow().iter().any(|worker| {
            !matches!(
                worker.phase,
                TransferPhase::Delivered | TransferPhase::Asking
            )
        })
    })
}

pub(super) fn schedule_transfer_mediation_wake(state: &mut DesktopState) {
    // A delivered lease or waiting card waits on sockets or the person's
    // answer and nudges on change. Poll only preparation/receipt/reaping work
    // if that nudge fails.
    if transfer_mediation_wake_pending() {
        request_wake(state, 50_000);
    }
}

/// Starts a deterministic in-process transfer worker that immediately asks on
/// the protected card and finishes with `prepared_key` when allowed.
#[cfg(test)]
pub(super) fn start_test_asking_transfer(
    request: u64,
    recipient: &str,
    raw_places: Vec<(PathBuf, seeddesk_core::protected_places::Standing)>,
    prepared_key: &'static [u8],
) -> Arc<seeddesk_wait::Flag> {
    let control = Arc::new(TransferControl::new().unwrap());
    let done = Arc::new(seeddesk_wait::Flag::new().unwrap());
    let (send, results) = mpsc::sync_channel(4);
    let (places, more, strongest) = summarize_transfer_places(&raw_places);
    send.send(TransferResult::Asks {
        recipient: recipient.to_owned(),
        places,
        more,
        strongest,
    })
    .unwrap();
    let worker_control = control.clone();
    let worker_done = done.clone();
    let thread = std::thread::Builder::new()
        .name("file-transfer-test".into())
        .spawn(move || {
            loop {
                if worker_control.cancelled.load(Ordering::Acquire) {
                    let _ = send.send(TransferResult::Refused);
                    worker_done.raise();
                    return;
                }
                if worker_control.answered.is_raised() {
                    break;
                }
                let waits = [
                    (
                        worker_control.stop.as_fd(),
                        seeddesk_wait::Interest::Readable,
                    ),
                    (
                        worker_control.answered.as_fd(),
                        seeddesk_wait::Interest::Readable,
                    ),
                ];
                let _ = seeddesk_wait::first_ready(&waits, &seeddesk_wait::Forever);
            }
            if worker_control.cancelled.load(Ordering::Acquire)
                || !worker_control.approved.load(Ordering::Acquire)
            {
                let _ = send.send(TransferResult::Refused);
                worker_done.raise();
                return;
            }
            let _ = send.send(TransferResult::Prepared(
                TransferBytes::new(prepared_key.to_vec()).unwrap(),
            ));
            worker_done.raise();
            let waits = [(
                worker_control.stop.as_fd(),
                seeddesk_wait::Interest::Readable,
            )];
            let _ = seeddesk_wait::first_ready(&waits, &seeddesk_wait::Forever);
        })
        .unwrap();
    TRANSFER_WORKERS.with(|workers| {
        workers.borrow_mut().push(TransferWorker {
            request,
            phase: TransferPhase::Preparing,
            control,
            results,
            thread,
        });
    });
    done
}

#[cfg(test)]
pub(super) fn reset_transfer_workers_for_test() {
    TRANSFER_WORKERS.with(|workers| {
        let workers = std::mem::take(&mut *workers.borrow_mut());
        for worker in &workers {
            worker.control.cancel();
        }
        for worker in workers {
            let _ = worker.thread.join();
        }
    });
}

pub(super) struct TransferMediationLifetime;
impl Drop for TransferMediationLifetime {
    fn drop(&mut self) {
        TRANSFER_WORKERS.with(|workers| {
            let workers = std::mem::take(&mut *workers.borrow_mut());
            for worker in &workers {
                worker.control.cancel();
            }
            for worker in workers {
                let _ = worker.thread.join();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_transfer_lease_requires_its_whole_delivery_receipt() {
        let mut phase = TransferPhase::Preparing;
        assert!(!phase.delivered(TransferMediationDelivery::Delivered { bytes_written: 7 }));
        assert!(phase.prepared(7));
        assert!(!phase.prepared(7));
        assert!(!phase.delivered(TransferMediationDelivery::Delivered { bytes_written: 6 }));
        assert_eq!(phase, TransferPhase::Retiring);
        assert!(!phase.delivered(TransferMediationDelivery::Delivered { bytes_written: 7 }));
        let mut phase = TransferPhase::Preparing;
        assert!(phase.prepared(7));
        assert!(phase.delivered(TransferMediationDelivery::Delivered { bytes_written: 7 }));
        assert_eq!(phase, TransferPhase::Delivered);
        assert!(!phase.prepared(8));
    }
}

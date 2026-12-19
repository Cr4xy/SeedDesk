//! Pure operation policy. The caller owns all native resources, serializes
//! effects and events, and keeps this model alive through UI close/reload.
//! A Snapshot is observation only: it must never be used to recreate leases.

use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Support {
    /// None means the adapter has established exact readable-source handoff.
    pub send_unavailable: Option<String>,
    /// None means fail-closed authorization, cancellation settlement, staging
    /// and no-overwrite publication have all been established by the adapter.
    pub receive_unavailable: Option<String>,
}

impl Default for Support {
    fn default() -> Self {
        Self {
            send_unavailable: Some("The file transfer connection is not ready.".into()),
            receive_unavailable: Some("Safe incoming file transfer is not available.".into()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    Unavailable(String),
    InvalidIdentity,
    /// Observed progress went backwards, changed its size or, for a send,
    /// went past that size.
    InvalidProgress,
    DuplicateRequest,
    Stale,
    WrongPhase,
    InvalidName,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CleanupId {
    pub request: RequestId,
    pub attempt: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    Recovery(recovered::Effect),
    StartSend {
        request: RequestId,
        provider: ProviderId,
        device: DeviceId,
        source: SourceId,
    },
    RegisterAgent(ReceiveConsent),
    /// Keep the agent while incoming work needs its Cancel authority. The
    /// adapter rejects every new authorization after consent ends.
    UnregisterAgent {
        consent: ReceiveConsent,
    },
    /// Always map this to org.bluez.obex.Error.Rejected. Canceled/NoReply are
    /// not a proven rejection on the installed provider.
    Reject(IncomingOffer),
    Authorize {
        offer: IncomingOffer,
        destination: Destination,
    },
    Cancel(TransferId),
    Publish {
        transfer: TransferId,
        destination: Destination,
        data: ReceivedData,
    },
    CancelPublication(TransferId),
    /// Settle in-flight starts/callbacks, release file/directory/cancel leases, remove owned
    /// sessions and private aliases/stages.
    /// Report `Cleaned` only once the ledger is empty; a Cancel ACK or dropped UI connection is
    /// never proof.
    Cleanup {
        ticket: CleanupId,
        transfer: Box<Transfer>,
    },
    /// Settle native transfer resources and preserve only the exact closed
    /// received-data capability. No temporary pathname is exported as access.
    RetainStage {
        ticket: CleanupId,
        transfer: Box<Transfer>,
    },
    /// Secure durable named payload/metadata custody before releasing the
    /// original closed stage. Report Kept only with an exact native receipt.
    KeepStage {
        ticket: CleanupId,
        transfer: Box<Transfer>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderResult {
    Complete {
        bytes: u64,
    },
    CompleteReported {
        advertised_size: u64,
        observed_transferred: u64,
    },
    Cancelled,
    Failed(Failure),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PublicationResult {
    /// Only after the no-replace publication has committed. This wins Stop.
    Published {
        bytes: u64,
    },
    Cancelled,
    Exists,
    Failed(String),
}

#[derive(Default)]
pub struct Model {
    recovered: recovered::State,
    support: Support,
    provider: Option<ProviderId>,
    receive: Option<ReceiveConsent>,
    receive_ready: bool,
    /// Retiring consent still owns the registered agent until incoming work
    /// and pending authorization callbacks have settled.
    retiring: Option<ReceiveConsent>,
    unregister_requested: bool,
    agent_error: Option<String>,
    transfers: BTreeMap<RequestId, Transfer>,
    cleanup: BTreeMap<RequestId, u64>,
    /// O(owners), rather than a tombstone for every completed file.
    admitted: BTreeMap<u64, u64>,
    /// Ordered identity allocations waiting for independent native admission.
    /// No file, consent, device or provider authority is reserved here.
    reserved: BTreeSet<RequestId>,
    provider_settlements: BTreeMap<RequestId, ProviderSettlement>,
    /// Keep replay protection after an observation is acknowledged, O(owners).
    settled_actors: BTreeMap<u64, u64>,
}

impl Model {
    /// Support is the native adapter's established contract, never read from
    /// a client request or inferred from a connected socket. Default refuses
    /// both directions until their actual capabilities have been established.
    pub fn for_transport(support: Support) -> Self {
        Self {
            support,
            ..Self::default()
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            provider: self.provider.clone(),
            receive: self.receive.clone(),
            receive_ready: self.receive_ready,
            retiring_receive: self.retiring.clone(),
            agent_error: self.agent_error.clone(),
            transfers: self.transfers.values().cloned().collect(),
            provider_settlements: self.provider_settlements.values().cloned().collect(),
            recovered: self.recovered.snapshot(),
        }
    }

    /// Dormant model needs no worker, agent, timer or bus connection. Finished
    /// accounting can be shown in a later window without keeping native leases.
    pub fn has_native_work(&self) -> bool {
        self.recovered.has_native_work()
            || self.receive.is_some()
            || self.retiring.is_some()
            || self
                .transfers
                .values()
                .any(|t| !matches!(t.phase, Phase::Finished(_)))
    }

    /// Accept only an authenticated native actor's terminal ownership receipt,
    /// after its per-file cleanup and agent retirement have been accounted for.
    /// External profile uncertainty remains visible without keeping it alive.
    pub fn provider_settled(&mut self, settlement: ProviderSettlement) -> Result<(), Refusal> {
        if !settlement.actor.valid()
            || settlement.provider.as_ref().is_some_and(|p| !p.valid())
            || matches!(&settlement.profile, ProfileFinalization::Unconfirmed { reason } if reason.is_empty())
        {
            return Err(Refusal::InvalidIdentity);
        }
        if self
            .settled_actors
            .get(&settlement.actor.owner)
            .is_some_and(|serial| settlement.actor.serial <= *serial)
        {
            return Err(Refusal::Stale);
        }
        let owns_provider =
            |provider: &ProviderId| settlement.provider.as_ref().is_none_or(|p| p == provider);
        if self
            .receive
            .iter()
            .chain(self.retiring.iter())
            .any(|c| owns_provider(&c.provider))
            || self
                .transfers
                .values()
                .any(|t| owns_provider(&t.provider) && !matches!(t.phase, Phase::Finished(_)))
        {
            return Err(Refusal::WrongPhase);
        }
        // A late old-actor receipt must never retire a replacement provider.
        if settlement.provider.is_some() && self.provider == settlement.provider {
            self.provider = None;
        }
        self.settled_actors
            .insert(settlement.actor.owner, settlement.actor.serial);
        self.provider_settlements
            .insert(settlement.actor, settlement);
        Ok(())
    }

    /// The retained controller calls this in allocation order before starting
    /// asynchronous preparation. Later readiness cannot invalidate an earlier
    /// reserved identity. Decoded requests/snapshots never make reservations.
    pub fn reserve_request(&mut self, id: RequestId) -> Result<(), Refusal> {
        self.advance_request(id)?;
        self.reserved.insert(id);
        Ok(())
    }

    /// Abandon only an exact unconsumed reservation. Its replay tombstone
    /// remains, so late readiness or a repeated request cannot reuse it.
    pub fn retire_request_reservation(&mut self, id: RequestId) -> bool {
        self.reserved.remove(&id)
    }

    fn admit(&mut self, id: RequestId) -> Result<(), Refusal> {
        if self.reserved.remove(&id) {
            return Ok(());
        }
        self.advance_request(id)
    }

    fn advance_request(&mut self, id: RequestId) -> Result<(), Refusal> {
        if !id.valid() {
            return Err(Refusal::InvalidIdentity);
        }
        let serial = self.admitted.entry(id.owner).or_default();
        if id.serial <= *serial {
            return Err(Refusal::DuplicateRequest);
        }
        *serial = id.serial;
        Ok(())
    }

    /// Only the verified bus NameOwnerChanged/reconnect path calls this.
    /// Replacement never retargets an already admitted operation.
    pub fn provider_changed(
        &mut self,
        provider: Option<ProviderId>,
    ) -> Result<Vec<Effect>, Refusal> {
        if provider.as_ref().is_some_and(|p| !p.valid()) {
            return Err(Refusal::InvalidIdentity);
        }
        if self.provider == provider {
            return Ok(vec![]);
        }
        self.provider = provider;
        self.receive = None;
        self.receive_ready = false;
        self.retiring = None; // the old provider registration died with its owner
        self.unregister_requested = false;
        self.agent_error = None;
        let requests: Vec<_> = self
            .transfers
            .values()
            .filter(|t| {
                !matches!(
                    t.phase,
                    Phase::Cleaning { .. }
                        | Phase::Finished(_)
                        | Phase::Publishing
                        | Phase::Retaining { .. }
                        | Phase::Retained { .. }
                        | Phase::Keeping { .. }
                )
            })
            .map(|t| t.request)
            .collect();
        let mut effects = vec![];
        for request in requests {
            let t = self.transfers.get_mut(&request).expect("selected transfer");
            if let File::Receive { offer, destination } = &t.file {
                if destination.is_some() {
                    // Old obexd may still hold the stage after losing its bus name; force
                    // quiescence before receive_data.
                    t.phase = Phase::Stopping;
                    effects.push(Effect::Cancel(offer.transfer.clone()));
                    continue;
                }
                effects.push(Effect::Reject(offer.as_ref().clone()));
            }
            let outcome = Outcome::Failed {
                transferred: t.progress.transferred,
                reason: Failure::ProviderLost,
            };
            self.begin_cleanup(request, outcome, &mut effects);
        }
        Ok(effects)
    }

    pub fn request(&mut self, request: Request) -> Result<Vec<Effect>, Refusal> {
        let mut effects = vec![];
        match request {
            Request::Recovery(request) => {
                // Split the pure substate while sharing the one request replay
                // authority. Restore it even when validation/admission refuses.
                let mut recovered = std::mem::take(&mut self.recovered);
                let result = recovered.request(request, |id| self.admit(id));
                self.recovered = recovered;
                effects.extend(result?.into_iter().map(Effect::Recovery));
            }
            Request::Send {
                id,
                provider,
                device,
                source,
            } => {
                if let Some(reason) = &self.support.send_unavailable {
                    return Err(Refusal::Unavailable(reason.clone()));
                }
                if self.provider.as_ref() != Some(&provider) {
                    return Err(Refusal::Stale);
                }
                if !device.valid() || source.lease == 0 || !valid_file_name(&source.display_name) {
                    return Err(Refusal::InvalidIdentity);
                }
                self.admit(id)?;
                self.transfers.insert(
                    id,
                    Transfer {
                        request: id,
                        provider: provider.clone(),
                        device: device.clone(),
                        identity: None,
                        progress: Progress {
                            transferred: 0,
                            total: source.size,
                        },
                        receive_size_conflict: false,
                        exceeded_announced_size: false,
                        received: None,
                        file: File::Send(source.clone()),
                        stop_requested: false,
                        phase: Phase::Starting,
                    },
                );
                effects.push(Effect::StartSend {
                    request: id,
                    provider,
                    device,
                    source,
                });
            }
            Request::EnableReceive(consent) => {
                if let Some(reason) = &self.support.receive_unavailable {
                    return Err(Refusal::Unavailable(reason.clone()));
                }
                if self.provider.as_ref() != Some(&consent.provider) {
                    return Err(Refusal::Stale);
                }
                if consent.directory.lease == 0 {
                    return Err(Refusal::InvalidIdentity);
                }
                if self.receive.is_some() || self.retiring.is_some() {
                    return Err(Refusal::WrongPhase);
                }
                self.admit(consent.id)?;
                self.receive = Some(consent.clone());
                self.receive_ready = false;
                self.agent_error = None;
                effects.push(Effect::RegisterAgent(consent));
            }
            Request::DisableReceive { consent } => {
                if self.receive.as_ref().map(|c| c.id) != Some(consent) {
                    return Err(Refusal::Stale);
                }
                self.retire_receive(&mut effects);
            }
            Request::Approve { offer, destination } => {
                if !valid_received_name(&destination.name) {
                    return Err(Refusal::InvalidName);
                }
                let consent = self
                    .receive
                    .as_ref()
                    .filter(|c| self.receive_ready && c.id == offer.consent)
                    .ok_or(Refusal::Stale)?;
                if destination.directory != consent.directory {
                    return Err(Refusal::Stale);
                }
                let t = self.exact_mut(&offer.transfer)?;
                if !matches!(t.phase, Phase::AwaitingApproval) {
                    return Err(Refusal::WrongPhase);
                }
                match &mut t.file {
                    File::Receive {
                        offer: current,
                        destination: current_destination,
                    } if **current == offer => {
                        *current_destination = Some(destination.clone());
                    }
                    _ => return Err(Refusal::Stale),
                }
                t.phase = Phase::Transferring;
                effects.push(Effect::Authorize { offer, destination });
            }
            Request::Refuse { offer } => {
                let t = self.exact_mut(&offer.transfer)?;
                if !matches!(&t.file, File::Receive { offer: current, .. } if **current == offer) {
                    return Err(Refusal::Stale);
                }
                if !matches!(t.phase, Phase::AwaitingApproval) {
                    return Err(Refusal::WrongPhase);
                }
                effects.push(Effect::Reject(offer));
                let outcome = Outcome::Failed {
                    transferred: 0,
                    reason: Failure::Refused,
                };
                let request = t.request;
                self.begin_cleanup(request, outcome, &mut effects);
            }
            Request::Stop { transfer } => {
                let t = self.exact_mut(&transfer)?;
                if matches!(
                    t.phase,
                    Phase::Retaining { .. } | Phase::Retained { .. } | Phase::Keeping { .. }
                ) {
                    return Err(Refusal::WrongPhase);
                }
                if matches!(t.phase, Phase::Finished(_) | Phase::Cleaning { .. })
                    || t.stop_requested
                {
                    return Ok(effects);
                }
                t.stop_requested = true;
                if matches!(t.phase, Phase::AwaitingApproval) {
                    let File::Receive { offer, .. } = &t.file else {
                        unreachable!()
                    };
                    effects.push(Effect::Reject(offer.as_ref().clone()));
                    self.begin_cleanup(
                        transfer.request,
                        Outcome::Cancelled { transferred: 0 },
                        &mut effects,
                    );
                } else if matches!(t.phase, Phase::Publishing) {
                    effects.push(Effect::CancelPublication(transfer));
                } else {
                    t.phase = Phase::Stopping;
                    effects.push(Effect::Cancel(transfer));
                }
            }
            Request::StopStarting { request } => {
                let t = self.transfers.get_mut(&request).ok_or(Refusal::Stale)?;
                if !matches!(t.phase, Phase::Starting) {
                    return Err(Refusal::WrongPhase);
                }
                t.stop_requested = true;
                // Do not release the source while StartSend can still use it.
                // Bound or StartFailed settles that exact pending start.
            }
            Request::RetryCleanup { request } => {
                let t = self.transfers.get(&request).ok_or(Refusal::Stale)?;
                match &t.phase {
                    Phase::Cleaning {
                        outcome,
                        error: Some(_),
                    } => {
                        let outcome = outcome.clone();
                        self.begin_cleanup(request, outcome, &mut effects);
                    }
                    Phase::Retaining {
                        reason,
                        error: Some(_),
                    } => {
                        let reason = reason.clone();
                        self.begin_retaining(request, reason, &mut effects);
                    }
                    Phase::Keeping { error: Some(_) } => {
                        self.begin_keeping(request, &mut effects);
                    }
                    _ => return Err(Refusal::WrongPhase),
                }
            }
            Request::SaveReceivedData {
                transfer,
                stage,
                destination,
            } => {
                if !valid_received_name(&destination.name) {
                    return Err(Refusal::InvalidName);
                }
                let t = self.exact_mut(&transfer)?;
                if !matches!(t.phase, Phase::Retained { .. }) {
                    return Err(Refusal::WrongPhase);
                }
                let data = t
                    .received
                    .as_ref()
                    .filter(|data| data.stage == stage)
                    .ok_or(Refusal::Stale)?
                    .clone();
                let File::Receive {
                    destination: Some(current),
                    ..
                } = &mut t.file
                else {
                    return Err(Refusal::WrongPhase);
                };
                if current.directory != destination.directory {
                    return Err(Refusal::Stale);
                }
                *current = destination.clone();
                t.stop_requested = false;
                t.phase = Phase::Publishing;
                effects.push(Effect::Publish {
                    transfer,
                    destination,
                    data,
                });
            }
            Request::DiscardReceivedData { transfer, stage } => {
                let t = self.exact_mut(&transfer)?;
                if !matches!(t.phase, Phase::Retained { .. }) {
                    return Err(Refusal::WrongPhase);
                }
                let data = t
                    .received
                    .as_ref()
                    .filter(|data| data.stage == stage)
                    .ok_or(Refusal::Stale)?;
                let outcome = Outcome::DiscardedReceivedData {
                    bytes: data.stage.bytes,
                    completeness: effective_completeness(t).expect("received data checked"),
                };
                self.begin_cleanup(transfer.request, outcome, &mut effects);
            }
            Request::KeepReceivedData { transfer, stage } => {
                let t = self.exact_mut(&transfer)?;
                if !matches!(t.phase, Phase::Retained { .. }) {
                    return Err(Refusal::WrongPhase);
                }
                if !t.received.as_ref().is_some_and(|data| data.stage == stage) {
                    return Err(Refusal::Stale);
                }
                self.begin_keeping(transfer.request, &mut effects);
            }
            Request::RetryReceiveCleanup { consent } => {
                if self.retiring.as_ref().map(|c| c.id) != Some(consent)
                    || self.agent_error.is_none()
                {
                    return Err(Refusal::Stale);
                }
                self.agent_error = None;
            }
            Request::Acknowledge { request } => {
                if !self
                    .transfers
                    .get(&request)
                    .is_some_and(|t| matches!(t.phase, Phase::Finished(_)))
                {
                    return Err(Refusal::WrongPhase);
                }
                self.transfers.remove(&request);
                self.cleanup.remove(&request);
            }
            Request::AcknowledgeProvider { actor, provider } => {
                if !self
                    .provider_settlements
                    .get(&actor)
                    .is_some_and(|settlement| settlement.provider == provider)
                {
                    return Err(Refusal::Stale);
                }
                self.provider_settlements.remove(&actor);
            }
        }
        self.maybe_unregister(&mut effects);
        Ok(effects)
    }

    pub fn agent_ready(&mut self, consent: &ReceiveConsent) -> Result<(), Refusal> {
        if self.receive.as_ref() != Some(consent)
            || self.provider.as_ref() != Some(&consent.provider)
        {
            return Err(Refusal::Stale);
        }
        self.receive_ready = true;
        Ok(())
    }

    pub fn agent_registration_failed(
        &mut self,
        consent: &ReceiveConsent,
        detail: String,
    ) -> Result<Vec<Effect>, Refusal> {
        if self.receive.as_ref() != Some(consent) {
            return Err(Refusal::Stale);
        }
        let effects = self.detach();
        self.agent_error = Some(detail);
        Ok(effects)
    }

    pub fn agent_unregistered(
        &mut self,
        consent: &ReceiveConsent,
        result: Result<(), String>,
    ) -> Result<(), Refusal> {
        if self.retiring.as_ref() != Some(consent) || !self.unregister_requested {
            return Err(Refusal::Stale);
        }
        self.unregister_requested = false;
        match result {
            Ok(()) => {
                self.retiring = None;
                self.agent_error = None;
            }
            Err(detail) => self.agent_error = Some(detail),
        }
        Ok(())
    }

    /// Authentication and provider property reads happen before this call.
    /// Caller must reject even offers refused before admission, including a
    /// stale provider, missing consent or invalid name; never omit the reply.
    pub fn incoming(&mut self, offer: IncomingOffer) -> Result<Vec<Effect>, Refusal> {
        let consent = self.receive.as_ref().filter(|c| {
            self.receive_ready && c.id == offer.consent && c.provider == offer.transfer.provider
        });
        if consent.is_none()
            || !offer.transfer.valid()
            || offer.authorization_serial == 0
            || !valid_file_name(&offer.remote_name)
        {
            return Ok(vec![Effect::Reject(offer)]);
        }
        if self.transfers.values().any(|t| {
            t.identity.as_ref().is_some_and(|id| {
                id.provider == offer.transfer.provider
                    && id.transfer_path == offer.transfer.transfer_path
            }) && !matches!(t.phase, Phase::Finished(_))
        }) {
            return Ok(vec![Effect::Reject(offer)]);
        }
        if self.admit(offer.transfer.request).is_err() {
            return Ok(vec![Effect::Reject(offer)]);
        }
        let id = offer.transfer.clone();
        self.transfers.insert(
            id.request,
            Transfer {
                request: id.request,
                provider: id.provider.clone(),
                device: id.device.clone(),
                identity: Some(id),
                progress: Progress {
                    transferred: 0,
                    total: offer.size,
                },
                receive_size_conflict: false,
                exceeded_announced_size: false,
                received: None,
                file: File::Receive {
                    offer: Box::new(offer),
                    destination: None,
                },
                stop_requested: false,
                phase: Phase::AwaitingApproval,
            },
        );
        Ok(vec![])
    }

    pub fn bound(&mut self, identity: TransferId) -> Result<Vec<Effect>, Refusal> {
        if !identity.valid() {
            return Err(Refusal::InvalidIdentity);
        }
        let t = self
            .transfers
            .get_mut(&identity.request)
            .ok_or(Refusal::Stale)?;
        if t.provider != identity.provider || t.device != identity.device {
            return Err(Refusal::Stale);
        }
        if !matches!(t.phase, Phase::Starting) {
            return Err(Refusal::WrongPhase);
        }
        t.identity = Some(identity.clone());
        t.phase = if t.stop_requested {
            Phase::Stopping
        } else {
            Phase::Transferring
        };
        Ok(if t.stop_requested {
            vec![Effect::Cancel(identity)]
        } else {
            vec![]
        })
    }

    pub fn start_failed(
        &mut self,
        request: RequestId,
        provider: &ProviderId,
        failure: Failure,
    ) -> Result<Vec<Effect>, Refusal> {
        let t = self.transfers.get(&request).ok_or(Refusal::Stale)?;
        if &t.provider != provider {
            return Err(Refusal::Stale);
        }
        if !matches!(t.phase, Phase::Starting) {
            return Err(Refusal::WrongPhase);
        }
        let outcome = if t.stop_requested {
            Outcome::Cancelled { transferred: 0 }
        } else {
            Outcome::Failed {
                transferred: 0,
                reason: failure,
            }
        };
        let mut effects = vec![];
        self.begin_cleanup(request, outcome, &mut effects);
        Ok(effects)
    }

    /// Stops a receive exceeding its announced size just like the person's Stop: cancels the
    /// transfer and retains any closed data for explicit decision.
    /// An unknown total size is never a limit.
    pub fn progress(
        &mut self,
        identity: &TransferId,
        progress: Progress,
    ) -> Result<Vec<Effect>, Refusal> {
        let t = self.exact_mut(identity)?;
        if !matches!(t.phase, Phase::Transferring | Phase::Stopping) {
            return Err(Refusal::WrongPhase);
        }
        // A missing property update never erases a known total.
        let total = progress.total.or(t.progress.total);
        let exceeded = total.is_some_and(|n| progress.transferred > n);
        if progress.transferred < t.progress.transferred
            || matches!((t.progress.total, progress.total), (Some(a), Some(b)) if a != b)
            || (exceeded && matches!(t.file, File::Send(_)))
        {
            return Err(Refusal::InvalidProgress);
        }
        t.progress = Progress {
            transferred: progress.transferred,
            total,
        };
        if !exceeded || t.stop_requested {
            return Ok(vec![]);
        }
        t.exceeded_announced_size = true;
        t.stop_requested = true;
        t.phase = Phase::Stopping;
        Ok(vec![Effect::Cancel(identity.clone())])
    }

    /// Only for outgoing sends. An admitted receive requires a closed-stage
    /// receipt even on cancellation/error, so possible data cannot be erased.
    pub fn provider_result(
        &mut self,
        identity: &TransferId,
        result: ProviderResult,
    ) -> Result<Vec<Effect>, Refusal> {
        let t = self.exact_mut(identity)?;
        if !matches!(t.phase, Phase::Transferring | Phase::Stopping)
            || !matches!(t.file, File::Send(_))
        {
            return Err(Refusal::WrongPhase);
        }
        let mut effects = vec![];
        let outcome = match result {
            ProviderResult::CompleteReported {
                advertised_size,
                observed_transferred,
            } => {
                if observed_transferred < t.progress.transferred
                    || observed_transferred > advertised_size
                    || t.progress.total.is_some_and(|n| n != advertised_size)
                {
                    Outcome::Failed {
                        transferred: observed_transferred,
                        reason: Failure::InvalidProgress,
                    }
                } else {
                    t.progress = Progress {
                        transferred: observed_transferred,
                        total: Some(advertised_size),
                    };
                    Outcome::SentReported {
                        advertised_size,
                        observed_transferred,
                    }
                }
            }
            ProviderResult::Complete { bytes } => {
                if bytes < t.progress.transferred || t.progress.total.is_some_and(|n| bytes != n) {
                    Outcome::Failed {
                        transferred: bytes,
                        reason: Failure::InvalidProgress,
                    }
                } else {
                    t.progress.transferred = bytes;
                    Outcome::Sent { bytes }
                }
            }
            ProviderResult::Cancelled => Outcome::Cancelled {
                transferred: t.progress.transferred,
            },
            ProviderResult::Failed(reason) => Outcome::Failed {
                transferred: t.progress.transferred,
                reason,
            },
        };
        self.begin_cleanup(identity.request, outcome, &mut effects);
        Ok(effects)
    }

    /// Native proof that this approval never granted a filename or admitted data; timeouts, missing
    /// Active events, or post-reply write failures are not proof.
    /// Uncertain cases require provider quiescence and `receive_data`, including a zero-byte
    /// closed-stage receipt if present.
    pub fn authorization_failed(
        &mut self,
        offer: &IncomingOffer,
        failure: Failure,
    ) -> Result<Vec<Effect>, Refusal> {
        let t = self.exact_mut(&offer.transfer)?;
        if !matches!(&t.file, File::Receive { offer: current, .. } if current.as_ref() == offer) {
            return Err(Refusal::Stale);
        }
        if !matches!(t.phase, Phase::Transferring | Phase::Stopping)
            || t.received.is_some()
            || t.progress.transferred != 0
        {
            return Err(Refusal::WrongPhase);
        }
        let outcome = if t.stop_requested {
            Outcome::Cancelled { transferred: 0 }
        } else {
            Outcome::Failed {
                transferred: 0,
                reason: failure,
            }
        };
        let mut effects = vec![];
        self.begin_cleanup(offer.transfer.request, outcome, &mut effects);
        Ok(effects)
    }

    /// The adapter has closed/quiesced the exact provider stage and obtained
    /// this file's identity and size. Stock ambiguous receive completion must
    /// use Unconfirmed, including unknown-length abort/disconnect paths.
    pub fn receive_data(
        &mut self,
        identity: &TransferId,
        data: ReceivedData,
    ) -> Result<Vec<Effect>, Refusal> {
        let provider_lost = self.provider.as_ref() != Some(&identity.provider);
        let t = self.exact_mut(identity)?;
        if !matches!(t.phase, Phase::Transferring | Phase::Stopping) {
            return Err(Refusal::WrongPhase);
        }
        let File::Receive {
            destination: Some(destination),
            ..
        } = &t.file
        else {
            return Err(Refusal::WrongPhase);
        };
        if data.stage.lease == 0 {
            return Err(Refusal::InvalidIdentity);
        }
        t.receive_size_conflict = data.stage.bytes < t.progress.transferred
            || t.progress.total.is_some_and(|n| n != data.stage.bytes);
        t.progress.transferred = data.stage.bytes;
        t.received = Some(data.clone());
        let mut effects = vec![];
        if provider_lost {
            self.begin_retaining(identity.request, RetainedReason::ProviderLost, &mut effects);
        } else if t.stop_requested {
            self.begin_retaining(identity.request, RetainedReason::Stopped, &mut effects);
        } else if t.receive_size_conflict
            || matches!(data.completeness, Completeness::Unconfirmed { .. })
        {
            self.begin_retaining(
                identity.request,
                RetainedReason::CompletenessUnconfirmed,
                &mut effects,
            );
        } else {
            let destination = destination.clone();
            t.phase = Phase::Publishing;
            effects.push(Effect::Publish {
                transfer: identity.clone(),
                destination,
                data,
            });
        }
        Ok(effects)
    }

    pub fn publication_result(
        &mut self,
        identity: &TransferId,
        result: PublicationResult,
    ) -> Result<Vec<Effect>, Refusal> {
        let t = self.exact_mut(identity)?;
        if !matches!(t.phase, Phase::Publishing) {
            return Err(Refusal::WrongPhase);
        }
        let File::Receive {
            destination: Some(destination),
            ..
        } = &t.file
        else {
            return Err(Refusal::WrongPhase);
        };
        let outcome = match result {
            PublicationResult::Published { bytes } if bytes == t.progress.transferred => {
                match effective_completeness(t) {
                    Some(completeness @ Completeness::Unconfirmed { .. }) => {
                        Outcome::SavedReceivedData {
                            bytes,
                            destination: destination.clone(),
                            completeness,
                        }
                    }
                    _ => Outcome::Received {
                        bytes,
                        destination: destination.clone(),
                    },
                }
            }
            PublicationResult::Published { bytes } => Outcome::Failed {
                transferred: bytes,
                reason: Failure::PublishedUnexpectedSize {
                    destination: destination.clone(),
                    expected: t.progress.transferred,
                    actual: bytes,
                },
            },
            PublicationResult::Cancelled => {
                let mut effects = vec![];
                self.begin_retaining(identity.request, RetainedReason::Stopped, &mut effects);
                return Ok(effects);
            }
            PublicationResult::Exists => {
                let mut effects = vec![];
                self.begin_retaining(
                    identity.request,
                    RetainedReason::PublicationFailed(Failure::DestinationExists),
                    &mut effects,
                );
                return Ok(effects);
            }
            PublicationResult::Failed(error) => {
                let mut effects = vec![];
                self.begin_retaining(
                    identity.request,
                    RetainedReason::PublicationFailed(Failure::Publication(error)),
                    &mut effects,
                );
                return Ok(effects);
            }
        };
        let mut effects = vec![];
        self.begin_cleanup(identity.request, outcome, &mut effects);
        Ok(effects)
    }

    pub fn cleaned(
        &mut self,
        ticket: CleanupId,
        result: Result<(), String>,
    ) -> Result<Vec<Effect>, Refusal> {
        if self.cleanup.get(&ticket.request) != Some(&ticket.attempt) {
            return Err(Refusal::Stale);
        }
        let t = self
            .transfers
            .get_mut(&ticket.request)
            .ok_or(Refusal::Stale)?;
        match &mut t.phase {
            Phase::Cleaning { outcome, error } => match result {
                Ok(()) => t.phase = Phase::Finished(outcome.clone()),
                Err(detail) => *error = Some(detail),
            },
            Phase::Retaining { reason, error } => match result {
                Ok(()) => {
                    t.phase = Phase::Retained {
                        reason: reason.clone(),
                    }
                }
                Err(detail) => *error = Some(detail),
            },
            _ => return Err(Refusal::WrongPhase),
        }
        let mut effects = vec![];
        self.maybe_unregister(&mut effects);
        Ok(effects)
    }

    /// Authenticated recovery-only native callback, never reconstructed from an old transfer,
    /// `Snapshot`, path, or provider.
    /// Retires a scan only on an exact pre-spawn constructor failure proving no helper or scanner
    /// existed.
    pub fn recovery_not_started(&mut self, scan: RequestId, reason: String) -> Result<(), Refusal> {
        self.recovered.not_started(scan, reason)
    }

    /// The native scanner retains all actual rows before reporting inventory.
    pub fn recovery_scanned(
        &mut self,
        scan: RequestId,
        result: Result<recovered::Inventory, String>,
    ) -> Result<Vec<Effect>, Refusal> {
        self.recovered.scanned(scan, result).map(recovery_effects)
    }

    pub fn recovery_publication_result(
        &mut self,
        operation: RequestId,
        result: PublicationResult,
    ) -> Result<Vec<Effect>, Refusal> {
        self.recovered
            .publication_result(operation, result)
            .map(recovery_effects)
    }

    pub fn recovery_cleaned(
        &mut self,
        ticket: CleanupId,
        result: Result<(), String>,
    ) -> Result<Vec<Effect>, Refusal> {
        self.recovered.cleaned(ticket, result).map(recovery_effects)
    }

    pub fn recovery_released(
        &mut self,
        ticket: CleanupId,
        result: Result<recovered::Released, String>,
    ) -> Result<Vec<Effect>, Refusal> {
        self.recovered
            .released(ticket, result)
            .map(recovery_effects)
    }

    /// A worker-completion notification or an acquired scope lock is not this
    /// receipt. The native caller must retain the original capabilities until
    /// the exact synced payload/record custody below has actually succeeded.
    pub fn kept(
        &mut self,
        ticket: CleanupId,
        result: Result<RetainedDataReceipt, String>,
    ) -> Result<Vec<Effect>, Refusal> {
        if self.cleanup.get(&ticket.request) != Some(&ticket.attempt) {
            return Err(Refusal::Stale);
        }
        let t = self
            .transfers
            .get_mut(&ticket.request)
            .ok_or(Refusal::Stale)?;
        let Phase::Keeping { error } = &mut t.phase else {
            return Err(Refusal::WrongPhase);
        };
        match result {
            Err(detail) => *error = Some(detail),
            Ok(receipt) => {
                if t.identity.as_ref() != Some(&receipt.transfer)
                    || t.received.as_ref() != Some(&receipt.data)
                    || !receipt.recovery.launch.valid()
                    || !valid_file_name(&receipt.recovery.record)
                    || receipt.recovery.bytes != receipt.data.stage.bytes
                {
                    return Err(Refusal::Stale);
                }
                t.phase = Phase::Finished(Outcome::KeptReceivedData {
                    data: receipt.data,
                    recovery: receipt.recovery,
                });
            }
        }
        let mut effects = vec![];
        self.maybe_unregister(&mut effects);
        Ok(effects)
    }

    /// Close/reload detaches observation. It revokes new receive consent but
    /// leaves admitted transfers, their exact leases and final accounting alive.
    pub fn detach(&mut self) -> Vec<Effect> {
        let mut effects = vec![];
        self.retire_receive(&mut effects);
        effects
    }

    fn exact_mut(&mut self, identity: &TransferId) -> Result<&mut Transfer, Refusal> {
        self.transfers
            .get_mut(&identity.request)
            .filter(|t| t.identity.as_ref() == Some(identity))
            .ok_or(Refusal::Stale)
    }

    fn begin_cleanup(&mut self, request: RequestId, outcome: Outcome, effects: &mut Vec<Effect>) {
        let attempt = self.cleanup.entry(request).or_default();
        *attempt += 1;
        let t = self.transfers.get_mut(&request).expect("admitted transfer");
        t.phase = Phase::Cleaning {
            outcome,
            error: None,
        };
        effects.push(Effect::Cleanup {
            ticket: CleanupId {
                request,
                attempt: *attempt,
            },
            transfer: Box::new(t.clone()),
        });
    }

    fn begin_retaining(
        &mut self,
        request: RequestId,
        reason: RetainedReason,
        effects: &mut Vec<Effect>,
    ) {
        let attempt = self.cleanup.entry(request).or_default();
        *attempt += 1;
        let t = self.transfers.get_mut(&request).expect("admitted transfer");
        t.phase = Phase::Retaining {
            reason,
            error: None,
        };
        effects.push(Effect::RetainStage {
            ticket: CleanupId {
                request,
                attempt: *attempt,
            },
            transfer: Box::new(t.clone()),
        });
    }

    fn begin_keeping(&mut self, request: RequestId, effects: &mut Vec<Effect>) {
        let attempt = self.cleanup.entry(request).or_default();
        *attempt += 1;
        let t = self.transfers.get_mut(&request).expect("admitted transfer");
        t.phase = Phase::Keeping { error: None };
        effects.push(Effect::KeepStage {
            ticket: CleanupId {
                request,
                attempt: *attempt,
            },
            transfer: Box::new(t.clone()),
        });
    }

    fn retire_receive(&mut self, effects: &mut Vec<Effect>) {
        if let Some(consent) = self.receive.take() {
            self.retiring = Some(consent);
            self.receive_ready = false;
            let offers: Vec<_> = self
                .transfers
                .values()
                .filter_map(|t| {
                    if !matches!(t.phase, Phase::AwaitingApproval) {
                        return None;
                    }
                    match &t.file {
                        File::Receive { offer, .. } => Some(offer.as_ref().clone()),
                        _ => None,
                    }
                })
                .collect();
            for offer in offers {
                let request = offer.transfer.request;
                effects.push(Effect::Reject(offer));
                self.begin_cleanup(request, Outcome::Cancelled { transferred: 0 }, effects);
            }
        }
        self.maybe_unregister(effects);
    }

    fn maybe_unregister(&mut self, effects: &mut Vec<Effect>) {
        if self.transfers.values().any(|t| {
            matches!(t.file, File::Receive { .. })
                && !matches!(
                    t.phase,
                    Phase::Finished(_) | Phase::Retained { .. } | Phase::Keeping { .. }
                )
        }) {
            return;
        }
        if !self.unregister_requested && self.agent_error.is_none() {
            if let Some(consent) = &self.retiring {
                self.unregister_requested = true;
                effects.push(Effect::UnregisterAgent {
                    consent: consent.clone(),
                });
            }
        }
    }
}

/// Publication/discard describe the policy result without rewriting the
/// original native receipt used by exact durable-custody acknowledgments.
fn effective_completeness(transfer: &Transfer) -> Option<Completeness> {
    let data = transfer.received.as_ref()?;
    Some(match &data.completeness {
        Completeness::Confirmed if transfer.receive_size_conflict => Completeness::Unconfirmed {
            reason: "The received data size conflicted with earlier observations.".into(),
        },
        completeness => completeness.clone(),
    })
}

fn recovery_effects(effects: Vec<recovered::Effect>) -> Vec<Effect> {
    effects.into_iter().map(Effect::Recovery).collect()
}

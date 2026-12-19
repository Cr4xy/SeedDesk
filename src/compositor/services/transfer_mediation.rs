//! Resource-neutral bookkeeping for generation-prepared opaque transfers.
//! Offer handles, source reads and recipient writes belong to the receive owner.
use super::*;
use crate::compositor::service_principals::RegisteredBusIdentity;
use seeddesk_core::desktop_protocol::{
    TransferBytes, TransferEndpoint, TransferMediationDelivery, TransferMediationEnd,
    TransferMediationRequest, TransferMediationResult, TransferMediationRule,
    MAX_TRANSFER_MEDIATIONS,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Reading,
    Preparing,
    Delivering { bytes: usize },
    Delivered,
    Retiring,
}
struct Pending {
    rule: TransferMediationRule,
    source: TransferEndpoint,
    recipient: TransferEndpoint,
    phase: Phase,
    generation: u32,
}

#[derive(Default)]
pub(super) struct TransferMediationRuntime {
    next: u64,
    pending: BTreeMap<u64, Pending>,
    pins: BTreeMap<u64, (RegisteredBusIdentity, RegisteredBusIdentity)>,
    watchers: BTreeMap<u64, Vec<RegistrationToken>>,
    ended: BTreeMap<u64, TransferMediationEnd>,
}

pub(super) struct TransferMediationWrite {
    pub(super) request: u64,
    pub(super) bytes: TransferBytes,
}
pub(super) enum Preparation {
    Write(TransferMediationWrite),
    Refused,
    Ignored,
}

impl TransferMediationRuntime {
    pub(super) fn admit(
        &mut self,
        rule: TransferMediationRule,
        source: TransferEndpoint,
        recipient: TransferEndpoint,
        generation: u32,
    ) -> Option<u64> {
        if self.pending.len() >= MAX_TRANSFER_MEDIATIONS
            || source.validate().is_err()
            || recipient.validate().is_err()
            || seeddesk_core::desktop_protocol::validate_transfer_mediation_rules(
                std::slice::from_ref(&rule),
            )
            .is_err()
        {
            return None;
        }
        self.next = self.next.checked_add(1)?;
        let request = self.next;
        self.pending.insert(
            request,
            Pending {
                rule,
                source,
                recipient,
                phase: Phase::Reading,
                generation,
            },
        );
        Some(request)
    }

    /// Consume the original source bytes once. A failure leaves only the exact
    /// cancellation identity; it never asks the receive owner to read again.
    pub(super) fn requested(
        &mut self,
        request: u64,
        bytes: TransferBytes,
    ) -> Option<TransferMediationRequest> {
        let pending = self.pending.get_mut(&request)?;
        if pending.phase != Phase::Reading || bytes.len() > pending.rule.input_max_bytes {
            return None;
        }
        pending.phase = Phase::Preparing;
        Some(TransferMediationRequest {
            request,
            rule: pending.rule.clone(),
            source: pending.source.clone(),
            recipient: pending.recipient.clone(),
            bytes,
        })
    }

    pub(super) fn prepared(
        &mut self,
        request: u64,
        result: TransferMediationResult,
    ) -> Preparation {
        let Some(pending) = self.pending.get_mut(&request) else {
            return Preparation::Ignored;
        };
        if pending.phase != Phase::Preparing {
            return Preparation::Ignored;
        }
        match result {
            TransferMediationResult::Prepared { bytes }
                if !bytes.is_empty() && bytes.len() <= pending.rule.output_max_bytes =>
            {
                pending.phase = Phase::Delivering { bytes: bytes.len() };
                Preparation::Write(TransferMediationWrite { request, bytes })
            }
            _ => {
                pending.phase = Phase::Retiring;
                Preparation::Refused
            }
        }
    }

    /// Only the actual output-descriptor writer calls this. A partial write is
    /// failure, never a receipt for a usable translated payload.
    pub(super) fn delivered(
        &mut self,
        request: u64,
        bytes_written: Option<usize>,
    ) -> Option<TransferMediationDelivery> {
        let pending = self.pending.get_mut(&request)?;
        let Phase::Delivering { bytes } = pending.phase else {
            return None;
        };
        if bytes_written == Some(bytes) {
            pending.phase = Phase::Delivered;
            Some(TransferMediationDelivery::Delivered {
                bytes_written: bytes,
            })
        } else {
            pending.phase = Phase::Retiring;
            Some(TransferMediationDelivery::Failed)
        }
    }

    pub(super) fn end(
        &mut self,
        request: u64,
        reason: TransferMediationEnd,
    ) -> Option<DesktopEvent> {
        self.pending.remove(&request)?;
        self.pins.remove(&request);
        self.ended.remove(&request);
        Some(DesktopEvent::TransferMediationEnded { request, reason })
    }

    pub(super) fn requests(&self) -> Vec<u64> {
        self.pending.keys().copied().collect()
    }

    #[cfg(test)]
    pub(crate) fn fixture_insert_pins(
        &mut self,
        request: u64,
        source: RegisteredBusIdentity,
        recipient: RegisteredBusIdentity,
    ) {
        self.pins.insert(request, (source, recipient));
    }
}

pub(super) enum TransferMediationAdmission {
    PassThrough,
    Refused,
    Admitted {
        request: u64,
        rule: TransferMediationRule,
    },
}

impl Runtime {
    fn transfer_mediation_base_session_is_active(&self) -> bool {
        self.desktop_restored
            && !self.input_suspended
            && self.wayland.desktop_error.is_none()
            && !self.wayland.desktop_appearance.lock_screen
    }

    fn transfer_mediation_session_is_active(&self) -> bool {
        self.transfer_mediation_base_session_is_active() && !self.wayland.input_access.local_only
    }

    fn transfer_mediation_phase_may_continue(&self, phase: Phase) -> bool {
        if !self.transfer_mediation_base_session_is_active() {
            return false;
        }
        if self.wayland.input_access.local_only {
            matches!(
                phase,
                Phase::Preparing | Phase::Delivering { .. } | Phase::Delivered
            )
        } else {
            true
        }
    }

    pub(super) fn admit_transfer_mediation(
        &mut self,
        mime: &str,
        source: Option<(String, DesktopApplicationInstance)>,
        recipient: Option<(String, DesktopApplicationInstance)>,
    ) -> TransferMediationAdmission {
        let Some(rule) = self
            .wayland
            .desktop
            .manifest
            .policy
            .transfer_mediations
            .iter()
            .find(|rule| rule.mime_type == mime)
            .cloned()
        else {
            return TransferMediationAdmission::PassThrough;
        };
        let prepare = || -> Option<(TransferEndpoint, TransferEndpoint, RegisteredBusIdentity, RegisteredBusIdentity)> {
            if !self.transfer_mediation_session_is_active() { return None; }
            let (source_id, source_instance) = source?;
            let (recipient_id, recipient_instance) = recipient?;
            let source_pin = self.registered_application_bus(source_instance)?;
            let recipient_pin = self.registered_application_bus(recipient_instance)?;
            if !source_pin.revalidate() || !recipient_pin.revalidate() { return None; }
            let source = TransferEndpoint { application_id: source_id, application_instance: source_instance,
                bus: source_pin.binding().clone() };
            let recipient = TransferEndpoint { application_id: recipient_id, application_instance: recipient_instance,
                bus: recipient_pin.binding().clone() };
            Some((source, recipient, source_pin, recipient_pin))
        };
        let Some((source, recipient, source_pin, recipient_pin)) = prepare() else {
            return TransferMediationAdmission::Refused;
        };
        let Some(request) = self.transfer_mediations.admit(
            rule.clone(),
            source,
            recipient,
            self.wayland.desktop.pid(),
        ) else {
            return TransferMediationAdmission::Refused;
        };
        let mut watchers = Vec::new();
        let mut watch = || -> Result<()> {
            for (proof, reason) in [
                (&source_pin, TransferMediationEnd::SourceGone),
                (&recipient_pin, TransferMediationEnd::RecipientGone),
            ] {
                for handle in proof.handles() {
                    let descriptor = handle.try_clone_to_owned()?;
                    let token = self
                        .loop_handle
                        .insert_source(
                            Generic::new(descriptor, Interest::READ, Mode::Level),
                            move |_, _, runtime| {
                                runtime
                                    .transfer_mediations
                                    .ended
                                    .entry(request)
                                    .or_insert(reason);
                                Ok(PostAction::Disable)
                            },
                        )
                        .map_err(|_| anyhow!("register transfer lifetime observation"))?;
                    watchers.push(token);
                }
            }
            Ok(())
        };
        if watch().is_err() {
            for token in watchers {
                self.loop_handle.remove(token);
            }
            let _ = self
                .transfer_mediations
                .end(request, TransferMediationEnd::Refused);
            return TransferMediationAdmission::Refused;
        }
        self.transfer_mediations.watchers.insert(request, watchers);
        self.transfer_mediations
            .pins
            .insert(request, (source_pin, recipient_pin));
        TransferMediationAdmission::Admitted { request, rule }
    }

    /// Combine registration/generation authority with the receive owner's
    /// local offer, drag revision and descriptor pins. That hook never calls
    /// back here, so every I/O can ask this one complete authority check.
    pub(super) fn transfer_mediation_receive_is_current(&self, request: u64) -> bool {
        !self.transfer_mediations.ended.contains_key(&request)
            && self
                .transfer_mediations
                .pending
                .get(&request)
                .is_some_and(|pending| {
                    self.transfer_mediation_phase_may_continue(pending.phase)
                        && pending.generation == self.wayland.desktop.pid()
                        && pending.phase != Phase::Retiring
                        && self.transfer_mediations.pins.get(&request).is_some_and(
                            |(source, recipient)| {
                                source.binding() == &pending.source.bus
                                    && recipient.binding() == &pending.recipient.bus
                                    && source.revalidate()
                                    && recipient.revalidate()
                            },
                        )
                })
            && self.transfer_receive_resources_are_current(request)
    }

    pub(super) fn request_transfer_mediation(
        &mut self,
        request: u64,
        bytes: TransferBytes,
    ) -> bool {
        if !self.transfer_mediation_receive_is_current(request) {
            self.end_transfer_mediation(request, TransferMediationEnd::OfferChanged);
            return false;
        }
        let Some(mediation) = self.transfer_mediations.requested(request, bytes) else {
            self.end_transfer_mediation(request, TransferMediationEnd::Refused);
            return false;
        };
        self.dispatch_desktop_event(DesktopEvent::TransferMediationRequested {
            mediation: Box::new(mediation),
        });
        true
    }

    pub(super) fn complete_transfer_mediation(
        &mut self,
        request: u64,
        result: TransferMediationResult,
    ) {
        if !self.transfer_mediation_receive_is_current(request) {
            self.end_transfer_mediation(request, TransferMediationEnd::OfferChanged);
            return;
        }
        match self.transfer_mediations.prepared(request, result) {
            Preparation::Write(write) => self.deliver_mediated_transfer(write),
            Preparation::Refused => {
                self.end_transfer_mediation(request, TransferMediationEnd::Refused)
            }
            Preparation::Ignored => {}
        }
    }

    pub(super) fn transfer_mediation_delivery(
        &mut self,
        request: u64,
        bytes_written: Option<usize>,
    ) {
        let current = self.transfer_mediation_receive_is_current(request);
        let Some(outcome) = self
            .transfer_mediations
            .delivered(request, if current { bytes_written } else { None })
        else {
            return;
        };
        self.dispatch_desktop_event(DesktopEvent::TransferMediationDelivery { request, outcome });
        if outcome == TransferMediationDelivery::Failed {
            self.end_transfer_mediation(request, TransferMediationEnd::DeliveryFailed);
        }
    }

    /// Retire resources before dropping their retained registration proofs.
    pub(super) fn end_transfer_mediation(&mut self, request: u64, reason: TransferMediationEnd) {
        if self.transfer_mediations.pending.contains_key(&request) {
            self.retire_mediated_transfer(request, reason);
            if let Some(watchers) = self.transfer_mediations.watchers.remove(&request) {
                for token in watchers {
                    self.loop_handle.remove(token);
                }
            }
            if let Some(event) = self.transfer_mediations.end(request, reason) {
                self.dispatch_desktop_event(event);
            }
        }
    }

    pub(super) fn maintain_transfer_mediations(&mut self) {
        if self.transfer_mediations.pending.is_empty() {
            return;
        }
        for (request, reason) in std::mem::take(&mut self.transfer_mediations.ended) {
            self.end_transfer_mediation(request, reason);
        }
        // Kernel handles wake the loop on process/control loss. Full native
        // identity/path revalidation happens at actual receive/write/receipt
        // boundaries, never for every idle lease on every compositor frame.
        for request in self.transfer_mediations.requests() {
            let reason = match self.transfer_mediations.pending.get(&request) {
                Some(pending) if pending.generation != self.wayland.desktop.pid() => {
                    Some(TransferMediationEnd::GenerationReplaced)
                }
                Some(pending) if !self.transfer_mediation_phase_may_continue(pending.phase) => {
                    Some(TransferMediationEnd::SessionInactive)
                }
                _ => None,
            };
            if let Some(reason) = reason {
                self.end_transfer_mediation(request, reason);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn endpoint(serial: u64) -> TransferEndpoint {
        TransferEndpoint {
            application_id: format!("fixture-{serial}"),
            application_instance: DesktopApplicationInstance::Launch { serial },
            bus: seeddesk_core::desktop_protocol::TransferBusBinding {
                socket: format!("/run/user/1000/bus-{serial}").into_bytes(),
                socket_device: 1,
                socket_inode: serial,
                daemon: seeddesk_core::process_facts::ProcessReference {
                    pid: serial as u32,
                    start_ticks: 2,
                },
                executable: seeddesk_core::process_facts::ExecutableIdentity {
                    device: 1,
                    inode: 9,
                    path: "/usr/bin/dbus-daemon".into(),
                },
                uid: 1000,
                guid: "0123456789abcdef0123456789abcdef".into(),
            },
        }
    }
    fn rule() -> TransferMediationRule {
        TransferMediationRule {
            mime_type: "application/test".into(),
            input_max_bytes: 8,
            output_max_bytes: 8,
        }
    }
    fn bytes(value: &[u8]) -> TransferBytes {
        TransferBytes::new(value.to_vec()).unwrap()
    }

    #[test]
    fn mediation_consumes_one_read_one_preparation_and_one_whole_receipt() {
        let mut reducer = TransferMediationRuntime::default();
        let id = reducer.admit(rule(), endpoint(1), endpoint(2), 50).unwrap();
        assert!(matches!(
            reducer.prepared(
                id,
                TransferMediationResult::Prepared {
                    bytes: bytes(b"out")
                }
            ),
            Preparation::Ignored
        ));
        let requested = reducer.requested(id, bytes(b"in")).unwrap();
        assert_eq!(
            requested.source.application_instance,
            endpoint(1).application_instance
        );
        assert_eq!(
            requested.recipient.application_instance,
            endpoint(2).application_instance
        );
        assert!(reducer.requested(id, bytes(b"again")).is_none());
        let Preparation::Write(write) = reducer.prepared(
            id,
            TransferMediationResult::Prepared {
                bytes: bytes(b"out"),
            },
        ) else {
            panic!("first preparation must write");
        };
        assert_eq!(write.request, id);
        assert_eq!(write.bytes.as_slice(), b"out");
        assert!(matches!(
            reducer.prepared(
                id,
                TransferMediationResult::Prepared {
                    bytes: bytes(b"again")
                }
            ),
            Preparation::Ignored
        ));
        assert_eq!(
            reducer.delivered(id, Some(3)),
            Some(TransferMediationDelivery::Delivered { bytes_written: 3 })
        );
        assert_eq!(reducer.delivered(id, Some(3)), None);
        assert!(
            matches!(reducer.end(id, TransferMediationEnd::HelperClosed), Some(DesktopEvent::TransferMediationEnded { request, .. }) if request == id)
        );
        assert!(reducer
            .end(id, TransferMediationEnd::HelperClosed)
            .is_none());
        let replacement = reducer.admit(rule(), endpoint(1), endpoint(2), 51).unwrap();
        assert_ne!(replacement, id);
        assert!(matches!(
            reducer.prepared(
                id,
                TransferMediationResult::Prepared {
                    bytes: bytes(b"stale")
                }
            ),
            Preparation::Ignored
        ));
        assert_eq!(reducer.pending[&replacement].phase, Phase::Reading);
    }

    #[test]
    fn mediation_partial_delivery_refusal_and_budget_do_not_authorize_retry() {
        let mut reducer = TransferMediationRuntime::default();
        let id = reducer.admit(rule(), endpoint(1), endpoint(2), 50).unwrap();
        assert!(reducer.requested(id, bytes(b"in")).is_some());
        assert!(matches!(
            reducer.prepared(
                id,
                TransferMediationResult::Prepared {
                    bytes: bytes(b"out")
                }
            ),
            Preparation::Write(_)
        ));
        assert_eq!(
            reducer.delivered(id, Some(2)),
            Some(TransferMediationDelivery::Failed)
        );
        assert_eq!(reducer.delivered(id, Some(3)), None);
        assert!(matches!(
            reducer.prepared(
                id,
                TransferMediationResult::Prepared {
                    bytes: bytes(b"retry")
                }
            ),
            Preparation::Ignored
        ));
        let other = reducer.admit(rule(), endpoint(1), endpoint(2), 50).unwrap();
        assert!(reducer.requested(other, bytes(b"in")).is_some());
        assert!(matches!(
            reducer.prepared(
                other,
                TransferMediationResult::Prepared {
                    bytes: bytes(b"excessive")
                }
            ),
            Preparation::Refused
        ));
        assert!(matches!(
            reducer.prepared(
                other,
                TransferMediationResult::Prepared {
                    bytes: bytes(b"new")
                }
            ),
            Preparation::Ignored
        ));
        while reducer.pending.len() < MAX_TRANSFER_MEDIATIONS {
            assert!(reducer
                .admit(rule(), endpoint(1), endpoint(2), 50)
                .is_some());
        }
        assert!(reducer
            .admit(rule(), endpoint(1), endpoint(2), 50)
            .is_none());
        let _ = reducer.end(id, TransferMediationEnd::SourceGone);
        assert!(reducer
            .admit(rule(), endpoint(1), endpoint(2), 50)
            .is_some());
    }
}

//! Deliberate busy-volume inspection; read authority and cancellation stay exact.
use super::{App, PendingWork, Request};
use crate::removable_devices_protocol as wire;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HolderPhase {
    Inspecting,
    Stopping,
    Finished,
    Cancelled,
    /// The scan finished after Stop; its rows were discarded.
    Discarded,
    Failed,
}

#[derive(Clone, Debug)]
pub struct HolderView {
    pub identity: u64,
    pub volume: wire::Attachment,
    pub query: u64,
    pub phase: HolderPhase,
    pub result: Option<wire::HolderInspection>,
    pub error: Option<String>,
    /// True only when the service's original scan receipt confirmed cancellation.
    pub cancel_confirmed: bool,
}

#[derive(Default)]
pub(super) struct HolderRecovery {
    service: String,
    revision: u64,
    busy: Vec<wire::Attachment>,
    controls: Vec<(u32, wire::Attachment)>,
    // Never reset across service changes so old commands cannot acquire new subjects.
    next_control: u32,
    next_query: u64,
    consumed_query: u64,
    view: Option<HolderView>,
}

/// A cancellation belongs to the original scan's local owner and service nonce.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HolderCancellation {
    pub(crate) identity: u64,
    pub(crate) volume: wire::Attachment,
    pub(crate) query: u64,
}

impl App {
    pub(super) fn holder_controls(&self) -> impl Iterator<Item = (u32, &wire::Attachment)> {
        self.holder_recovery
            .controls
            .iter()
            .filter_map(|(id, busy)| {
                self.volumes
                    .iter()
                    .any(|row| row.attachment.as_ref() == Some(busy))
                    .then_some((*id, busy))
            })
    }

    pub(super) fn holder_control_volume(&self, identity: u64) -> Option<&wire::Attachment> {
        self.holder_controls()
            .find_map(|(id, volume)| (u64::from(id) == identity).then_some(volume))
    }

    pub fn volume_holders(&self) -> Option<&HolderView> {
        self.holder_recovery.view.as_ref()
    }
    pub fn busy_holder_volumes(&self) -> &[wire::Attachment] {
        &self.holder_recovery.busy
    }
    pub fn can_inspect_volume_holders(&self, volume: &wire::Attachment) -> bool {
        self.worker_available
            && self.pending_work.is_none()
            && self.holder_recovery.next_query > self.holder_recovery.consumed_query
            && self.holder_recovery.busy.contains(volume)
            && self.removable.as_ref().is_some_and(|snapshot| {
                snapshot.management_available()
                    && snapshot.service == volume.service
                    && snapshot.volume(volume).is_some()
            })
    }

    pub fn inspect_volume_holders(&mut self, volume: &wire::Attachment) -> bool {
        if !self.can_inspect_volume_holders(volume) {
            return false;
        }
        let query = self.holder_recovery.next_query;
        self.ask(Request::Device(wire::Request::InspectHolders {
            volume: volume.clone(),
            query,
        }));
        let Some(PendingWork::Device { operation, .. }) = &self.pending_work else {
            return false;
        };
        let identity = operation.identity;
        self.holder_recovery.consumed_query = query;
        self.holder_recovery.view = Some(HolderView {
            identity,
            volume: volume.clone(),
            query,
            phase: HolderPhase::Inspecting,
            result: None,
            error: None,
            cancel_confirmed: false,
        });
        true
    }

    pub fn cancel_volume_holders(&mut self) -> bool {
        let Some(view) = &mut self.holder_recovery.view else {
            return false;
        };
        if view.phase != HolderPhase::Inspecting {
            return false;
        }
        view.phase = HolderPhase::Stopping;
        view.result = None;
        let command = HolderCancellation {
            identity: view.identity,
            volume: view.volume.clone(),
            query: view.query,
        };
        self.requests.push(Request::CancelHolderQuery(command));
        true
    }

    pub fn close_volume_holders(&mut self) {
        self.cancel_volume_holders();
        self.holder_recovery.view = None;
    }

    /// Match snapshot authority before taking metadata. Older same-service
    /// receipts may advance the nonce, but never restore older busy targets.
    pub(crate) fn observe_holder_reply(&mut self, reply: &wire::Reply, from_watch: bool) -> bool {
        if reply.next_holder_query == 0
            || reply.busy_volumes.len() > wire::MAX_VOLUMES
            || reply.busy_volumes.iter().any(|volume| {
                volume.service != reply.snapshot.service || reply.snapshot.volume(volume).is_none()
            })
        {
            return false;
        }
        let service = &reply.snapshot.service;
        if self.removable_epoch.as_ref() != Some(service) && !from_watch {
            return false;
        }
        if self.snapshot_conflicts(&reply.snapshot) {
            return false;
        }
        if self.holder_recovery.service != *service {
            self.holder_recovery = HolderRecovery {
                service: service.clone(),
                next_control: self.holder_recovery.next_control,
                ..HolderRecovery::default()
            };
        }
        let recovery = &mut self.holder_recovery;
        let mut changed = recovery.next_query < reply.next_holder_query;
        recovery.next_query = recovery.next_query.max(reply.next_holder_query);
        if (self.removable_epoch.as_ref() == Some(service)
            && reply.snapshot.revision < self.removable_revision)
            || reply.snapshot.revision < recovery.revision
        {
            return changed;
        }
        changed |= recovery.busy != reply.busy_volumes;
        recovery.revision = reply.snapshot.revision;
        recovery.busy = reply.busy_volumes.clone();
        recovery
            .controls
            .retain(|(_, volume)| recovery.busy.contains(volume));
        for volume in &recovery.busy {
            if !recovery.controls.iter().any(|(_, held)| held == volume) {
                let id = recovery.next_control.max(0x4000_0000);
                assert!(id < 0x8000_0000, "holder control identity exhausted");
                recovery.next_control = id + 1;
                recovery.controls.push((id, volume.clone()));
            }
        }
        if recovery
            .view
            .as_ref()
            .is_some_and(|view| reply.snapshot.volume(&view.volume).is_none())
        {
            recovery.view = None;
            changed = true;
        }
        changed
    }

    pub(crate) fn holder_operation_failed(&mut self, identity: u64, reason: &str) {
        if let Some(view) = &mut self.holder_recovery.view {
            if view.identity == identity {
                view.result = None;
                view.error = Some(reason.to_owned());
                view.phase = HolderPhase::Failed;
            }
        }
    }

    pub(crate) fn holder_operation_reply(&mut self, identity: u64, reply: &wire::Reply) {
        if let Some(reason) = &reply.error {
            self.holder_operation_failed(identity, reason);
            return;
        }
        let Some(view) = &mut self.holder_recovery.view else {
            return;
        };
        if view.identity != identity
            || !matches!(view.phase, HolderPhase::Inspecting | HolderPhase::Stopping)
        {
            return;
        }
        let Some(result) = &reply.holders else {
            view.result = None;
            view.error = Some(
                crate::explorer_locale::text(
                    "The device did not return a holder inspection. Ask again.",
                )
                .into(),
            );
            view.phase = HolderPhase::Failed;
            return;
        };
        let service_cancelled = matches!(result.visibility, wire::HolderVisibility::Cancelled);
        if view.phase == HolderPhase::Stopping || service_cancelled {
            view.phase = if service_cancelled {
                HolderPhase::Cancelled
            } else {
                HolderPhase::Discarded
            };
            view.cancel_confirmed = service_cancelled;
            view.result = None;
        } else {
            view.phase = HolderPhase::Finished;
            view.result = Some(result.clone());
        }
        view.error = None;
    }

    /// Cancellation acknowledgement is not the scan's final receipt.
    pub(crate) fn holder_cancellation_event(
        &mut self,
        identity: u64,
        result: Result<wire::Reply, String>,
    ) -> bool {
        let Some(view) = &self.holder_recovery.view else {
            return false;
        };
        if view.identity != identity || view.phase != HolderPhase::Stopping {
            return false;
        }
        let result = result.and_then(|reply| {
            reply.snapshot.validate()?;
            if reply.snapshot.service != view.volume.service
                || reply.opened.is_some()
                || reply.opened_image.is_some()
                || reply.plan.is_some()
                || reply.holders.is_some()
            {
                return Err(crate::explorer_locale::text(
                    "The cancellation reply belongs to another device request.",
                )
                .into());
            }
            if let Some(error) = &reply.error {
                return Err(error.clone());
            }
            Ok(reply)
        });
        match result {
            Ok(reply) => {
                self.observe_holder_reply(&reply, false);
            }
            Err(reason) => {
                if let Some(view) = &mut self.holder_recovery.view {
                    view.error = Some(reason);
                    // Keep stopping until the original receipt settles; do not
                    // replay an uncertain cancellation or show stale rows.
                }
            }
        }
        true
    }

    pub(crate) fn holder_connection_lost(&mut self) -> bool {
        let changed = !self.holder_recovery.busy.is_empty()
            || self
                .holder_recovery
                .view
                .as_ref()
                .is_some_and(|view| view.phase != HolderPhase::Failed || view.result.is_some());
        self.holder_recovery.busy.clear();
        self.holder_recovery.controls.clear();
        if let Some(identity) = self.holder_recovery.view.as_ref().map(|view| view.identity) {
            self.holder_operation_failed(identity, crate::explorer_locale::text("The device connection changed before inspection finished. Ask again for the current volume."));
        }
        changed
    }
}

#[cfg(test)]
#[path = "holders_flow_tests.rs"]
mod tests;

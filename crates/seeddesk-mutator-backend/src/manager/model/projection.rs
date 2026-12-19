use super::super::{
    limits::{MANAGER_BOOT_ID_BYTES, MANAGER_STATUS_TEXT_BYTES},
    presentation::{manager_phase_event_detail, manager_phase_title},
};
use super::{
    bounded_manager_identity, bounded_manager_text, manager_snapshot_allocation_bytes,
    LiveManagerGate, MergeManagerModel,
};
use crate::manager::{canonical_manager_text, manager_phase_key};
use seeddesk_mutator_locale::panels::message;
use seeddesk_workflow::merge_manager_protocol::{
    ManagerEvent, ManagerEventKind, ManagerResponse, ManagerSnapshot,
};
use std::sync::Arc;

impl MergeManagerModel {
    pub(super) fn apply_payload_and_take_snapshot(
        &mut self,
        payload: ManagerResponse,
    ) -> Option<Arc<ManagerSnapshot>> {
        self.online = true;
        match payload {
            ManagerResponse::Snapshot { snapshot } => self.try_apply_snapshot_owned(snapshot),
            ManagerResponse::Event { event } => {
                self.apply_event(&event);
                None
            }
            ManagerResponse::Activity { activity } => {
                self.apply_activity(&activity);
                None
            }
            ManagerResponse::Error { message: error } => {
                self.phase = "Manager error".to_owned();
                self.phase_source = Some(message("manager.error", &[]));
                self.live_gate = None;
                self.note = Some(bounded_manager_text(&error, MANAGER_STATUS_TEXT_BYTES));
                None
            }
            ManagerResponse::ActionAccepted { message, .. } => {
                self.note = Some(bounded_manager_text(&message, MANAGER_STATUS_TEXT_BYTES));
                None
            }
            ManagerResponse::Pong { .. } => None,
        }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn apply_snapshot(&mut self, snapshot: &ManagerSnapshot) {
        let _ = self.try_apply_snapshot_owned(Box::new(snapshot.clone()));
    }

    fn try_apply_snapshot_owned(
        &mut self,
        snapshot: Box<ManagerSnapshot>,
    ) -> Option<Arc<ManagerSnapshot>> {
        let boot_id = bounded_manager_identity(&snapshot.boot_id, MANAGER_BOOT_ID_BYTES);
        // Snapshot fetches and events use separate connections; reject older watermarks to avoid
        // rolling back patched states, but allow equal ones to fill missing proposals.
        if self.boot_id.as_ref() == Some(&boot_id)
            && self
                .snapshot
                .as_ref()
                .is_some_and(|current| current.newest_event_id > snapshot.newest_event_id)
        {
            return None;
        }
        if self.boot_id.as_ref().is_some_and(|known| known != &boot_id) {
            // Reset watermarks and history on boot_id change; event IDs restart per incarnation and
            // the subscriber replays history after this snapshot.
            self.last_event_id = None;
            self.snapshot_event_watermark = None;
            // Event identifiers mean nothing across incarnations, so what the
            // old one left unapplied cannot be compared with this one's
            // numbering. This snapshot is the new state authority outright.
            self.unapplied_event_id = None;
            self.close_current();
            self.forget_all_entries();
        }
        self.boot_id = Some(boot_id);
        let snapshot_retained_bytes = manager_snapshot_allocation_bytes(&snapshot);
        self.phase = if snapshot.flake_gate.is_some() {
            "Flake Gate".to_owned()
        } else {
            canonical_manager_text(|| manager_phase_title(&snapshot.phase))
        };
        self.phase_source = Some(message(
            if snapshot.flake_gate.is_some() {
                "manager.flake_title"
            } else {
                manager_phase_key(&snapshot.phase)
            },
            &[],
        ));
        self.live_gate = LiveManagerGate::of(&snapshot.phase, self.live_gate.as_ref());
        self.note = None;
        // Move the complete queue into shared ownership without cloning its
        // records. The UI receives another `Arc` while it adopts landed
        // records, then drops that handle.
        self.snapshot = None;
        self.snapshot_retained_bytes = 0;
        if let Some(activity) = snapshot.activity.as_ref() {
            self.apply_activity(activity);
        }
        self.snapshot_event_watermark = Some(snapshot.newest_event_id);
        // Only clear unapplied_event_id if this snapshot is at least as new, since raced fetches
        // can return older state.
        if self
            .unapplied_event_id
            .is_some_and(|event_id| event_id <= snapshot.newest_event_id)
        {
            self.unapplied_event_id = None;
        }
        let snapshot = Arc::<ManagerSnapshot>::from(snapshot);
        self.snapshot = Some(Arc::clone(&snapshot));
        self.snapshot_retained_bytes = snapshot_retained_bytes;
        // Reapply the history budget after its status detail changed.
        self.forget_old_entries();
        Some(snapshot)
    }
    /// Remember that this event carried proposal state the snapshot could not
    /// take in. Only the newest such event is kept: a snapshot new enough to
    /// include it includes every older one too.
    fn note_unapplied_event(&mut self, event_id: u64) {
        if self.unapplied_event_id.is_none_or(|known| event_id > known) {
            self.unapplied_event_id = Some(event_id);
        }
    }
    pub fn apply_event(&mut self, event: &ManagerEvent) {
        if self
            .last_event_id
            .is_some_and(|last| event.event_id <= last)
        {
            return;
        }
        self.last_event_id = Some(event.event_id);
        let mut snapshot_changed = false;
        if self
            .snapshot_event_watermark
            .is_none_or(|watermark| event.event_id > watermark)
        {
            match &event.kind {
                ManagerEventKind::PhaseChanged { to, .. } => {
                    self.phase = canonical_manager_text(|| manager_phase_title(to));
                    self.phase_source = Some(message(manager_phase_key(to), &[]));
                    self.live_gate = LiveManagerGate::of(to, self.live_gate.as_ref());
                    if let Some(snapshot) = self.snapshot.as_mut() {
                        let snapshot = Arc::make_mut(snapshot);
                        snapshot.phase = to.as_ref().clone();
                        snapshot.flake_gate = None;
                        snapshot.newest_event_id = event.event_id;
                        self.note = None;
                        snapshot_changed = true;
                    } else {
                        self.note = Some(bounded_manager_text(
                            &canonical_manager_text(|| manager_phase_event_detail(to)),
                            MANAGER_STATUS_TEXT_BYTES,
                        ));
                    }
                }
                ManagerEventKind::ProposalStatusChanged {
                    proposal_id,
                    status,
                } => {
                    let mut recorded = false;
                    if let Some(snapshot) = self.snapshot.as_mut() {
                        let snapshot = Arc::make_mut(snapshot);
                        if let Some(proposal) = snapshot
                            .proposals
                            .iter_mut()
                            .find(|proposal| proposal.proposal_id == *proposal_id)
                        {
                            proposal.status = status.clone();
                            recorded = true;
                        }
                        snapshot.newest_event_id = event.event_id;
                        self.note = None;
                        snapshot_changed = true;
                    }
                    if !recorded {
                        self.note_unapplied_event(event.event_id);
                    }
                }
                // A proposal missing from this window's snapshot cannot be patched, nor can
                // following status changes land; flag it so a fresh snapshot is requested.
                ManagerEventKind::ProposalSubmitted { proposal_id, .. }
                    if !self.snapshot.as_ref().is_some_and(|snapshot| {
                        snapshot
                            .proposals
                            .iter()
                            .any(|proposal| proposal.proposal_id == *proposal_id)
                    }) =>
                {
                    self.note_unapplied_event(event.event_id);
                }
                ManagerEventKind::DependencyApprovalChanged { question } => {
                    if let Some(snapshot) = self.snapshot.as_mut() {
                        let snapshot = Arc::make_mut(snapshot);
                        snapshot.dependency_approval = question.as_deref().cloned();
                        snapshot.newest_event_id = event.event_id;
                        self.note = None;
                        snapshot_changed = true;
                    } else {
                        self.note_unapplied_event(event.event_id);
                    }
                }
                _ => {}
            }
        }
        if snapshot_changed {
            self.refresh_snapshot_retained_bytes();
        }
        self.apply_event_to_history(event);
    }

    fn refresh_snapshot_retained_bytes(&mut self) {
        self.snapshot_retained_bytes = self
            .snapshot
            .as_deref()
            .map_or(0, manager_snapshot_allocation_bytes);
    }
}

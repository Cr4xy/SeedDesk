use super::{ChatHostRuntime, NESTED_VM_BOOTSTRAP_ARTIFACTS_ENV, NESTED_VM_BOOTSTRAP_REVISION_ENV};
use crate::{
    accepted_proof_is_bootable, bounded_chat_control_text, bounded_one_line,
    chat_host_error_response, diagnostic_line, running_inside_nested_vm,
    validate_protected_artifacts, validate_vm_lab_artifacts, vm_bridge, vm_controller, vm_lease,
    ChatHostWirePayload, ChatHostWireRequest, ChatHostWireResponse, ProtectedArtifactDirectory,
    VmControlActionWire, VmStatusWire,
};
use anyhow::{bail, ensure, Context, Result};
use std::{path::PathBuf, sync::Arc};

pub const FAULT_TWINS_MISSING: &str = "this chat's diagnostic VM bundle was composed over its copied canonical runtime and carries no fault-instrumented twins, which the fault profile boots. Run `make vm-build FAULT_TWINS=1` to build the complete runtime with them (every component the runtime component store keeps is reused), then call vm_boot_current again.";

pub struct SelectedVmBundle {
    revision_oid: String,
    accepted: bool,
    artifacts: PathBuf,
    guard: Option<Arc<ProtectedArtifactDirectory>>,
}

/// Whether starting one guest creates a new lifecycle receipt or continues
/// the reprovision receipt that first had to reap the previous incarnation.
pub enum VmIncarnationLifecycle {
    Begin {
        operation_id: String,
        operation: vm_lease::VmLifecycleKind,
    },
    Continue {
        operation_id: String,
    },
}

impl VmIncarnationLifecycle {
    fn operation_id(&self) -> &str {
        match self {
            Self::Begin { operation_id, .. } | Self::Continue { operation_id } => operation_id,
        }
    }
}

impl ChatHostRuntime {
    /// Serial VM tick loop; order is an invariant: read durable archive marker first (invalidating
    /// leases before use), handle worker reports next, and publish the gateway last from the
    /// settled state machine.
    pub fn advance_vm(&mut self) {
        self.observe_vm_archive_state();
        if self
            .host
            .session
            .build_broker
            .vm_gateway()
            .window_control
            .refresh(self.vm.archived())
        {
            self.revision = self.revision.wrapping_add(1).max(1);
            // A detached guardian keeps this host only while it holds the
            // person's window grant, and waits for the store to say anything
            // changed: tell it once the grant no longer stands.
            let grant = self
                .host
                .session
                .build_broker
                .vm_gateway()
                .window_control
                .state()
                .is_some_and(|status| status.holds_a_grant());
            if !grant {
                let identity = self.own_identity();
                self.host
                    .session
                    .ownership
                    .store
                    .publish_chat_change(&identity);
            }
        }
        self.drain_vm_lifecycle_requests();
        self.drain_vm_worker_events();
        self.reconcile_vm_worker();
        self.start_deferred_vm_boot();
        self.publish_vm_authority();
    }

    /// Polls the durable archive marker because archiving from another window sends no message to
    /// this host; operates independently of agent retirement so an active turn loses its VM
    /// immediately upon archive.
    fn observe_vm_archive_state(&mut self) {
        if !std::mem::take(&mut self.vm_archive_dirty) {
            return;
        }
        let archived = self
            .host
            .session
            .ownership
            .store
            .read_chat_archived(&self.host.session.workspace.identity);
        let archive_changed = self.vm.archived() != archived;
        if let Some(authority) = self.vm.set_archived(archived) {
            let _ = diagnostic_line(format!(
                "mutator_vm_revoked chat={} epoch={} reason=archived\n",
                self.host.session.workspace.identity, authority.epoch
            ));
            self.stop_vm_worker();
            self.vm_boot_after_stop = None;
            if self.vm_worker.is_none() {
                let _ = self.vm.note_stopped(authority);
                self.vm_artifact_guard = None;
            }
        }
        if archive_changed {
            self.revision = self.revision.wrapping_add(1).max(1);
        }
    }

    pub fn drain_vm_lifecycle_requests(&mut self) {
        while let Ok(job) = self.vm_lifecycle_requests.try_recv() {
            let reply = if self.vm.authorize_lifecycle() != Ok(job.epoch) {
                vm_bridge::VmPortalReply::new(
                    vm_bridge::VmPortalOutcome::Revoked,
                    "this chat's human VM lab grant no longer authorizes that lifecycle request",
                    serde_json::json!({"tool": job.request.tool()}),
                )
            } else {
                match job.request {
                    vm_bridge::VmToolRequest::BootRevision {
                        profile,
                        revision_oid,
                    } => self.boot_vm_revision_as(
                        profile,
                        vm_lease::VmLifecycleKind::Boot,
                        Some(&revision_oid),
                    ),
                    vm_bridge::VmToolRequest::BootCurrent { profile } => {
                        self.boot_current_vm(profile)
                    }
                    vm_bridge::VmToolRequest::Pause => self.pause_current_vm(false, None),
                    vm_bridge::VmToolRequest::Reprovision { profile } => {
                        self.pause_current_vm(true, Some(profile))
                    }
                    _ => vm_bridge::VmPortalReply::new(
                        vm_bridge::VmPortalOutcome::Failed,
                        "a guest operation reached the VM lab lifecycle supervisor",
                        serde_json::json!({"tool": job.request.tool()}),
                    ),
                }
            };
            // Publish receipt before replying so an immediate vm_wait never sees an unknown
            // operation.
            self.publish_vm_authority();
            let _ = job.reply.try_send(reply);
        }
    }

    pub fn select_current_vm_bundle(
        &self,
        profile: vm_bridge::VmProfile,
    ) -> Result<SelectedVmBundle> {
        ensure!(
            profile != vm_bridge::VmProfile::Nested || !running_inside_nested_vm(),
            "the nested profile is available only on the host lab; its candidate Mutator may boot one bounded child layer, not recursively nest another"
        );
        ensure!(
            self.host.session.workspace.has_worktree(),
            "{}",
            crate::NO_WORKTREE_SENTENCE
        );
        let assessment = self.host.session.workspace.inspect()?;
        ensure!(
            !assessment.dirty,
            "commit the worktree before booting it; a VM lab always names one exact commit"
        );
        let state = self.host.session.build_broker.build_state();
        // Prefers authoritative accepted bundles; fault requires diagnostic twins, and nested also
        // prefers an exact twin-carrying bundle so the outer guest's Mutator can exercise a
        // fault-profile child (falling back to accepted runtime).
        let exact_lab_available = state
            .lab_bundle
            .as_ref()
            .is_some_and(|(receipt, artifacts)| {
                receipt.head_oid == assessment.head_oid
                    && vm_controller::artifacts_support_fault_profile(&artifacts.pinned_path())
            });
        if profile != vm_bridge::VmProfile::Fault
            && !(profile == vm_bridge::VmProfile::Nested && exact_lab_available)
        {
            if let (Some(receipt), Some(artifacts)) = (
                state.attestation.as_ref(),
                state.protected_artifacts.as_ref(),
            ) {
                if receipt.head_oid == assessment.head_oid
                    && accepted_proof_is_bootable(receipt, artifacts)
                {
                    validate_protected_artifacts(artifacts, true)?;
                    vm_controller::artifact_names(&artifacts.pinned_path())?;
                    return Ok(SelectedVmBundle {
                        revision_oid: receipt.runtime_head_oid.clone(),
                        accepted: true,
                        artifacts: artifacts.pinned_path(),
                        guard: Some(Arc::clone(artifacts)),
                    });
                }
            }
        }
        if let Some((receipt, artifacts)) = state
            .lab_bundle
            .as_ref()
            .filter(|(receipt, _)| receipt.head_oid == assessment.head_oid)
        {
            ensure!(!receipt.accepted, "a VM lab receipt claimed acceptance");
            validate_vm_lab_artifacts(artifacts, true)?;
            ensure!(
                profile != vm_bridge::VmProfile::Fault
                    || vm_controller::artifacts_support_fault_profile(&artifacts.pinned_path()),
                "{FAULT_TWINS_MISSING}"
            );
            return Ok(SelectedVmBundle {
                revision_oid: receipt.head_oid.clone(),
                accepted: false,
                artifacts: artifacts.pinned_path(),
                guard: Some(Arc::clone(artifacts)),
            });
        }
        // Bootstraps an outer-lab SeedDesk with its own exact installed bundle to test a changed VM
        // controller under the nested profile; diagnostic-only and never stored as a build proof.
        if std::env::var(NESTED_VM_BOOTSTRAP_REVISION_ENV).as_deref()
            == Ok(assessment.head_oid.as_str())
        {
            let artifacts = PathBuf::from(
                std::env::var_os(NESTED_VM_BOOTSTRAP_ARTIFACTS_ENV)
                    .context("nested VM bootstrap artifact directory is missing")?,
            );
            vm_controller::artifact_names(&artifacts)
                .context("validate the nested VM bootstrap runtime bundle")?;
            ensure!(
                profile != vm_bridge::VmProfile::Fault
                    || vm_controller::artifacts_support_fault_profile(&artifacts),
                "the nested bootstrap bundle has no complete fault-instrumented runtime; boot the outer nested lab from `make vm-build` output"
            );
            return Ok(SelectedVmBundle {
                revision_oid: assessment.head_oid,
                accepted: false,
                artifacts,
                guard: None,
            });
        }
        bail!(
            "exact commit {} has no complete VM bundle. Run `make vm-build`{}, then call vm_boot_current again. This diagnostic build does not accept the revision.",
            &assessment.head_oid[..assessment.head_oid.len().min(12)],
            if profile == vm_bridge::VmProfile::Fault {
                " FAULT_TWINS=1"
            } else {
                ""
            }
        )
    }

    fn select_vm_revision(
        &self,
        profile: vm_bridge::VmProfile,
        revision: Option<&str>,
    ) -> Result<SelectedVmBundle> {
        let Some(revision) = revision else {
            return self.select_current_vm_bundle(profile);
        };
        crate::vm_experiment::exact_revision(revision)?;
        if let Ok(current) = self.select_current_vm_bundle(profile) {
            if current.revision_oid == revision {
                return Ok(current);
            }
        }
        ensure!(
            profile != vm_bridge::VmProfile::Nested,
            "baseline comparison does not recursively nest guests"
        );
        if let Some((receipt, artifacts)) =
            crate::gate::restore_vm_baseline(&self.host.session.workspace)?
        {
            if receipt.runtime_head_oid == revision {
                ensure!(
                    profile != vm_bridge::VmProfile::Fault
                        || vm_controller::artifacts_support_fault_profile(&artifacts.pinned_path()),
                    "the baseline does not include fault-profile artifacts"
                );
                return Ok(SelectedVmBundle {
                    revision_oid: revision.to_owned(),
                    accepted: false,
                    artifacts: artifacts.pinned_path(),
                    guard: Some(artifacts),
                });
            }
        }
        bail!("the selected revision has no retained runtime in this chat; select its copied baseline or build this worktree's exact commit with make vm-build")
    }

    fn start_vm_incarnation(
        &mut self,
        profile: vm_bridge::VmProfile,
        lifecycle: VmIncarnationLifecycle,
        revision: Option<&str>,
    ) -> Result<vm_lease::VmAuthority> {
        if let Some(reason) = crate::coordination::quarantine_refusal(
            &self.host.session.ownership.store,
            &self.host.session.workspace.identity,
        ) {
            bail!(reason);
        }
        ensure!(
            self.vm_worker.is_none(),
            "the current guest must be paused before another can boot"
        );
        let epoch = self
            .vm
            .authorize_lifecycle()
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        ensure!(
            self.vm.phase() == vm_lease::VmPhase::Idle,
            "the VM lab is {}, not idle",
            self.vm.phase().wire()
        );
        let bundle = self.select_vm_revision(profile, revision)?;
        self.start_vm_bundle(epoch, profile, lifecycle, bundle)
    }

    fn start_vm_bundle(
        &mut self,
        epoch: u64,
        profile: vm_bridge::VmProfile,
        lifecycle: VmIncarnationLifecycle,
        bundle: SelectedVmBundle,
    ) -> Result<vm_lease::VmAuthority> {
        let authority = self
            .vm
            .begin_boot(
                epoch,
                bundle.revision_oid.clone(),
                bundle.accepted,
                profile.wire().to_owned(),
            )
            .context("the VM lab changed before its guest could start")?;
        let operation_id = lifecycle.operation_id().to_owned();
        let lifecycle_recorded = match lifecycle {
            VmIncarnationLifecycle::Begin {
                operation_id,
                operation,
            } => self.vm.begin_lifecycle_operation(
                operation_id,
                operation,
                authority.epoch,
                Some(authority.incarnation),
                vm_lease::VmLifecyclePhase::WaitingForSlot,
                "Waiting for a shared VM slot.".to_owned(),
            ),
            VmIncarnationLifecycle::Continue { operation_id } => self
                .vm
                .advance_lifecycle_operation(
                    &operation_id,
                    authority.epoch,
                    Some(authority.incarnation),
                    vm_lease::VmLifecyclePhase::WaitingForSlot,
                    "The previous guest was reaped; waiting for a shared VM slot for the fresh overlay."
                        .to_owned(),
                ),
        };
        let started = (|| {
            ensure!(lifecycle_recorded,
                "the VM lifecycle operation lost its grant or incarnation before the guest worker started"
            );
            let nonce = self
                .vm
                .run()
                .map(|run| run.nonce.clone())
                .context("the VM lab grant disappeared")?;
            let config = vm_controller::VmWorkerConfig {
                process_lease: std::sync::Arc::new(
                    self.host
                        .session
                        .ownership
                        .store
                        .claim_chat_process_presence(&self.host.session.workspace.identity)?
                        .context("the chat's files are being retired")?,
                ),
                chat_identity: self.host.session.workspace.identity.clone(),
                chat_id: self.host.session.id,
                authority,
                nonce,
                canonical_root: self.host.session.workspace.canonical_root.clone(),
                common_git_directory: self.host.session.workspace.common_git_directory.clone(),
                artifacts: bundle.artifacts,
                workspace: self.host.session.workspace.path.clone(),
                revision_oid: bundle.revision_oid,
                accepted: bundle.accepted,
                profile,
                state_directory: self.vm_state_directory.clone(),
            };
            vm_controller::VmWorkerHandle::start(config, self.vm_event_sender.clone())
        })();
        match started {
            Ok(worker) => {
                self.vm_artifact_guard = bundle.guard;
                self.vm_worker = Some(worker);
                Ok(authority)
            }
            Err(error) => {
                self.vm.note_failed(
                    authority,
                    format!("could not start the VM worker: {error:#}"),
                );
                let _ = self.vm.finish_lifecycle_operation(
                    &operation_id,
                    authority.epoch,
                    vm_lease::VmLifecycleOutcome::Failed,
                    "The guest could not be started.".to_owned(),
                );
                Err(error)
            }
        }
    }

    fn boot_current_vm(&mut self, profile: vm_bridge::VmProfile) -> vm_bridge::VmPortalReply {
        self.boot_current_vm_as(profile, vm_lease::VmLifecycleKind::Boot)
    }

    fn boot_current_vm_as(
        &mut self,
        profile: vm_bridge::VmProfile,
        operation: vm_lease::VmLifecycleKind,
    ) -> vm_bridge::VmPortalReply {
        self.boot_vm_revision_as(profile, operation, None)
    }

    fn boot_vm_revision_as(
        &mut self,
        profile: vm_bridge::VmProfile,
        operation: vm_lease::VmLifecycleKind,
        revision: Option<&str>,
    ) -> vm_bridge::VmPortalReply {
        if self.vm.phase() != vm_lease::VmPhase::Idle {
            return vm_bridge::VmPortalReply::new(
                vm_bridge::VmPortalOutcome::Refused,
                format!(
                    "The VM lab is {}. Pause its current guest before booting another revision.",
                    self.vm.phase().wire()
                ),
                serde_json::json!({"phase": self.vm.phase().wire()}),
            );
        }
        let operation_id = uuid::Uuid::new_v4().simple().to_string();
        match self.start_vm_incarnation(
            profile,
            VmIncarnationLifecycle::Begin {
                operation_id: operation_id.clone(),
                operation,
            },
            revision,
        ) {
            Ok(authority) => {
                self.revision = self.revision.wrapping_add(1).max(1);
                vm_bridge::VmPortalReply::new(
                    vm_bridge::VmPortalOutcome::Ok,
                    format!(
                        "The {} guest is waiting for a shared VM slot.",
                        profile.wire()
                    ),
                    serde_json::json!({
                        "operation_id": operation_id,
                        "operation": operation.wire(),
                        // Keep "phase" stable for existing callers; operation_phase is additive for
                        // vm_wait.
                        "phase": "waiting",
                        "operation_phase": vm_lease::VmLifecyclePhase::WaitingForSlot.wire(),
                        "completed": false,
                        "final_outcome": serde_json::Value::Null,
                        "epoch": authority.epoch,
                        "incarnation": authority.incarnation,
                        "profile": profile.wire(),
                    }),
                )
            }
            Err(error) => vm_bridge::VmPortalReply::new(
                vm_bridge::VmPortalOutcome::Refused,
                bounded_chat_control_text(&format!("{error:#}"), 1024),
                serde_json::json!({"phase": self.vm.phase().wire()}),
            ),
        }
    }

    fn pause_current_vm(
        &mut self,
        reprovision: bool,
        profile: Option<vm_bridge::VmProfile>,
    ) -> vm_bridge::VmPortalReply {
        if self.vm.phase() == vm_lease::VmPhase::Idle {
            if let Some(profile) = profile {
                return self.boot_current_vm_as(profile, vm_lease::VmLifecycleKind::Reprovision);
            }
            let epoch = self
                .vm
                .authorize_lifecycle()
                .expect("an idle VM lab retains lifecycle authority");
            let operation_id = uuid::Uuid::new_v4().simple().to_string();
            let recorded = self.vm.begin_lifecycle_operation(
                operation_id.clone(),
                vm_lease::VmLifecycleKind::Pause,
                epoch,
                None,
                vm_lease::VmLifecyclePhase::Idle,
                "The VM lab was already idle; no shared VM slot was held.".to_owned(),
            );
            debug_assert!(recorded);
            let _ = self.vm.finish_lifecycle_operation(
                &operation_id,
                epoch,
                vm_lease::VmLifecycleOutcome::Idle,
                "The VM lab was already idle; no shared VM slot was held.".to_owned(),
            );
            return vm_bridge::VmPortalReply::new(
                vm_bridge::VmPortalOutcome::Ok,
                "The VM lab is already idle; no shared VM slot is held.",
                serde_json::json!({
                    "operation_id": operation_id,
                    "operation": vm_lease::VmLifecycleKind::Pause.wire(),
                    "phase": vm_lease::VmLifecyclePhase::Idle.wire(),
                    "operation_phase": vm_lease::VmLifecyclePhase::Idle.wire(),
                    "completed": true,
                    "final_outcome": vm_lease::VmLifecycleOutcome::Idle.wire(),
                }),
            );
        }
        let Some(authority) = self.vm.run().map(|run| vm_lease::VmAuthority {
            epoch: run.epoch,
            incarnation: run.incarnation,
        }) else {
            return vm_bridge::VmPortalReply::new(
                vm_bridge::VmPortalOutcome::Unavailable,
                "This chat has no granted VM lab.",
                serde_json::json!({"phase": self.vm.phase().wire()}),
            );
        };
        if !matches!(
            self.vm.phase(),
            vm_lease::VmPhase::Waiting
                | vm_lease::VmPhase::Booting
                | vm_lease::VmPhase::Ready
                | vm_lease::VmPhase::Degraded
        ) {
            return vm_bridge::VmPortalReply::new(
                vm_bridge::VmPortalOutcome::Refused,
                format!(
                    "The VM lab cannot pause while it is {}.",
                    self.vm.phase().wire()
                ),
                serde_json::json!({"phase": self.vm.phase().wire()}),
            );
        }
        let operation = if reprovision {
            vm_lease::VmLifecycleKind::Reprovision
        } else {
            vm_lease::VmLifecycleKind::Pause
        };
        let operation_id = uuid::Uuid::new_v4().simple().to_string();
        let detail = if reprovision {
            "Discarding the current guest before a fresh reprovision.".to_owned()
        } else {
            "Pausing the guest and releasing its shared VM slot.".to_owned()
        };
        let recorded = self.vm.begin_lifecycle_operation(
            operation_id.clone(),
            operation,
            authority.epoch,
            (!reprovision).then_some(authority.incarnation),
            vm_lease::VmLifecyclePhase::StoppingGuest,
            detail.clone(),
        );
        debug_assert!(recorded);
        if !recorded || !self.vm.pause(authority, detail) {
            let _ = self.vm.finish_lifecycle_operation(
                &operation_id,
                authority.epoch,
                vm_lease::VmLifecycleOutcome::Failed,
                "The guest could not enter its requested lifecycle transition.".to_owned(),
            );
            return vm_bridge::VmPortalReply::new(
                vm_bridge::VmPortalOutcome::Refused,
                "The VM lab changed before its lifecycle transition could start.",
                serde_json::json!({"phase": self.vm.phase().wire()}),
            );
        }
        self.vm_boot_after_stop = profile.map(|profile| (profile, operation_id.clone()));
        self.stop_vm_worker();
        self.revision = self.revision.wrapping_add(1).max(1);
        vm_bridge::VmPortalReply::new(
            vm_bridge::VmPortalOutcome::Ok,
            if reprovision {
                "The current guest is being reaped. A fresh overlay will boot after its slot is released."
            } else {
                "The current guest is being reaped; the human lab grant remains."
            },
            serde_json::json!({
                "operation_id": operation_id,
                "operation": operation.wire(),
                "phase": "pausing",
                "operation_phase": vm_lease::VmLifecyclePhase::StoppingGuest.wire(),
                "completed": false,
                "final_outcome": serde_json::Value::Null,
                "reprovision": reprovision,
            }),
        )
    }

    fn start_deferred_vm_boot(&mut self) {
        if self.vm.phase() != vm_lease::VmPhase::Idle || self.vm_worker.is_some() {
            return;
        }
        let Some((profile, operation_id)) = self.vm_boot_after_stop.take() else {
            return;
        };
        let epoch = self.vm.authorize_lifecycle().ok();
        if let Err(error) = self.start_vm_incarnation(
            profile,
            VmIncarnationLifecycle::Continue {
                operation_id: operation_id.clone(),
            },
            None,
        ) {
            let detail = bounded_chat_control_text(&format!("{error:#}"), 512);
            if let Some(epoch) = epoch {
                let _ = self.vm.finish_lifecycle_operation(
                    &operation_id,
                    epoch,
                    vm_lease::VmLifecycleOutcome::Failed,
                    format!(
                        "Reprovisioning could not start the fresh guest: {}",
                        vm_controller::without_host_paths(&detail)
                    ),
                );
                let _ = self.vm.note_idle_detail(
                    epoch,
                    format!("The VM lab is granted and idle. Reprovisioning failed: {detail}"),
                );
            }
            let _ = diagnostic_line(format!(
                "mutator_vm_reprovision_failed chat={} reason={}\n",
                self.host.session.workspace.identity,
                bounded_one_line(&detail, 512, "no reason given")
            ));
        }
    }

    fn drain_vm_worker_events(&mut self) {
        while let Ok(event) = self.vm_events.try_recv() {
            let changed = match event {
                vm_controller::VmWorkerEvent::Waiting { authority, detail } => {
                    self.vm.note_waiting(authority, detail.clone())
                        | self.vm.advance_lifecycle_for_authority(
                            authority,
                            vm_lease::VmLifecyclePhase::WaitingForSlot,
                            detail,
                        )
                }
                vm_controller::VmWorkerEvent::SlotHeld { authority, slot } => {
                    self.vm.note_slot_held(authority, slot)
                        | self.vm.advance_lifecycle_for_authority(
                            authority,
                            vm_lease::VmLifecyclePhase::PreparingGuest,
                            format!("Preparing the guest in shared VM slot {slot}."),
                        )
                }
                vm_controller::VmWorkerEvent::Progress {
                    authority,
                    phase,
                    detail,
                } => self
                    .vm
                    .advance_lifecycle_for_authority(authority, phase, detail),
                vm_controller::VmWorkerEvent::Ready { authority, facts } => {
                    let desktop_ready = facts.desktop_ready;
                    let slot = facts.slot;
                    let applications = facts.applications.len();
                    let accepted = self.vm.note_ready(authority, &facts);
                    let lifecycle_finished = accepted
                        && self.vm.finish_lifecycle_for_authority(
                            authority,
                            if desktop_ready {
                                vm_lease::VmLifecycleOutcome::Ready
                            } else {
                                vm_lease::VmLifecycleOutcome::Degraded
                            },
                            if desktop_ready {
                                format!(
                                    "The guest and SeedDesk are ready in shared VM slot {slot} with {applications} application(s)."
                                )
                            } else {
                                "The guest is reachable, but SeedDesk did not become ready; diagnostics remain available."
                                    .to_owned()
                            },
                        );
                    if accepted {
                        let _ = diagnostic_line(format!(
                            "mutator_vm_ready chat={} epoch={} incarnation={} slot={} desktop_ready={} applications={}\n",
                            self.host.session.workspace.identity,
                            authority.epoch,
                            authority.incarnation,
                            slot,
                            desktop_ready,
                            applications
                        ));
                    }
                    accepted | lifecycle_finished
                }
                vm_controller::VmWorkerEvent::Health {
                    authority,
                    desktop_ready,
                    desktop_failure,
                } => self
                    .vm
                    .note_health(authority, desktop_ready, desktop_failure),
                vm_controller::VmWorkerEvent::Failed { authority, reason } => {
                    let operation = self
                        .vm
                        .active_lifecycle_operation()
                        .filter(|operation| operation.epoch == authority.epoch)
                        .map(|operation| (operation.operation_id.clone(), operation.operation));
                    let was_pausing = self.vm.phase() == vm_lease::VmPhase::Pausing;
                    let accepted = self.vm.note_worker_failed(authority, reason.clone());
                    let lifecycle_changed = if accepted {
                        match operation {
                            Some((operation_id, vm_lease::VmLifecycleKind::Pause))
                                if was_pausing =>
                            {
                                self.vm.finish_lifecycle_operation(
                                    &operation_id,
                                    authority.epoch,
                                    vm_lease::VmLifecycleOutcome::Idle,
                                    "The guest was reaped and its shared VM slot was released."
                                        .to_owned(),
                                )
                            }
                            Some((_, vm_lease::VmLifecycleKind::Reprovision)) if was_pausing => {
                                false
                            }
                            Some((operation_id, _)) => self.vm.finish_lifecycle_operation(
                                &operation_id,
                                authority.epoch,
                                vm_lease::VmLifecycleOutcome::Failed,
                                format!(
                                    "The guest stopped during this operation: {}",
                                    vm_controller::without_host_paths(&reason)
                                ),
                            ),
                            None => false,
                        }
                    } else {
                        false
                    };
                    if accepted {
                        self.vm_worker = None;
                        self.vm_artifact_guard = None;
                    }
                    accepted | lifecycle_changed
                }
                vm_controller::VmWorkerEvent::Stopped { authority } => {
                    let operation = self
                        .vm
                        .active_lifecycle_operation()
                        .filter(|operation| operation.epoch == authority.epoch)
                        .map(|operation| (operation.operation_id.clone(), operation.operation));
                    let accepted = self.vm.note_stopped(authority);
                    let lifecycle_changed = if accepted {
                        match operation {
                            Some((operation_id, vm_lease::VmLifecycleKind::Pause)) => {
                                self.vm.finish_lifecycle_operation(
                                    &operation_id,
                                    authority.epoch,
                                    vm_lease::VmLifecycleOutcome::Idle,
                                    "The guest was reaped and its shared VM slot was released."
                                        .to_owned(),
                                )
                            }
                            Some((_, vm_lease::VmLifecycleKind::Reprovision)) => false,
                            Some((operation_id, _)) => self.vm.finish_lifecycle_operation(
                                &operation_id,
                                authority.epoch,
                                vm_lease::VmLifecycleOutcome::Failed,
                                "The guest stopped before its lifecycle operation completed."
                                    .to_owned(),
                            ),
                            None => false,
                        }
                    } else {
                        false
                    };
                    if accepted {
                        self.vm_worker = None;
                        self.vm_artifact_guard = None;
                    }
                    accepted | lifecycle_changed
                }
            };
            if changed {
                self.revision = self.revision.wrapping_add(1).max(1);
            }
        }
    }

    fn reconcile_vm_worker(&mut self) {
        let phase = self.vm.phase();
        if matches!(
            phase,
            vm_lease::VmPhase::Stopping | vm_lease::VmPhase::Pausing
        ) {
            self.stop_vm_worker();
        }
        // Worker sends its final event before returning; drain once more after finished() before
        // treating exit as silent.
        if self
            .vm_worker
            .as_ref()
            .is_some_and(vm_controller::VmWorkerHandle::finished)
        {
            self.drain_vm_worker_events();
        }
        if self
            .vm_worker
            .as_ref()
            .is_some_and(vm_controller::VmWorkerHandle::finished)
        {
            let authority = self.vm_worker.as_ref().map_or(
                vm_lease::VmAuthority {
                    epoch: 0,
                    incarnation: 0,
                },
                |worker| worker.authority(),
            );
            let operation = self
                .vm
                .active_lifecycle_operation()
                .filter(|operation| operation.epoch == authority.epoch)
                .map(|operation| (operation.operation_id.clone(), operation.operation));
            let was_pausing = self.vm.phase() == vm_lease::VmPhase::Pausing;
            self.vm_worker = None;
            self.vm_artifact_guard = None;
            if self.vm.note_worker_failed(
                authority,
                "the VM worker ended without reporting an outcome".to_owned(),
            ) {
                match operation {
                    Some((operation_id, vm_lease::VmLifecycleKind::Pause)) if was_pausing => {
                        let _ = self.vm.finish_lifecycle_operation(
                            &operation_id,
                            authority.epoch,
                            vm_lease::VmLifecycleOutcome::Idle,
                            "The guest was reaped and its shared VM slot was released.".to_owned(),
                        );
                    }
                    Some((_, vm_lease::VmLifecycleKind::Reprovision)) if was_pausing => {}
                    Some((operation_id, _)) => {
                        let _ = self.vm.finish_lifecycle_operation(
                            &operation_id,
                            authority.epoch,
                            vm_lease::VmLifecycleOutcome::Failed,
                            "The guest stopped without a final result.".to_owned(),
                        );
                    }
                    None => {}
                }
                self.revision = self.revision.wrapping_add(1).max(1);
            }
        }
    }

    pub(in crate::host::runtime) fn stop_vm_worker(&mut self) {
        if let Some(worker) = self.vm_worker.as_ref() {
            worker.request_stop();
        }
    }

    pub fn publish_vm_authority(&mut self) {
        let build_state = self.host.session.build_broker.build_state();
        let assessment = &self.host.session.workspace_assessment;
        if self.vm_published_revision.as_ref().is_some_and(
            |(lease_revision, build_revision, head_oid, dirty)| {
                *lease_revision == self.vm.revision()
                    && *build_revision == build_state.revision
                    && head_oid == &assessment.head_oid
                    && *dirty == assessment.dirty
            },
        ) {
            return;
        }
        self.vm_published_revision = Some((
            self.vm.revision(),
            build_state.revision,
            assessment.head_oid.clone(),
            assessment.dirty,
        ));
        let authorized = self.vm.authorize().ok().and_then(|authority| {
            self.vm_worker
                .as_ref()
                // The worker's own epoch has to be one the lease still
                // accepts results from, so an invalidated lease can never
                // publish a way to reach the guest it used to own.
                .filter(|worker| {
                    worker.authority() == authority && self.vm.accepts_result(authority)
                })
                .map(|worker| (authority, worker.jobs()))
        });
        let lifecycle = self
            .vm
            .authorize_lifecycle()
            .ok()
            .map(|epoch| (epoch, self.vm_lifecycle_sender.clone()));
        let refusal = self.vm.authorize().err().map(|refusal| {
            (
                match refusal {
                    vm_lease::VmAccessRefusal::Revoked => vm_bridge::VmPortalOutcome::Revoked,
                    vm_lease::VmAccessRefusal::Unavailable(_) => {
                        vm_bridge::VmPortalOutcome::Unavailable
                    }
                },
                refusal.to_string(),
            )
        });
        // The person's own view keeps every word; a model's does not get the
        // host's directory layout for free.
        let ready_facts = self.vm.run().and_then(|run| run.ready_facts.as_ref());
        let accepted_bundle_available = !assessment.dirty
            && build_state.attestation.as_ref().is_some_and(|receipt| {
                receipt.head_oid == assessment.head_oid
                    && build_state
                        .protected_artifacts
                        .as_ref()
                        .is_some_and(|artifacts| accepted_proof_is_bootable(receipt, artifacts))
            });
        let diagnostic_bundle_available = !assessment.dirty
            && build_state.lab_bundle.as_ref().is_some_and(|(receipt, _)| {
                !receipt.accepted && receipt.head_oid == assessment.head_oid
            });
        // Bundles composed over the copied canonical runtime lack fault-instrumented twins, which
        // the fault profile requires.
        let diagnostic_fault_available = diagnostic_bundle_available
            && build_state
                .lab_bundle
                .as_ref()
                .is_some_and(|(_, artifacts)| {
                    vm_controller::artifacts_support_fault_profile(&artifacts.pinned_path())
                });
        let bootstrap_artifacts = (!assessment.dirty
            && std::env::var(NESTED_VM_BOOTSTRAP_REVISION_ENV).as_deref()
                == Ok(assessment.head_oid.as_str()))
        .then(|| std::env::var_os(NESTED_VM_BOOTSTRAP_ARTIFACTS_ENV))
        .flatten()
        .map(PathBuf::from);
        // Verify the directory still holds a coherent generation so vm_status does not advertise a
        // bundle vm_boot_current refuses.
        let bootstrap_bundle_available = bootstrap_artifacts
            .as_deref()
            .is_some_and(|artifacts| vm_controller::artifact_names(artifacts).is_ok());
        let bootstrap_fault_available = bootstrap_bundle_available
            && bootstrap_artifacts
                .as_deref()
                .is_some_and(vm_controller::artifacts_support_fault_profile);
        let available_bundle = if accepted_bundle_available {
            Some("accepted")
        } else if diagnostic_bundle_available || bootstrap_bundle_available {
            Some("diagnostic")
        } else {
            None
        };
        let mut available_profiles = Vec::new();
        if accepted_bundle_available || diagnostic_bundle_available || bootstrap_bundle_available {
            available_profiles.extend(["normal", "full", "vkms"]);
            if diagnostic_fault_available || bootstrap_fault_available {
                available_profiles.push("fault");
            }
            if !running_inside_nested_vm() {
                available_profiles.push("nested");
            }
        }
        let lifecycle_operation = self.vm.latest_lifecycle_operation().cloned();
        let lifecycle_operations = self.vm.lifecycle_operations().cloned().collect::<Vec<_>>();
        let status = serde_json::json!({
            "phase": self.vm.phase().wire(),
            "granted": self.vm.run().is_some(),
            "detail": self
                .vm
                .run()
                .and_then(|run| run.detail.as_deref())
                .map(vm_controller::without_host_paths),
            "revision_oid": self.vm.run().and_then(|run| run.revision_oid.clone()),
            "incarnation": self.vm.run().map(|run| run.incarnation),
            "accepted": self.vm.run().is_some_and(|run| run.accepted),
            "current_commit": assessment.head_oid,
            "worktree_open": self.host.session.workspace.has_worktree(),
            "baseline_runtime_revision": crate::gate::restore_vm_baseline(&self.host.session.workspace).ok().flatten().map(|(receipt, _)| receipt.runtime_head_oid),
            "current_runtime_revision": if accepted_bundle_available {
                build_state.attestation.as_ref().map(|receipt| receipt.runtime_head_oid.clone())
            } else if diagnostic_bundle_available {
                build_state.lab_bundle.as_ref().map(|(receipt, _)| receipt.head_oid.clone())
            } else if bootstrap_bundle_available { Some(assessment.head_oid.clone()) } else { None },
            "commit_required": assessment.dirty,
            "available_bundle": available_bundle,
            "available_profiles": available_profiles,
            "using_shared_capacity": self.vm.holds_resources(),
            "bundle": self.vm.run().and_then(|run| run.revision_oid.as_ref()).map(|_| {
                if self.vm.run().is_some_and(|run| run.accepted) { "accepted" } else { "diagnostic" }
            }),
            "profile": self.vm.run().map(|run| run.profile.clone()),
            "viewport": ready_facts.map(|facts| serde_json::json!({
                "width": facts.width,
                "height": facts.height,
            })),
            "outputs": ready_facts.map(|facts| facts.outputs.clone()),
            "devices": ready_facts.map(|facts| serde_json::json!({
                "touchscreen": facts.touchscreen,
                "touchpad": facts.touchpad,
                "guest_output_audio": facts.guest_output_audio,
                "absolute_pointer": true,
                "relative_pointer": facts.relative_pointer,
                "stylus": facts.stylus,
            })),
            "source_root": ready_facts.map(|facts| facts.source_root.clone()),
            "applications": ready_facts.map(|facts| facts.applications.clone()),
            "desktop": match self.vm.phase() {
                vm_lease::VmPhase::Ready => Some("ready"),
                vm_lease::VmPhase::Degraded => Some("failed"),
                _ => None,
            },
            "failure": self
                .vm
                .status_failure()
                .map(vm_controller::without_host_paths)
                .map(|failure| bounded_chat_control_text(&failure, 1024)),
            "lifecycle_operation": lifecycle_operation,
            "lifecycle_operations": lifecycle_operations,
            "how_to_get_one":
                "Only the person reading this chat can grant or take away its VM lab. While \
                 that grant remains, vm_boot_current, vm_pause, and vm_reprovision may manage \
                 disposable guests, and vm_wait can wait for the exact operation they return; \
                 none of them can create a grant or accept a build.",
        });
        self.host
            .session
            .build_broker
            .vm_gateway()
            .publish(authorized, lifecycle, refusal, status);
    }

    pub fn vm_status_wire(&self) -> Option<VmStatusWire> {
        let phase = self.vm.phase();
        if phase == vm_lease::VmPhase::Off && self.vm.failure().is_none() {
            // A chat with no VM and nothing to say about one writes nothing at
            // all, so a window of any age reads the ordinary snapshot.
            return None;
        }
        Some(VmStatusWire {
            phase: phase.wire().to_owned(),
            detail: self.vm.run().and_then(|run| run.detail.clone()),
            revision_oid: self.vm.run().and_then(|run| run.revision_oid.clone()),
            incarnation: self
                .vm
                .run()
                .and_then(|run| (run.incarnation > 0).then_some(run.incarnation)),
            accepted: self.vm.run().is_some_and(|run| run.accepted),
            profile: self.vm.run().map(|run| run.profile.clone()),
            grant_available: self.vm.grant_available(),
            release_available: self.vm.release_available(),
            failure: self
                .vm
                .status_failure()
                .map(vm_controller::without_host_paths)
                .map(|failure| bounded_chat_control_text(&failure, 512)),
            archived: self.vm.archived(),
        })
    }

    pub(in crate::host::runtime) fn answer_vm_control(
        &mut self,
        request: &ChatHostWireRequest,
        action: VmControlActionWire,
    ) -> ChatHostWireResponse {
        let identity = self.host.session.workspace.identity.clone();
        if action != VmControlActionWire::Release {
            if let Some(reason) = crate::coordination::quarantine_refusal(
                &self.host.session.ownership.store,
                &identity,
            ) {
                return chat_host_error_response(
                    Some(request.request_id.clone()),
                    &self.guardian_epoch,
                    self.revision,
                    reason,
                );
            }
        }
        // Archive eligibility is rechecked here against the durable marker,
        // not against whatever a window last drew: a chat archived in another
        // window between the press and this request must not be granted one.
        self.observe_vm_archive_state_now();
        if action == VmControlActionWire::Grant && self.vm.archived() {
            return chat_host_error_response(
                Some(request.request_id.clone()),
                &self.guardian_epoch,
                self.revision,
                format!("{}", vm_lease::VmGrantRefusal::Archived),
            );
        }
        let outcome = match action {
            VmControlActionWire::Grant => match self.grant_vm() {
                Ok(outcome) => outcome,
                Err(error) => {
                    // Missing bundles leave a durable idle grant instead of hitting this path; logs
                    // the exact grant-recording refusal to the host's own journal so it is
                    // diagnosable without exposing it to a provider.
                    let _ = diagnostic_line(format!(
                        "mutator_vm_decision chat={identity} action={} accepted=false reason={}\n",
                        action.wire(),
                        bounded_one_line(&format!("{error:#}"), 512, "no reason given")
                    ));
                    // The control the person pressed is where they will look
                    // for the answer, so the refusal is kept there rather than
                    // only handed back to whichever window asked.
                    self.vm
                        .note_refusal(bounded_chat_control_text(&format!("{error:#}"), 512));
                    self.revision = self.revision.wrapping_add(1).max(1);
                    self.publish_vm_authority();
                    return chat_host_error_response(
                        Some(request.request_id.clone()),
                        &self.guardian_epoch,
                        self.revision,
                        format!("{error:#}"),
                    );
                }
            },
            VmControlActionWire::Release => self.release_vm(),
        };
        let _ = diagnostic_line(format!(
            "mutator_vm_decision chat={identity} action={} accepted=true\n",
            action.wire()
        ));
        self.revision = self.revision.wrapping_add(1).max(1);
        self.publish_vm_authority();
        self.success(
            request,
            ChatHostWirePayload::Command {
                outcome,
                accepted: true,
            },
        )
    }

    pub fn observe_vm_archive_state_now(&mut self) {
        self.vm_archive_dirty = true;
        self.observe_vm_archive_state();
    }

    /// Grant a durable VM lab and opportunistically boot the current bundle.
    /// The person's press creates authority; individual guest incarnations
    /// beneath it can later be paused and booted by bounded tools.
    fn grant_vm(&mut self) -> Result<String> {
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let grant = self
            .vm
            .grant(nonce)
            .map_err(|refusal| anyhow::anyhow!("{refusal}"))?;
        let operation_id = uuid::Uuid::new_v4().simple().to_string();
        match self.start_vm_incarnation(
            vm_bridge::VmProfile::Normal,
            VmIncarnationLifecycle::Begin {
                operation_id,
                operation: vm_lease::VmLifecycleKind::Boot,
            },
            None,
        ) {
            Ok(authority) => {
                let _ = diagnostic_line(format!(
                    "mutator_vm_granted chat={} epoch={} incarnation={}\n",
                    self.host.session.workspace.identity, authority.epoch, authority.incarnation
                ));
                Ok(
                    "The VM lab was granted and its first guest is waiting for a shared slot."
                        .to_owned(),
                )
            }
            Err(error) => {
                // A missing or stale bundle is not a failed grant.
                // The person has already authorized the lab; an agent can
                // commit, run make vm-build, and boot without another press.
                let detail = bounded_chat_control_text(&format!("{error:#}"), 512);
                let _ = self.vm.note_idle_detail(
                    grant.epoch,
                    format!("The VM lab is granted and idle. {detail}"),
                );
                let _ = diagnostic_line(format!(
                    "mutator_vm_granted_idle chat={} epoch={} reason={}\n",
                    self.host.session.workspace.identity,
                    grant.epoch,
                    bounded_one_line(&detail, 512, "no bootable bundle")
                ));
                Ok("The VM lab was granted. It is idle until this chat has an exact VM bundle; run `make vm-build`, then use vm_boot_current under the same human grant.".to_owned())
            }
        }
    }

    /// Tears down the chat's VM in any phase: cancelling an unstarted request and revoking a
    /// running VM share one user action, and the lease records which occurred.
    fn release_vm(&mut self) -> String {
        let slot_held = self.vm.holds_resources();
        let reason = if matches!(
            self.vm.phase(),
            vm_lease::VmPhase::Ready | vm_lease::VmPhase::Degraded
        ) {
            vm_lease::VmRelease::Revoked
        } else {
            vm_lease::VmRelease::Cancelled
        };
        let Some(authority) = self.vm.release(reason) else {
            return "This chat has no VM to take away.".to_owned();
        };
        let _ = diagnostic_line(format!(
            "mutator_vm_revoked chat={} epoch={} reason={}\n",
            self.host.session.workspace.identity,
            authority.epoch,
            reason.wire()
        ));
        // Authority is already gone; this only begins the shutdown whose end
        // is what frees the slot.
        self.stop_vm_worker();
        self.vm_boot_after_stop = None;
        if self.vm_worker.is_none() {
            let _ = self.vm.note_stopped(authority);
            self.vm_artifact_guard = None;
        }
        reason.outcome(slot_held).to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests_prelude::*;
    use seeddesk_core::lock_diagnostics::{HeldFlock, LockMode};
    use std::os::unix::fs::OpenOptionsExt;

    #[test]
    fn vm_process_lease_errors_and_refusals_settle_the_boot_receipt() {
        for refused in [false, true] {
            let (_temporary, host, chat) = test_hosted_single_chat(903);
            let store = host.session.ownership.store.clone();
            let fence = store.process_lock_path(&host.session.workspace.identity);
            let epoch = "11111111-2222-4333-8444-555555555555";
            let nonce = "0123456789abcdef0123456789abcdef";
            let mut runtime =
                test_chat_host_runtime(host, chat, epoch, nonce, "i-903-09abcdef.sock");
            let _exclusion = if refused {
                let file = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create(true)
                    .truncate(false)
                    .mode(0o600)
                    .open(&fence)
                    .unwrap();
                Some(
                    HeldFlock::acquire(
                        file,
                        LockMode::Exclusive,
                        false,
                        seeddesk_core::lock_diagnostics::CrossProcessLockPurpose::ChatProcessExclusion,
                    )
                    .unwrap()
                    .unwrap(),
                )
            } else {
                std::fs::create_dir(&fence).unwrap();
                None
            };
            let grant = runtime.vm.grant(nonce.to_owned()).unwrap();
            let error = runtime
                .start_vm_bundle(
                    grant.epoch,
                    vm_bridge::VmProfile::Normal,
                    VmIncarnationLifecycle::Begin {
                        operation_id: "93939393232345458787939393939393".to_owned(),
                        operation: vm_lease::VmLifecycleKind::Boot,
                    },
                    SelectedVmBundle {
                        revision_oid: "a".repeat(40),
                        accepted: false,
                        artifacts: runtime.vm_state_directory.clone(),
                        guard: None,
                    },
                )
                .unwrap_err();
            let message = format!("{error:#}");
            assert!(
                message.contains(if refused {
                    "files are being retired"
                } else {
                    "open chat process fence"
                }),
                "{message}"
            );
            assert!(runtime.vm_worker.is_none());
            assert_eq!(runtime.vm.phase(), vm_lease::VmPhase::Idle);
            assert_eq!(runtime.vm.authorize_lifecycle(), Ok(grant.epoch));
            let receipt = runtime.vm.latest_lifecycle_operation().unwrap();
            assert_eq!(
                receipt.final_outcome,
                Some(vm_lease::VmLifecycleOutcome::Failed)
            );
            assert!(receipt.finished());
        }
    }
}

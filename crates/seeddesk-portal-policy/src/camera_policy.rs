//! Camera authority belongs to the generation. Helpers hold transport, and
//! every descriptor crosses a fresh decision against this revisioned state.
use seeddesk_core::{camera_portal::*, desktop_protocol::DesktopApplicationInstance};
use seeddesk_portal_contract::camera_progress::{record_progress, Progress};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
pub mod persistence;
use persistence::{PendingWrite, RunPermission};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraOwner {
    pub instance: DesktopApplicationInstance,
    pub bus_pid: u32,
    pub bus_start: u64,
    pub caller_pid: u32,
    pub caller_start: u64,
    pub sender: String,
}
impl CameraOwner {
    /// Check descriptive identity bounds; authentication remains the caller's responsibility.
    pub fn valid(&self) -> bool {
        valid_camera_sender(&self.sender)
            && self.bus_pid != 0
            && self.bus_start != 0
            && self.caller_pid != 0
            && self.caller_start != 0
            && match self.instance {
                DesktopApplicationInstance::Launch { serial } => serial != 0,
                DesktopApplicationInstance::Process { pid, start_ticks } => {
                    pid != 0 && start_ticks != 0
                }
            }
    }
}
/// Construct only from the broker-verified principal, never unverified request or D-Bus metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraVerifiedPrincipal {
    pub id: String,
    pub label: String,
}
impl CameraVerifiedPrincipal {
    fn valid(&self) -> bool {
        valid_camera_id(&self.id) && valid_camera_text(&self.label)
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    request: u64,
    handle: String,
    owner: CameraOwner,
    principal: Option<CameraVerifiedPrincipal>,
    display: String,
    revision: u64,
    #[serde(default)]
    await_backend: bool,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    id: u64,
    registration: u64,
    owner: CameraOwner,
    principal: Option<CameraVerifiedPrincipal>,
    display: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Opening {
    registration: u64,
    ticket: CameraOpenTicket,
    owner: CameraOwner,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Remote {
    registration: u64,
    ticket: CameraOpenTicket,
    owner: CameraOwner,
    lease: Option<u64>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CameraAdoption {
    registration: u64,
    owner: CameraOwner,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraSettingsOwner {
    instance: DesktopApplicationInstance,
    pid: u32,
    start: u64,
}
impl CameraSettingsOwner {
    /// Descriptive process facts; the caller authenticates them before policy admission.
    pub fn new(instance: DesktopApplicationInstance, pid: u32, start: u64) -> Self {
        Self {
            instance,
            pid,
            start,
        }
    }

    fn valid(&self) -> bool {
        self.pid != 0
            && self.start != 0
            && match self.instance {
                DesktopApplicationInstance::Launch { serial } => serial != 0,
                DesktopApplicationInstance::Process { pid, start_ticks } => {
                    pid != 0 && start_ticks != 0
                }
            }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsPending {
    request: u64,
    owner: CameraSettingsOwner,
    target: CameraVerifiedPrincipal,
    permission: CameraPermission,
    previous: CameraPermission,
    revision: u64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CameraEffect {
    Save {
        tag: seeddesk_core::desktop_protocol::PersistentWriteId,
    },
    SettingsReply {
        request: u64,
        reply: CameraSettingsReply,
    },
    Reply {
        request: u64,
        reply: CameraReply,
    },
    /// Consume the one socket offered on this exact authenticated request.
    Adopt {
        request: u64,
        instance: DesktopApplicationInstance,
    },
    /// End the retained registration, which also shuts the broker's socket.
    EndRegistration {
        request: u64,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CameraAuthority {
    #[serde(default)]
    write: Option<PendingWrite>,
    #[serde(default)]
    run_permissions: Vec<RunPermission>,
    #[serde(default)]
    persistence: CameraPersistenceStatus,
    version: u32,
    revision: u64,
    next_id: u64,
    backend: CameraBackendStatus,
    #[serde(default)]
    backend_known: bool,
    backend_epoch: u64,
    active: bool,
    pending: Vec<Pending>,
    #[serde(default)]
    settings_pending: Vec<SettingsPending>,
    grants: Vec<Grant>,
    openings: Vec<Opening>,
    remotes: Vec<Remote>,
    #[serde(default)]
    adoptions: Vec<CameraAdoption>,
}
impl Default for CameraAuthority {
    fn default() -> Self {
        Self {
            write: None,
            run_permissions: vec![],
            persistence: Default::default(),
            version: CAMERA_WIRE_VERSION,
            revision: 1,
            next_id: 1,
            backend: CameraBackendStatus::Unavailable,
            backend_known: false,
            backend_epoch: 1,
            active: true,
            pending: vec![],
            settings_pending: vec![],
            grants: vec![],
            openings: vec![],
            remotes: vec![],
            adoptions: vec![],
        }
    }
}
impl CameraAuthority {
    fn remote_slots(&self, owner: Option<&CameraOwner>) -> usize {
        self.remotes
            .iter()
            .filter(|remote| owner.is_none_or(|owner| &remote.owner == owner))
            .count()
            + self
                .openings
                .iter()
                .filter(|opening| owner.is_none_or(|owner| &opening.owner == owner))
                .count()
            + self
                .adoptions
                .iter()
                .filter(|adoption| {
                    owner.is_none_or(|owner| &adoption.owner == owner)
                        && !self
                            .remotes
                            .iter()
                            .any(|remote| remote.registration == adoption.registration)
                })
                .count()
    }
    fn id(&mut self) -> Result<u64, CameraError> {
        let id = self.next_id;
        self.next_id = id.checked_add(1).ok_or(CameraError::LimitReached)?;
        Ok(id)
    }
    fn bump(&mut self) -> Vec<CameraEffect> {
        self.revision = self.revision.saturating_add(1);
        let mut effects = self
            .openings
            .drain(..)
            .map(|o| CameraEffect::EndRegistration {
                request: o.registration,
            })
            .collect::<Vec<_>>();
        effects.extend(
            self.settings_pending
                .drain(..)
                .map(|p| CameraEffect::SettingsReply {
                    request: p.request,
                    reply: CameraSettingsReply {
                        version: CAMERA_WIRE_VERSION,
                        result: CameraSettingsResult::Refused {
                            reason: CameraError::Stale,
                        },
                    },
                }),
        );
        effects
    }
    fn available(&self) -> Result<(), CameraError> {
        if !self.active || self.revision == u64::MAX {
            return Err(CameraError::NotAllowed);
        }
        match self.backend {
            CameraBackendStatus::Unavailable => Err(CameraError::BackendUnavailable),
            CameraBackendStatus::NewLoginNeeded => Err(CameraError::NewLoginNeeded),
            CameraBackendStatus::NoCamera => Err(CameraError::NoCamera),
            CameraBackendStatus::Ready => Ok(()),
        }
    }
    /// Whether the observed backend has a camera to offer. Unknown until the
    /// first observation arrives, which never counts as present.
    pub fn camera_present(&self) -> bool {
        self.backend_known && self.backend == CameraBackendStatus::Ready
    }
    pub fn has_work(&self) -> bool {
        !self.settings_pending.is_empty()
            || !self.pending.is_empty()
            || !self.grants.is_empty()
            || !self.openings.is_empty()
            || !self.remotes.is_empty()
    }
    pub fn snapshot(&self, prefs: &CameraPreferences) -> CameraSnapshot {
        CameraSnapshot {
            persistence: self.persistence.clone(),
            revision: self.revision,
            backend: self.backend,
            present: self.backend == CameraBackendStatus::Ready,
            entries: self.effective_preferences(prefs).entries,
            grants: self
                .grants
                .iter()
                .map(|g| CameraGrantView {
                    caller: Some(CameraCallerIdentity {
                        pid: g.owner.caller_pid,
                        start_ticks: g.owner.caller_start,
                    }),
                    id: g.id,
                    principal: g.principal.as_ref().map(|p| p.id.clone()),
                    label: g.display.clone(),
                    remote_count: self
                        .remotes
                        .iter()
                        .filter(|r| r.ticket.grant == g.id)
                        .count() as u32,
                })
                .collect(),
        }
    }
    pub fn consent_views(&self) -> Vec<CameraConsentView> {
        let mut views = self
            .settings_pending
            .iter()
            .map(|p| CameraConsentView {
                purpose: CameraConsentPurpose::SettingsChange {
                    principal: p.target.id.clone(),
                    label: p.target.label.clone(),
                    permission: p.permission,
                },
                request: p.request,
                caller_display: "Settings".into(),
                principal: Some("registered:settings".into()),
                choices: vec![
                    CameraConsentChoice::ConfirmChange,
                    CameraConsentChoice::CancelChange,
                ],
                revision: p.revision,
            })
            .collect::<Vec<_>>();
        views.extend(
            self.pending
                .iter()
                .filter(|p| !p.await_backend)
                .map(|p| {
                    let mut choices =
                        vec![CameraConsentChoice::AllowForRun, CameraConsentChoice::Deny];
                    if p.principal.is_some() && self.write.is_none()
                        && !matches!(&self.persistence,CameraPersistenceStatus::Failed{principal,..} if p.principal.as_ref().is_none_or(|target|target.id!=*principal)) {
                        choices.extend([
                            CameraConsentChoice::RememberAllow,
                            CameraConsentChoice::RememberBlock,
                        ]);
                    }
                    CameraConsentView {
                        purpose: CameraConsentPurpose::Access,
                        request: p.request,
                        caller_display: p.display.clone(),
                        principal: p.principal.as_ref().map(|v| v.id.clone()),
                        choices,
                        revision: p.revision,
                    }
                })
                .collect::<Vec<_>>(),
        );
        views.sort_by_key(|view| view.request);
        views
    }
    fn grant(
        &mut self,
        registration: u64,
        owner: CameraOwner,
        principal: Option<CameraVerifiedPrincipal>,
        display: String,
    ) -> Result<u64, CameraError> {
        if let Some(g) = self.grants.iter().find(|g| g.owner == owner) {
            return Ok(g.id);
        }
        if self.grants.len() >= MAX_CAMERA_GRANTS {
            return Err(CameraError::LimitReached);
        }
        let id = self.id()?;
        self.grants.push(Grant {
            id,
            registration,
            owner,
            principal,
            display,
        });
        Ok(id)
    }
    pub fn access(
        &mut self,
        prefs: &CameraPreferences,
        request: u64,
        handle: String,
        owner: CameraOwner,
        principal: Option<CameraVerifiedPrincipal>,
        display: String,
    ) -> Result<Option<u64>, CameraError> {
        if request == 0
            || !owner.valid()
            || !valid_camera_handle(&owner.sender, &handle)
            || !valid_camera_text(&display)
            || principal.as_ref().is_some_and(|p| !p.valid())
        {
            return Err(CameraError::InvalidArgument);
        }
        if self.write_fences_principal(principal.as_ref().map(|principal| principal.id.as_str()))
            || self.write_fences_owner(&owner)
        {
            return Err(CameraError::LimitReached);
        }
        if self.pending.iter().any(|p| {
            p.request == request
                || p.owner.instance == owner.instance
                    && p.owner.bus_pid == owner.bus_pid
                    && p.handle == handle
        }) {
            return Err(CameraError::InvalidArgument);
        }
        if !self.backend_known {
            if !self.active {
                return Err(CameraError::NotAllowed);
            }
            if self.pending.len() + self.settings_pending.len() + usize::from(self.write.is_some())
                >= MAX_CAMERA_REQUESTS
            {
                return Err(CameraError::LimitReached);
            }
            self.pending.push(Pending {
                request,
                handle,
                owner,
                principal,
                display,
                revision: self.revision,
                await_backend: true,
            });
            record_progress(Progress::AwaitingBackend);
            return Ok(None);
        }
        self.available()?;
        if self.permission(prefs, principal.as_ref().map(|p| p.id.as_str()))
            == CameraPermission::Block
        {
            return Err(CameraError::Denied);
        }
        if self.grants.iter().any(|g| g.owner == owner)
            || self.permission(prefs, principal.as_ref().map(|p| p.id.as_str()))
                == CameraPermission::Allow
        {
            return self.grant(request, owner, principal, display).map(Some);
        }
        if self.pending.len() + self.settings_pending.len() + usize::from(self.write.is_some())
            >= MAX_CAMERA_REQUESTS
        {
            return Err(CameraError::LimitReached);
        }
        self.pending.push(Pending {
            request,
            handle,
            owner,
            principal,
            display,
            revision: self.revision,
            await_backend: false,
        });
        record_progress(Progress::AwaitingConsent);
        Ok(None)
    }
    pub fn decide(
        &mut self,
        prefs: &mut CameraPreferences,
        view: &CameraConsentView,
        choice: CameraConsentChoice,
        local: bool,
    ) -> Result<Vec<CameraEffect>, CameraError> {
        if !local || !self.active {
            return Err(CameraError::NotAllowed);
        }
        if matches!(view.purpose, CameraConsentPurpose::SettingsChange { .. }) {
            return self.decide_settings(prefs, view, choice);
        }
        if !matches!(
            choice,
            CameraConsentChoice::AllowForRun
                | CameraConsentChoice::RememberAllow
                | CameraConsentChoice::Deny
                | CameraConsentChoice::RememberBlock
        ) {
            return Err(CameraError::InvalidArgument);
        }
        let index = self
            .pending
            .iter()
            .position(|p| {
                p.request == view.request
                    && !p.await_backend
                    && p.revision == view.revision
                    && p.display == view.caller_display
                    && p.principal.as_ref().map(|v| &v.id) == view.principal.as_ref()
            })
            .ok_or(CameraError::Stale)?;
        let p = self.pending[index].clone();
        let remembering = matches!(
            choice,
            CameraConsentChoice::RememberAllow | CameraConsentChoice::RememberBlock
        );
        if remembering && p.principal.is_none() {
            return Err(CameraError::NotAllowed);
        }
        if remembering && self.write.is_some() {
            return Err(CameraError::LimitReached);
        }
        if remembering && self.revision == u64::MAX {
            return Err(CameraError::LimitReached);
        }
        let allowing = matches!(
            choice,
            CameraConsentChoice::AllowForRun | CameraConsentChoice::RememberAllow
        );
        if allowing {
            self.available()?;
            if self.grants.len() >= MAX_CAMERA_GRANTS
                && !self.grants.iter().any(|g| g.owner == p.owner)
            {
                return Err(CameraError::LimitReached);
            }
        }
        if remembering {
            let principal = p
                .principal
                .as_ref()
                .expect("remembering requires authenticated principal");
            if prefs.entries.len() >= MAX_CAMERA_PREFERENCES
                && !prefs.entries.iter().any(|e| e.principal == principal.id)
            {
                return Err(CameraError::LimitReached);
            }
        }
        if remembering {
            let principal = p.principal.as_ref().expect("verified principal");
            let mut trial = prefs.clone();
            trial.entries.retain(|e| e.principal != principal.id);
            trial.entries.push(CameraPermissionEntry {
                principal: principal.id.clone(),
                label: principal.label.clone(),
                permission: if allowing {
                    CameraPermission::Allow
                } else {
                    CameraPermission::Block
                },
            });
            if !self
                .effective_without(&trial, Some(&principal.id))
                .validate()
            {
                return Err(CameraError::LimitReached);
            }
        }
        if allowing
            && self.next_id == u64::MAX
            && (remembering || !self.grants.iter().any(|g| g.owner == p.owner))
        {
            return Err(CameraError::LimitReached);
        }
        self.pending.remove(index);
        let mut effects = vec![];
        if remembering {
            let principal = p.principal.as_ref().expect("verified principal");
            effects.extend(self.set_permission(
                prefs,
                principal,
                if allowing {
                    CameraPermission::Allow
                } else {
                    CameraPermission::Block
                },
            )?);
        }
        let reply = if allowing {
            CameraReply::Allowed {
                grant: self.grant(p.request, p.owner, p.principal, p.display)?,
            }
        } else {
            CameraReply::Refused {
                reason: CameraError::Denied,
            }
        };
        effects.push(CameraEffect::Reply {
            request: p.request,
            reply,
        });
        Ok(effects)
    }
    pub fn cancel(&mut self, owner: &CameraOwner, handle: &str) -> Vec<CameraEffect> {
        let mut effects = vec![];
        self.pending.retain(|p| {
            let keep = &p.owner != owner || p.handle != handle;
            if !keep {
                effects.push(CameraEffect::Reply {
                    request: p.request,
                    reply: CameraReply::Cancelled,
                })
            }
            keep
        });
        effects
    }
    pub fn withdraw_request(&mut self, request: u64) -> Vec<CameraEffect> {
        self.cancel_write(request);
        // Broker withdrawal proves this registration has retired, including
        // its descriptor and any lease. A later queued outcome is inert.
        self.adoptions
            .retain(|adoption| adoption.registration != request);
        self.pending.retain(|p| p.request != request);
        self.settings_pending.retain(|p| p.request != request);
        self.openings.retain(|o| o.registration != request);
        self.remotes.retain(|r| r.registration != request);
        let ids = self
            .grants
            .iter()
            .filter(|g| g.registration == request)
            .map(|g| g.id)
            .collect();
        self.revoke_grants(&ids)
            .into_iter()
            .filter(|e| !matches!(e,CameraEffect::EndRegistration{request:id} if *id==request))
            .collect()
    }
    pub fn owner_lost(&mut self, owner: &CameraOwner) -> Vec<CameraEffect> {
        self.remove_matching(|o| o == owner)
    }
    pub fn instance_lost(&mut self, instance: DesktopApplicationInstance) -> Vec<CameraEffect> {
        let mut effects = self.remove_matching(|o| o.instance == instance);
        effects.extend(self.cancel_instance_write(instance));
        self.settings_pending.retain(|p| {
            let keep = p.owner.instance != instance;
            if !keep {
                effects.push(CameraEffect::SettingsReply {
                    request: p.request,
                    reply: CameraSettingsReply {
                        version: CAMERA_WIRE_VERSION,
                        result: CameraSettingsResult::Refused {
                            reason: CameraError::Cancelled,
                        },
                    },
                })
            }
            keep
        });
        effects
    }
    fn remove_matching(&mut self, matched: impl Fn(&CameraOwner) -> bool) -> Vec<CameraEffect> {
        let mut effects = self.cancel_matched_write(&matched);
        let ids = self
            .grants
            .iter()
            .filter(|g| matched(&g.owner))
            .map(|g| g.id)
            .collect::<BTreeSet<_>>();
        effects.extend(self.revoke_grants(&ids));
        self.pending.retain(|p| {
            let keep = !matched(&p.owner);
            if !keep {
                effects.push(CameraEffect::Reply {
                    request: p.request,
                    reply: CameraReply::Cancelled,
                })
            }
            keep
        });
        effects
    }
    fn revoke_grants(&mut self, ids: &BTreeSet<u64>) -> Vec<CameraEffect> {
        if ids.is_empty() {
            return vec![];
        }
        self.cancel_revoked_write(ids);
        let mut effects = self.bump();
        effects.extend(
            self.grants
                .iter()
                .filter(|g| ids.contains(&g.id))
                .map(|g| CameraEffect::EndRegistration {
                    request: g.registration,
                })
                .collect::<Vec<_>>(),
        );
        self.grants.retain(|g| !ids.contains(&g.id));
        self.remotes.retain(|r| {
            let keep = !ids.contains(&r.ticket.grant);
            if !keep {
                effects.push(CameraEffect::EndRegistration {
                    request: r.registration,
                })
            }
            keep
        });
        effects
    }
    pub fn stop(&mut self, grant: u64) -> Result<Vec<CameraEffect>, CameraError> {
        if !self.grants.iter().any(|g| g.id == grant) {
            return Err(CameraError::Stale);
        }
        Ok(self.revoke_grants(&BTreeSet::from([grant])))
    }
    pub fn set_active(&mut self, active: bool) -> Vec<CameraEffect> {
        if self.active == active {
            return vec![];
        };
        self.active = active;
        let mut effects = self
            .settings_pending
            .drain(..)
            .map(|p| CameraEffect::SettingsReply {
                request: p.request,
                reply: CameraSettingsReply {
                    version: CAMERA_WIRE_VERSION,
                    result: CameraSettingsResult::Refused {
                        reason: CameraError::Cancelled,
                    },
                },
            })
            .collect::<Vec<_>>();
        effects.extend(self.bump());
        if active {
            return effects;
        }
        effects.extend(self.revoke_grants(&self.grants.iter().map(|g| g.id).collect()));
        effects.extend(self.pending.drain(..).map(|p| CameraEffect::Reply {
            request: p.request,
            reply: CameraReply::Cancelled,
        }));
        effects
    }
    /// Status is observed by the generation's native worker, not supplied by a
    /// public application. A new backend incarnation invalidates old sockets.
    pub fn set_backend(&mut self, status: CameraBackendStatus, epoch: u64) -> Vec<CameraEffect> {
        if epoch == 0 {
            return vec![];
        }
        let epoch_changed = epoch != self.backend_epoch;
        if self.backend_known && !epoch_changed && status == self.backend {
            return vec![];
        }
        self.backend_known = true;
        self.backend = status;
        self.backend_epoch = epoch;
        record_progress(Progress::backend(status));
        let mut effects = self.bump();
        if epoch_changed
            || matches!(
                status,
                CameraBackendStatus::Unavailable | CameraBackendStatus::NewLoginNeeded
            )
        {
            effects.extend(
                self.remotes
                    .drain(..)
                    .map(|r| CameraEffect::EndRegistration {
                        request: r.registration,
                    })
                    .collect::<Vec<_>>(),
            );
        }
        effects
    }
    pub fn resolve_discovery(&mut self, prefs: &CameraPreferences) -> Vec<CameraEffect> {
        if !self.backend_known {
            return vec![];
        }
        let mut waiting = vec![];
        self.pending.retain(|p| {
            if p.await_backend {
                waiting.push(p.clone());
                false
            } else {
                true
            }
        });
        waiting
            .into_iter()
            .filter_map(|pending| {
                let reply = match self.access(
                    prefs,
                    pending.request,
                    pending.handle,
                    pending.owner,
                    pending.principal,
                    pending.display,
                ) {
                    Ok(Some(grant)) => CameraReply::Allowed { grant },
                    Ok(None) => return None,
                    Err(reason) => CameraReply::Refused { reason },
                };
                Some(CameraEffect::Reply {
                    request: pending.request,
                    reply,
                })
            })
            .collect()
    }
    pub fn principal_matches(
        &self,
        owner: &CameraOwner,
        current: Option<&CameraVerifiedPrincipal>,
    ) -> bool {
        self.grants
            .iter()
            .find(|g| &g.owner == owner)
            .is_none_or(|g| match g.principal.as_ref() {
                Some(original) => current.is_some_and(|now| now.id == original.id),
                None => current.is_none(),
            })
    }
    pub fn authorize_open(
        &mut self,
        registration: u64,
        prefs: &CameraPreferences,
        owner: &CameraOwner,
    ) -> Result<CameraOpenTicket, CameraError> {
        self.available()?;
        if self.write_fences_owner(owner) {
            return Err(CameraError::LimitReached);
        }
        if registration == 0 {
            return Err(CameraError::InvalidArgument);
        }
        let grant = self
            .grants
            .iter()
            .find(|g| &g.owner == owner)
            .ok_or(CameraError::NotAllowed)?;
        if self.permission(prefs, grant.principal.as_ref().map(|p| p.id.as_str()))
            == CameraPermission::Block
        {
            return Err(CameraError::Denied);
        }
        if self.remote_slots(None) >= MAX_CAMERA_REMOTES
            || self.remote_slots(Some(owner)) >= MAX_CAMERA_OWNER_REMOTES
        {
            return Err(CameraError::LimitReached);
        }
        let grant = grant.id;
        let ticket = CameraOpenTicket {
            id: self.id()?,
            grant,
            revision: self.revision,
            backend_epoch: self.backend_epoch,
        };
        self.openings.push(Opening {
            registration,
            ticket,
            owner: owner.clone(),
        });
        Ok(ticket)
    }
    pub fn abort_open(
        &mut self,
        owner: &CameraOwner,
        ticket: CameraOpenTicket,
    ) -> Vec<CameraEffect> {
        let Some(index) = self
            .openings
            .iter()
            .position(|o| &o.owner == owner && o.ticket == ticket)
        else {
            return vec![];
        };
        vec![CameraEffect::EndRegistration {
            request: self.openings.remove(index).registration,
        }]
    }
    pub fn bus_owner_lost(
        &mut self,
        bus_pid: u32,
        bus_start: u64,
        sender: &str,
    ) -> Vec<CameraEffect> {
        self.remove_matching(|o| {
            o.bus_pid == bus_pid && o.bus_start == bus_start && o.sender == sender
        })
    }
    pub fn registration_is_live(&self, request: u64) -> bool {
        self.write_is_live(request)
            || self.settings_pending.iter().any(|p| p.request == request)
            || self.remotes.iter().any(|r| r.registration == request)
            || self.grants.iter().any(|g| g.registration == request)
            || self.openings.iter().any(|o| o.registration == request)
    }
    pub fn lease_revoked(&mut self, id: u64) {
        self.remotes.retain(|r| r.lease != Some(id));
    }
    pub fn commit_remote(
        &mut self,
        prefs: &CameraPreferences,
        owner: &CameraOwner,
        ticket: CameraOpenTicket,
        registration: u64,
    ) -> Result<Vec<CameraEffect>, CameraError> {
        self.available()?;
        if self.write_fences_owner(owner) {
            return Err(CameraError::LimitReached);
        }
        let index = self
            .openings
            .iter()
            .position(|o| o.ticket == ticket && &o.owner == owner)
            .ok_or(CameraError::Stale)?;
        if registration == 0
            || self.remotes.iter().any(|r| r.registration == registration)
            || self
                .adoptions
                .iter()
                .any(|adoption| adoption.registration == registration)
            || ticket.revision != self.revision
            || ticket.backend_epoch != self.backend_epoch
        {
            return Err(CameraError::Stale);
        }
        let grant = self
            .grants
            .iter()
            .find(|g| g.id == ticket.grant && &g.owner == owner)
            .ok_or(CameraError::NotAllowed)?;
        if self.permission(prefs, grant.principal.as_ref().map(|p| p.id.as_str()))
            == CameraPermission::Block
        {
            return Err(CameraError::Denied);
        }
        let authorization = self.openings.remove(index).registration;
        self.adoptions.push(CameraAdoption {
            registration,
            owner: owner.clone(),
        });
        self.remotes.push(Remote {
            registration,
            ticket,
            owner: owner.clone(),
            lease: None,
        });
        Ok(vec![
            CameraEffect::EndRegistration {
                request: authorization,
            },
            CameraEffect::Adopt {
                request: registration,
                instance: owner.instance,
            },
        ])
    }
    pub fn adopted(
        &mut self,
        registration: u64,
        instance: DesktopApplicationInstance,
        lease: Option<u64>,
    ) -> Vec<CameraEffect> {
        let custody = self.adoptions.iter().position(|adoption| {
            adoption.registration == registration && adoption.owner.instance == instance
        });
        let remote = self.remotes.iter().position(|remote| {
            remote.registration == registration && remote.owner.instance == instance
        });
        if let Some(index) = custody {
            self.adoptions.remove(index);
        }
        let Some(index) = remote else {
            return if custody.is_some() {
                vec![CameraEffect::EndRegistration {
                    request: registration,
                }]
            } else {
                vec![]
            };
        };
        // Retained remote covers legacy migrations without adoption records; duplicate outcomes are
        // no-ops.
        if self.remotes[index].lease.is_some() {
            return vec![];
        }

        if let Some(id) = lease.filter(|id| *id != 0) {
            self.remotes[index].lease = Some(id);
            vec![CameraEffect::Reply {
                request: registration,
                reply: CameraReply::RemoteReady,
            }]
        } else {
            self.remotes.remove(index);
            vec![CameraEffect::Reply {
                request: registration,
                reply: CameraReply::Refused {
                    reason: CameraError::BackendUnavailable,
                },
            }]
        }
    }
    fn set_permission(
        &mut self,
        prefs: &mut CameraPreferences,
        principal: &CameraVerifiedPrincipal,
        permission: CameraPermission,
    ) -> Result<Vec<CameraEffect>, CameraError> {
        if !principal.valid() {
            return Err(CameraError::InvalidArgument);
        }
        if self.revision == u64::MAX {
            return Err(CameraError::LimitReached);
        }
        if self.run_permissions.len() >= MAX_CAMERA_PREFERENCES
            && !self
                .run_permissions
                .iter()
                .any(|rule| rule.target.id == principal.id)
        {
            return Err(CameraError::LimitReached);
        }
        if permission != CameraPermission::Ask
            && prefs.entries.len() >= MAX_CAMERA_PREFERENCES
            && !prefs.entries.iter().any(|e| e.principal == principal.id)
        {
            return Err(CameraError::LimitReached);
        }
        let mut proposed = prefs.clone();
        proposed.entries.retain(|e| e.principal != principal.id);
        if permission != CameraPermission::Ask {
            proposed.entries.push(CameraPermissionEntry {
                principal: principal.id.clone(),
                label: principal.label.clone(),
                permission,
            });
        }
        if !self
            .effective_without(&proposed, Some(&principal.id))
            .validate()
        {
            return Err(CameraError::LimitReached);
        }
        self.run_permissions
            .retain(|rule| rule.target.id != principal.id);
        prefs.entries.retain(|e| e.principal != principal.id);
        if permission != CameraPermission::Ask {
            prefs.entries.push(CameraPermissionEntry {
                principal: principal.id.clone(),
                label: principal.label.clone(),
                permission,
            });
            prefs.entries.sort_by(|a, b| a.principal.cmp(&b.principal));
        }
        let mut effects = self.bump();
        let ids = self
            .grants
            .iter()
            .filter(|g| g.principal.as_ref().is_some_and(|p| p.id == principal.id))
            .map(|g| g.id)
            .collect();
        effects.extend(self.revoke_grants(&ids));
        self.pending.retain(|p| {
            let keep = !p.principal.as_ref().is_some_and(|v| v.id == principal.id);
            if !keep {
                effects.push(CameraEffect::Reply {
                    request: p.request,
                    reply: CameraReply::Refused {
                        reason: CameraError::Stale,
                    },
                })
            }
            keep
        });
        Ok(effects)
    }
    pub fn settings(
        &mut self,
        prefs: &mut CameraPreferences,
        request: &CameraSettingsRequest,
        registration: u64,
        owner: Option<CameraSettingsOwner>,
        is_settings: bool,
        descriptor: bool,
    ) -> (CameraSettingsReply, Vec<CameraEffect>) {
        let work = (|| -> Result<(CameraSettingsResult, Vec<CameraEffect>), CameraError> {
            if !is_settings || descriptor {
                return Err(CameraError::NotAllowed);
            }
            if !request.validate() {
                return Err(CameraError::InvalidArgument);
            }
            match &request.command {
                CameraSettingsCommand::Snapshot => Ok((
                    CameraSettingsResult::Snapshot {
                        snapshot: self.snapshot(prefs),
                    },
                    vec![],
                )),
                CameraSettingsCommand::Stop { grant } => {
                    let effects = self.stop(*grant)?;
                    Ok((
                        CameraSettingsResult::Changed {
                            snapshot: self.snapshot(prefs),
                        },
                        effects,
                    ))
                }
                CameraSettingsCommand::SetPermission { principal, .. }
                | CameraSettingsCommand::Forget { principal } => {
                    if !self.active {
                        return Err(CameraError::NotAllowed);
                    }
                    if self.write.is_some() {
                        return Err(CameraError::LimitReached);
                    }
                    if matches!(&self.persistence,CameraPersistenceStatus::Failed{principal:failed,..} if failed!=principal)
                    {
                        return Err(CameraError::LimitReached);
                    }
                    let owner = owner.filter(|o| o.valid()).ok_or(CameraError::NotAllowed)?;
                    if registration == 0
                        || self
                            .settings_pending
                            .iter()
                            .any(|p| p.request == registration || p.owner == owner)
                    {
                        return Err(CameraError::InvalidArgument);
                    }
                    if self.settings_pending.len()
                        + self.pending.len()
                        + usize::from(self.write.is_some())
                        >= MAX_CAMERA_REQUESTS
                    {
                        return Err(CameraError::LimitReached);
                    }
                    let target = prefs
                        .entries
                        .iter()
                        .find(|p| &p.principal == principal)
                        .map(|p| CameraVerifiedPrincipal {
                            id: p.principal.clone(),
                            label: p.label.clone(),
                        })
                        .or_else(|| {
                            self.grants
                                .iter()
                                .filter_map(|g| g.principal.as_ref())
                                .chain(self.pending.iter().filter_map(|p| p.principal.as_ref()))
                                .chain(self.run_permissions.iter().map(|rule| &rule.target))
                                .find(|p| &p.id == principal)
                                .cloned()
                        })
                        .ok_or(CameraError::NotAllowed)?;
                    let permission = match request.command {
                        CameraSettingsCommand::SetPermission { permission, .. } => permission,
                        _ => CameraPermission::Ask,
                    };
                    self.settings_pending.push(SettingsPending {
                        request: registration,
                        owner,
                        target,
                        permission,
                        previous: self.permission(prefs, Some(principal)),
                        revision: self.revision,
                    });
                    Ok((
                        CameraSettingsResult::Pending {
                            snapshot: self.snapshot(prefs),
                        },
                        vec![],
                    ))
                }
            }
        })();
        let (result, effects) =
            work.unwrap_or_else(|reason| (CameraSettingsResult::Refused { reason }, vec![]));
        (
            CameraSettingsReply {
                version: CAMERA_WIRE_VERSION,
                result,
            },
            effects,
        )
    }
    fn decide_settings(
        &mut self,
        prefs: &mut CameraPreferences,
        view: &CameraConsentView,
        choice: CameraConsentChoice,
    ) -> Result<Vec<CameraEffect>, CameraError> {
        let index = self
            .settings_pending
            .iter()
            .position(|p| {
                p.request == view.request
                    && p.revision == view.revision
                    && view.purpose
                        == (CameraConsentPurpose::SettingsChange {
                            principal: p.target.id.clone(),
                            label: p.target.label.clone(),
                            permission: p.permission,
                        })
            })
            .ok_or(CameraError::Stale)?;
        if !matches!(
            choice,
            CameraConsentChoice::ConfirmChange | CameraConsentChoice::CancelChange
        ) {
            return Err(CameraError::InvalidArgument);
        }
        let pending = self.settings_pending.remove(index);
        let result = if choice == CameraConsentChoice::CancelChange {
            Err(CameraError::Cancelled)
        } else if pending.revision != self.revision
            || self.permission(prefs, Some(&pending.target.id)) != pending.previous
        {
            Err(CameraError::Stale)
        } else {
            self.set_permission(prefs, &pending.target, pending.permission)
        };
        let (mut effects, result) = match result {
            Ok(effects) => (
                effects,
                CameraSettingsResult::Changed {
                    snapshot: self.snapshot(prefs),
                },
            ),
            Err(reason) => (vec![], CameraSettingsResult::Refused { reason }),
        };
        effects.push(CameraEffect::SettingsReply {
            request: pending.request,
            reply: CameraSettingsReply {
                version: CAMERA_WIRE_VERSION,
                result,
            },
        });
        Ok(effects)
    }
    pub fn validate(&self, prefs: &CameraPreferences) -> bool {
        if self.version != CAMERA_WIRE_VERSION
            || self.revision == 0
            || self.next_id == 0
            || self.backend_epoch == 0
            || !prefs.validate()
            || !self.validate_write(prefs)
            || self.pending.len() + self.settings_pending.len() + usize::from(self.write.is_some())
                > MAX_CAMERA_REQUESTS
            || self.grants.len() > MAX_CAMERA_GRANTS
            || self.adoptions.len() > MAX_CAMERA_REMOTES
            || self.remote_slots(None) > MAX_CAMERA_REMOTES
        {
            return false;
        }
        if !self.active && self.has_work() {
            return false;
        }
        let mut adoptions = BTreeSet::new();
        if !self.adoptions.iter().all(|adoption| {
            adoption.registration != 0
                && adoptions.insert(adoption.registration)
                && adoption.owner.valid()
                && self.remote_slots(Some(&adoption.owner)) <= MAX_CAMERA_OWNER_REMOTES
                && !self
                    .grants
                    .iter()
                    .any(|grant| grant.registration == adoption.registration)
                && !self
                    .pending
                    .iter()
                    .any(|pending| pending.request == adoption.registration)
                && !self
                    .settings_pending
                    .iter()
                    .any(|pending| pending.request == adoption.registration)
                && !self
                    .openings
                    .iter()
                    .any(|opening| opening.registration == adoption.registration)
                && self
                    .remotes
                    .iter()
                    .find(|remote| remote.registration == adoption.registration)
                    .is_none_or(|remote| remote.owner == adoption.owner && remote.lease.is_none())
        }) {
            return false;
        }
        let mut ids = BTreeSet::new();
        if !self.grants.iter().all(|g| {
            g.id != 0
                && g.registration != 0
                && g.id < self.next_id
                && ids.insert(g.id)
                && g.owner.valid()
                && valid_camera_text(&g.display)
                && g.principal.as_ref().is_none_or(|p| p.valid())
                && self.permission(prefs, g.principal.as_ref().map(|p| p.id.as_str()))
                    != CameraPermission::Block
        }) {
            return false;
        }
        let mut requests = self
            .grants
            .iter()
            .map(|g| g.registration)
            .collect::<BTreeSet<_>>();
        if requests.len() != self.grants.len() {
            return false;
        }
        if !self.pending.iter().all(|p| {
            p.request != 0
                && requests.insert(p.request)
                && p.owner.valid()
                && valid_camera_handle(&p.owner.sender, &p.handle)
                && valid_camera_text(&p.display)
                && p.revision != 0
                && p.revision <= self.revision
                && p.principal.as_ref().is_none_or(|p| p.valid())
        }) {
            return false;
        }
        if !self.settings_pending.iter().all(|p| {
            p.request != 0
                && requests.insert(p.request)
                && p.owner.valid()
                && p.target.valid()
                && p.revision != 0
                && p.revision <= self.revision
        }) {
            return false;
        }
        let valid_ticket = |ticket: &CameraOpenTicket, owner: &CameraOwner| {
            ticket.id != 0
                && ticket.id < self.next_id
                && ticket.grant != 0
                && ticket.revision != 0
                && ticket.revision <= self.revision
                && ticket.backend_epoch == self.backend_epoch
                && self
                    .grants
                    .iter()
                    .any(|g| g.id == ticket.grant && &g.owner == owner)
        };
        let mut tickets = BTreeSet::new();
        let mut leases = BTreeSet::new();
        self.openings.iter().all(|o| {
            o.registration != 0
                && requests.insert(o.registration)
                && valid_ticket(&o.ticket, &o.owner)
                && o.ticket.revision == self.revision
                && tickets.insert(o.ticket.id)
        }) && self.remotes.iter().all(|r| {
            r.registration != 0
                && requests.insert(r.registration)
                && valid_ticket(&r.ticket, &r.owner)
                && tickets.insert(r.ticket.id)
                && r.lease.is_none_or(|id| id != 0 && leases.insert(id))
        }) && self
            .grants
            .iter()
            .all(|g| self.remote_slots(Some(&g.owner)) <= MAX_CAMERA_OWNER_REMOTES)
    }
}

impl CameraAuthority {
    pub fn backend_epoch(&self) -> u64 {
        self.backend_epoch
    }
    pub fn persistence_status(&self) -> &CameraPersistenceStatus {
        &self.persistence
    }
    pub fn remote_claims(
        &self,
    ) -> impl Iterator<Item = (u64, DesktopApplicationInstance, Option<u64>)> + '_ {
        self.remotes
            .iter()
            .map(|remote| (remote.registration, remote.owner.instance, remote.lease))
    }
    pub fn cancel_hidden_settings(
        &mut self,
        windows: &[seeddesk_core::desktop_protocol::DesktopWindow],
        settings_application_id: &str,
    ) -> Vec<CameraEffect> {
        let mut effects = Vec::new();
        self.settings_pending.retain(|pending| {
            let keep = windows.iter().any(|w| {
                w.application_instance == Some(pending.owner.instance)
                    && w.application_id.as_deref() == Some(settings_application_id)
            });
            if !keep {
                effects.push(CameraEffect::SettingsReply {
                    request: pending.request,
                    reply: CameraSettingsReply {
                        version: CAMERA_WIRE_VERSION,
                        result: CameraSettingsResult::Refused {
                            reason: CameraError::Cancelled,
                        },
                    },
                })
            }
            keep
        });
        effects
    }
}
#[cfg(test)]
mod tests {
    use super::fixture::*;
    use super::*;

    #[test]
    fn camera_requires_local_explicit_consent_and_verified_remembering() {
        let mut a = ready();
        let mut p = CameraPreferences::default();
        let v = prompt(&mut a, &p, 1, owner(1), false);
        assert!(!v.choices.contains(&CameraConsentChoice::RememberAllow));
        assert_eq!(
            a.decide(&mut p, &v, CameraConsentChoice::AllowForRun, false),
            Err(CameraError::NotAllowed)
        );
        assert_eq!(
            a.decide(&mut p, &v, CameraConsentChoice::RememberAllow, true),
            Err(CameraError::NotAllowed)
        );
        assert_eq!(
            a.decide(&mut p, &v, CameraConsentChoice::Deny, true)
                .unwrap(),
            vec![CameraEffect::Reply {
                request: 1,
                reply: CameraReply::Refused {
                    reason: CameraError::Denied
                }
            }]
        );
        assert!(p.entries.is_empty());
    }
    #[test]
    fn camera_distinguishes_denial_presence_and_backend_failure() {
        let mut a = CameraAuthority::default();
        a.set_backend(CameraBackendStatus::Unavailable, 1);
        let mut p = CameraPreferences::default();
        let o = owner(1);
        let handle = camera_request_path(&o.sender, "x").unwrap();
        assert_eq!(
            a.access(&p, 1, handle.clone(), o.clone(), None, "Sample".into()),
            Err(CameraError::BackendUnavailable)
        );
        a.set_backend(CameraBackendStatus::NoCamera, 1);
        assert_eq!(
            a.access(&p, 1, handle.clone(), o.clone(), None, "Sample".into()),
            Err(CameraError::NoCamera)
        );
        a.set_backend(CameraBackendStatus::Ready, 1);
        p.entries.push(CameraPermissionEntry {
            principal: principal().id,
            label: "Sample".into(),
            permission: CameraPermission::Block,
        });
        assert_eq!(
            a.access(&p, 1, handle, o, Some(principal()), "Sample".into()),
            Err(CameraError::Denied)
        );
    }
    #[test]
    fn camera_cancel_and_owner_loss_make_late_decisions_inert() {
        let mut a = ready();
        let mut p = CameraPreferences::default();
        let o = owner(1);
        let v = prompt(&mut a, &p, 1, o.clone(), true);
        assert!(a
            .cancel(&owner(2), &camera_request_path(&o.sender, "r1").unwrap())
            .is_empty());
        a.cancel(&o, &camera_request_path(&o.sender, "r1").unwrap());
        assert_eq!(
            a.decide(&mut p, &v, CameraConsentChoice::RememberAllow, true),
            Err(CameraError::Stale)
        );
        assert!(p.entries.is_empty());
        let v = prompt(&mut a, &p, 2, o.clone(), true);
        a.owner_lost(&o);
        assert_eq!(
            a.decide(&mut p, &v, CameraConsentChoice::RememberBlock, true),
            Err(CameraError::Stale)
        );
        assert!(p.entries.is_empty());
    }
    #[test]
    fn camera_grants_are_exact_owner_bus_birth_and_instance() {
        let mut a = ready();
        let mut p = CameraPreferences::default();
        let o = owner(1);
        allow(&mut a, &mut p, o.clone());
        assert!(a.authorize_open(50, &p, &o).is_ok());
        for altered in 0..4 {
            let mut other = o.clone();
            match altered {
                0 => other.bus_start += 1,
                1 => other.caller_start += 1,
                2 => other.sender = ":1.3".into(),
                _ => other.instance = owner(2).instance,
            };
            assert_eq!(
                a.authorize_open(50, &p, &other),
                Err(CameraError::NotAllowed)
            );
        }
    }
    #[test]
    fn camera_same_principal_cross_bus_reset_revokes_every_remote() {
        let mut a = ready();
        let mut p = CameraPreferences::default();
        let v = prompt(&mut a, &p, 1, owner(1), true);
        a.decide(&mut p, &v, CameraConsentChoice::RememberAllow, true)
            .unwrap();
        assert!(matches!(
            a.access(
                &p,
                2,
                camera_request_path(":1.2", "r2").unwrap(),
                owner(2),
                Some(principal()),
                "Sample".into()
            ),
            Ok(Some(_))
        ));
        for (n, o) in [owner(1), owner(2)].into_iter().enumerate() {
            let t = a.authorize_open(50, &p, &o).unwrap();
            a.commit_remote(&p, &o, t, 100 + n as u64).unwrap();
            a.adopted(100 + n as u64, o.instance, Some(200 + n as u64));
        }
        let (reply, effects) = a.settings(
            &mut p,
            &CameraSettingsRequest::new(CameraSettingsCommand::Forget {
                principal: principal().id,
            }),
            90,
            Some(settings_owner()),
            true,
            false,
        );
        assert!(matches!(reply.result, CameraSettingsResult::Pending { .. }));
        assert!(effects.is_empty());
        let view = a
            .consent_views()
            .into_iter()
            .find(|v| v.request == 90)
            .unwrap();
        let effects = a
            .decide(&mut p, &view, CameraConsentChoice::ConfirmChange, true)
            .unwrap();
        assert_eq!(
            effects
                .iter()
                .filter(|e| matches!(e, CameraEffect::EndRegistration { .. }))
                .count(),
            4
        );
        assert!(p.entries.is_empty());
        assert!(a.snapshot(&p).grants.is_empty());
    }
    #[test]
    fn camera_settings_refuse_spoofed_unknown_version_and_unverified_ids() {
        let mut a = ready();
        let mut p = CameraPreferences::default();
        let mut r = CameraSettingsRequest::new(CameraSettingsCommand::SetPermission {
            principal: "registered:spoof".into(),
            permission: CameraPermission::Allow,
        });
        for (settings, fd) in [(false, false), (true, true), (true, false)] {
            let before = a.clone();
            let (reply, _) = a.settings(&mut p, &r, 90, Some(settings_owner()), settings, fd);
            assert!(matches!(reply.result, CameraSettingsResult::Refused { .. }));
            assert_eq!(a, before);
            assert!(p.entries.is_empty());
        }
        r.version += 1;
        assert!(matches!(
            a.settings(&mut p, &r, 90, Some(settings_owner()), true, false)
                .0
                .result,
            CameraSettingsResult::Refused {
                reason: CameraError::InvalidArgument
            }
        ));
    }
    #[test]
    fn camera_worker_rechecks_revoke_lock_owner_and_backend_epoch() {
        for change in 0..4 {
            let mut a = ready();
            let mut p = CameraPreferences::default();
            let o = owner(1);
            let grant = allow(&mut a, &mut p, o.clone());
            let ticket = a.authorize_open(50, &p, &o).unwrap();
            match change {
                0 => {
                    a.stop(grant).unwrap();
                }
                1 => {
                    a.set_active(false);
                }
                2 => {
                    a.owner_lost(&o);
                }
                _ => {
                    a.set_backend(CameraBackendStatus::Ready, 2);
                }
            }
            assert!(a.commit_remote(&p, &o, ticket, 100).is_err());
            assert!(a.remotes.is_empty());
            assert!(a.adopted(100, o.instance, Some(500)).is_empty());
        }
    }

    #[test]
    fn camera_pending_adoption_custody_is_bounded_and_withdrawal_releases_slots() {
        let mut a = ready();
        let p = CameraPreferences {
            entries: vec![CameraPermissionEntry {
                principal: principal().id,
                label: principal().label,
                permission: CameraPermission::Allow,
            }],
        };
        let mut registrations = vec![];
        for bus in 1..=4 {
            let caller = owner(bus);
            a.access(
                &p,
                500 + u64::from(bus),
                camera_request_path(&caller.sender, &format!("grant{bus}")).unwrap(),
                caller.clone(),
                Some(principal()),
                "Sample".into(),
            )
            .unwrap();
            for n in 0..MAX_CAMERA_OWNER_REMOTES {
                let request = 100 + u64::from(bus) * 10 + n as u64;
                let ticket = a.authorize_open(request + 100, &p, &caller).unwrap();
                a.commit_remote(&p, &caller, ticket, request).unwrap();
                registrations.push((request, caller.instance));
                a.set_backend(CameraBackendStatus::Unavailable, 1);
                a.set_backend(CameraBackendStatus::Ready, 1);
            }
        }
        assert_eq!(a.adoptions.len(), MAX_CAMERA_REMOTES);
        assert!(a.validate(&p));
        let mut invalid = a.clone();
        invalid.adoptions.push(invalid.adoptions[0].clone());
        assert!(!invalid.validate(&p));
        let caller = owner(5);
        a.access(
            &p,
            505,
            camera_request_path(&caller.sender, "extra").unwrap(),
            caller.clone(),
            Some(principal()),
            "Sample".into(),
        )
        .unwrap();
        assert_eq!(
            a.authorize_open(999, &p, &caller),
            Err(CameraError::LimitReached)
        );
        let (request, instance) = registrations[0];
        a.withdraw_request(request);
        a.withdraw_request(request);
        assert!(a.adopted(request, instance, Some(900)).is_empty());
        assert_eq!(a.adoptions.len(), MAX_CAMERA_REMOTES - 1);
        let ticket = a.authorize_open(999, &p, &caller).unwrap();
        a.abort_open(&caller, ticket);
        for (request, instance) in registrations.into_iter().skip(1) {
            assert!(
                matches!(a.adopted(request,instance,None).as_slice(),[CameraEffect::EndRegistration{request:id}] if *id==request)
            );
        }
        assert!(a.adoptions.is_empty());
        assert!(a.validate(&p));
    }
    #[test]
    fn camera_unplug_replug_and_unlock_never_recreate_sockets() {
        let mut a = ready();
        let mut p = CameraPreferences::default();
        let o = owner(1);
        let grant = allow(&mut a, &mut p, o.clone());
        let t = a.authorize_open(50, &p, &o).unwrap();
        a.commit_remote(&p, &o, t, 100).unwrap();
        assert_eq!(
            a.set_backend(CameraBackendStatus::Ready, 2),
            vec![CameraEffect::EndRegistration { request: 100 }]
        );
        assert!(a.remotes.is_empty());
        assert_eq!(a.grants[0].id, grant);
        a.set_backend(CameraBackendStatus::NoCamera, 2);
        assert_eq!(a.authorize_open(50, &p, &o), Err(CameraError::NoCamera));
        a.set_backend(CameraBackendStatus::Ready, 2);
        assert!(a.authorize_open(50, &p, &o).is_ok());
        a.set_active(false);
        a.set_active(true);
        assert_eq!(a.authorize_open(50, &p, &o), Err(CameraError::NotAllowed));
    }
    #[test]
    fn camera_reload_roundtrip_validates_exact_grants_and_pending_adoption() {
        let mut a = ready();
        let mut p = CameraPreferences::default();
        let o = owner(1);
        allow(&mut a, &mut p, o.clone());
        let t = a.authorize_open(50, &p, &o).unwrap();
        a.commit_remote(&p, &o, t, 100).unwrap();
        a.adopted(100, o.instance, Some(500));
        let bytes = serde_json::to_vec(&a).unwrap();
        let mut migrated: CameraAuthority = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(migrated, a);
        assert!(migrated.validate(&p));
        migrated.remotes[0].owner.caller_start += 1;
        assert!(!migrated.validate(&p));
        let restored = CameraAuthority::default();
        assert!(restored.grants.is_empty());
        assert!(restored.remotes.is_empty());
    }
    #[test]
    fn camera_stop_and_lock_end_all_adopted_and_inflight_registrations() {
        let mut a = ready();
        let mut p = CameraPreferences::default();
        let o = owner(1);
        let id = allow(&mut a, &mut p, o.clone());
        for request in 100..104 {
            let t = a.authorize_open(50, &p, &o).unwrap();
            a.commit_remote(&p, &o, t, request).unwrap();
            if request % 2 == 0 {
                a.adopted(request, o.instance, Some(request + 100));
            }
        }
        assert_eq!(a.authorize_open(50, &p, &o), Err(CameraError::LimitReached));
        let e = a.stop(id).unwrap();
        assert_eq!(e.len(), 5);
        assert!(a.remotes.is_empty());
        assert!(a.validate(&p));
    }
    #[test]
    fn camera_settings_changes_require_local_confirmation_and_cancel_without_writes() {
        let mut a = ready();
        let mut p = CameraPreferences {
            entries: vec![CameraPermissionEntry {
                principal: principal().id,
                label: "Sample".into(),
                permission: CameraPermission::Block,
            }],
        };
        let before = p.clone();
        let command = CameraSettingsRequest::new(CameraSettingsCommand::SetPermission {
            principal: principal().id,
            permission: CameraPermission::Allow,
        });
        let (reply, _) = a.settings(&mut p, &command, 90, Some(settings_owner()), true, false);
        assert!(matches!(reply.result, CameraSettingsResult::Pending { .. }));
        assert_eq!(p, before);
        let view = a.consent_views()[0].clone();
        assert_eq!(
            a.decide(&mut p, &view, CameraConsentChoice::ConfirmChange, false),
            Err(CameraError::NotAllowed)
        );
        assert_eq!(p, before);
        a.withdraw_request(90);
        assert_eq!(
            a.decide(&mut p, &view, CameraConsentChoice::ConfirmChange, true),
            Err(CameraError::Stale)
        );
        assert_eq!(p, before);
        a.settings(&mut p, &command, 91, Some(settings_owner()), true, false);
        let view = a.consent_views()[0].clone();
        a.decide(&mut p, &view, CameraConsentChoice::CancelChange, true)
            .unwrap();
        assert_eq!(p, before);
        a.settings(&mut p, &command, 92, Some(settings_owner()), true, false);
        a.instance_lost(settings_owner().instance);
        assert!(a.consent_views().is_empty());
        assert_eq!(p, before);
        a.settings(&mut p, &command, 93, Some(settings_owner()), true, false);
        a.set_active(false);
        assert!(a.consent_views().is_empty());
        assert_eq!(p, before);
    }
    #[test]
    fn camera_settings_confirm_advances_revision_and_stale_target_cannot_be_applied() {
        let mut a = ready();
        let mut p = CameraPreferences {
            entries: vec![CameraPermissionEntry {
                principal: principal().id,
                label: "Sample".into(),
                permission: CameraPermission::Block,
            }],
        };
        let command = CameraSettingsRequest::new(CameraSettingsCommand::SetPermission {
            principal: principal().id,
            permission: CameraPermission::Allow,
        });
        a.settings(&mut p, &command, 90, Some(settings_owner()), true, false);
        let view = a.consent_views()[0].clone();
        let old_revision = a.revision;
        let effects = a
            .decide(&mut p, &view, CameraConsentChoice::ConfirmChange, true)
            .unwrap();
        assert!(a.revision > old_revision);
        assert_eq!(p.permission(Some(&principal().id)), CameraPermission::Allow);
        assert!(effects.iter().any(|e| matches!(
            e,
            CameraEffect::SettingsReply {
                reply: CameraSettingsReply {
                    result: CameraSettingsResult::Changed { .. },
                    ..
                },
                ..
            }
        )));
        a.settings(&mut p, &command, 91, Some(settings_owner()), true, false);
        let stale = a.consent_views()[0].clone();
        let before = p.clone();
        a.set_backend(CameraBackendStatus::NoCamera, 2);
        assert_eq!(
            a.decide(&mut p, &stale, CameraConsentChoice::ConfirmChange, true),
            Err(CameraError::Stale)
        );
        assert_eq!(p, before);
    }
    #[test]
    fn camera_open_registration_withdrawal_releases_ticket_without_abort_delivery() {
        let mut a = ready();
        let mut p = CameraPreferences::default();
        let o = owner(1);
        allow(&mut a, &mut p, o.clone());
        for request in 50..70 {
            let ticket = a.authorize_open(request, &p, &o).unwrap();
            a.withdraw_request(request);
            assert!(a.openings.is_empty());
            assert_eq!(
                a.commit_remote(&p, &o, ticket, 100),
                Err(CameraError::Stale)
            );
        }
        let ticket = a.authorize_open(71, &p, &o).unwrap();
        assert!(a.abort_open(&owner(2), ticket).is_empty());
        assert!(matches!(
            a.abort_open(&o, ticket).as_slice(),
            [CameraEffect::EndRegistration { request: 71 }]
        ));
        assert!(a.abort_open(&o, ticket).is_empty());
        let ticket = a.authorize_open(72, &p, &o).unwrap();
        let effects = a.stop(ticket.grant).unwrap();
        assert!(effects
            .iter()
            .any(|e| matches!(e, CameraEffect::EndRegistration { request: 72 })));
        assert!(a.openings.is_empty());
    }
    #[test]
    fn camera_fresh_principal_proof_must_match_a_remembered_grant() {
        let mut a = ready();
        let mut p = CameraPreferences::default();
        let o = owner(1);
        allow(&mut a, &mut p, o.clone());
        assert!(a.principal_matches(&o, Some(&principal())));
        assert!(!a.principal_matches(&o, None));
        assert!(!a.principal_matches(
            &o,
            Some(&CameraVerifiedPrincipal {
                id: "registered:other".into(),
                label: "Other".into()
            })
        ));
    }

    #[test]
    fn camera_cold_access_waits_for_confirmed_discovery_and_cancel_stays_inert() {
        for status in [
            CameraBackendStatus::Ready,
            CameraBackendStatus::NoCamera,
            CameraBackendStatus::Unavailable,
        ] {
            let mut authority = CameraAuthority::default();
            let prefs = CameraPreferences::default();
            let owner = owner(1);
            assert_eq!(
                authority.access(
                    &prefs,
                    10,
                    camera_request_path(&owner.sender, "cold").unwrap(),
                    owner,
                    None,
                    "Caller".into()
                ),
                Ok(None)
            );
            assert!(authority.consent_views().is_empty());
            assert!(authority.resolve_discovery(&prefs).is_empty());
            authority.set_backend(status, 2);
            let effects = authority.resolve_discovery(&prefs);
            match status {
                CameraBackendStatus::Ready => {
                    assert!(effects.is_empty());
                    assert_eq!(authority.consent_views().len(), 1);
                }
                status => {
                    let expected = if status == CameraBackendStatus::NoCamera {
                        CameraError::NoCamera
                    } else {
                        CameraError::BackendUnavailable
                    };
                    assert!(
                        matches!(effects.as_slice(),[CameraEffect::Reply{request:10,reply:CameraReply::Refused{reason}}] if *reason==expected)
                    );
                }
            }
        }
        let mut authority = CameraAuthority::default();
        let principal = principal();
        let prefs = CameraPreferences {
            entries: vec![CameraPermissionEntry {
                principal: principal.id.clone(),
                label: principal.label.clone(),
                permission: CameraPermission::Allow,
            }],
        };
        let owner = owner(1);
        authority
            .access(
                &prefs,
                10,
                camera_request_path(&owner.sender, "cold").unwrap(),
                owner,
                Some(principal),
                "Caller".into(),
            )
            .unwrap();
        authority.withdraw_request(10);
        authority.set_backend(CameraBackendStatus::Ready, 2);
        assert!(authority.resolve_discovery(&prefs).is_empty());
        assert!(authority.grants.is_empty());
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod fixture {
    use super::*;
    pub fn counts(authority: &CameraAuthority) -> (usize, usize, usize) {
        (
            authority.grants.len(),
            authority.remotes.len(),
            authority.adoptions.len(),
        )
    }
    pub fn owner(bus: u32) -> CameraOwner {
        CameraOwner {
            instance: DesktopApplicationInstance::Launch { serial: bus as u64 },
            bus_pid: bus,
            bus_start: 10,
            caller_pid: bus + 100,
            caller_start: 20,
            sender: ":1.2".into(),
        }
    }
    pub fn settings_owner() -> CameraSettingsOwner {
        CameraSettingsOwner {
            instance: DesktopApplicationInstance::Launch { serial: 9 },
            pid: 9,
            start: 9,
        }
    }
    pub fn principal() -> CameraVerifiedPrincipal {
        CameraVerifiedPrincipal {
            id: "registered:sample".into(),
            label: "Sample".into(),
        }
    }
    pub fn ready() -> CameraAuthority {
        let mut a = CameraAuthority::default();
        a.set_backend(CameraBackendStatus::Ready, 1);
        a
    }
    pub fn prompt(
        a: &mut CameraAuthority,
        p: &CameraPreferences,
        id: u64,
        o: CameraOwner,
        verified: bool,
    ) -> CameraConsentView {
        a.access(
            p,
            id,
            camera_request_path(&o.sender, &format!("r{id}")).unwrap(),
            o,
            verified.then(principal),
            "Sample".into(),
        )
        .unwrap();
        a.consent_views()
            .into_iter()
            .find(|v| v.request == id)
            .unwrap()
    }
    pub fn allow(a: &mut CameraAuthority, p: &mut CameraPreferences, o: CameraOwner) -> u64 {
        let v = prompt(a, p, 10, o, true);
        let e = a
            .decide(p, &v, CameraConsentChoice::AllowForRun, true)
            .unwrap();
        match e.last().unwrap() {
            CameraEffect::Reply {
                reply: CameraReply::Allowed { grant },
                ..
            } => *grant,
            _ => panic!("grant"),
        }
    }
}

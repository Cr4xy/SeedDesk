//! Pure generation-owned Background authority. The integration owns consent UI,
//! broker authentication, the full durable document and its asynchronous writer.
//! No operation here launches, observes, kills or polls an application.
use seeddesk_core::{
    background_portal::*,
    desktop_protocol::{DesktopApplicationInstance, PersistentWriteId},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

const MAX_RETAINED_REQUESTS: usize = 32;
const MAX_LOSS_FENCES: usize = 256;
const LOSS_FENCE_MILLIS: u64 = 2 * MAX_BACKGROUND_REQUEST_MILLIS;

/// Construct only from broker-attested Registered identity, never unverified
/// request/desktop/Flatpak metadata.
#[derive(Clone, Debug)]
pub struct VerifiedRegisteredPrincipal {
    owner: BackgroundOwner,
    default_recipe: Option<RegisteredStartupRecipe>,
    default_commandline: Option<Vec<String>>,
}
impl VerifiedRegisteredPrincipal {
    pub fn from_attestation(
        principal: Option<RegisteredPrincipalId>,
        application_instance: Option<DesktopApplicationInstance>,
        scope: BackgroundCallerScope,
        default_recipe: Option<RegisteredStartupRecipe>,
        default_commandline: Option<Vec<String>>,
    ) -> Option<Self> {
        let owner = BackgroundOwner {
            principal: principal?,
            application_instance: application_instance?,
            scope,
        };
        owner.validate().ok()?;
        if let Some(recipe) = &default_recipe {
            recipe.validate().ok()?;
            if recipe.application_id != owner.principal {
                return None;
            }
        }
        if default_commandline
            .as_ref()
            .is_some_and(|c| !valid_background_commandline(c))
        {
            return None;
        }
        Some(Self {
            owner,
            default_recipe,
            default_commandline,
        })
    }
}

/// Deliberately non-serde capability; construct only after local Settings UI confirmation.
pub struct LocalBackgroundConfirmation(BackgroundSettingsOperation);
impl LocalBackgroundConfirmation {
    pub fn confirmed_locally(operation: BackgroundSettingsOperation) -> Self {
        Self(operation)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackgroundDecisionPermission {
    AllowOnce,
    RememberAllow,
    DenyOnce,
    RememberBlock,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackgroundDecision {
    pub permission: BackgroundDecisionPermission,
    pub autostart: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackgroundRequestScope {
    pub owner: BackgroundOwner,
    /// Broker service request, used only to route the eventual response.
    pub request: u64,
    /// Generation-owned serial; a reused public handle cannot redeem an old UI.
    pub serial: u64,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackgroundPrompt {
    pub scope: BackgroundRequestScope,
    pub request_handle: String,
    pub reason: Option<String>,
    pub parent_window: String,
    pub revision: u64,
    pub expires_millis: u64,
    pub startup_requested: bool,
    pub startup_available: bool,
    /// Consent must say an existing owned login start will be disabled.
    pub startup_will_disable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackgroundWrite {
    pub id: PersistentWriteId,
    pub expected_revision: u64,
    pub preferences: BackgroundPreferences,
}

/// Retain the original generation service admission across local consent.
/// Confirming a call near its deadline must not give it another full lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackgroundSettingsCall {
    pub request: u64,
    pub admitted_millis: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackgroundWriteOutcome {
    Saved,
    Failed,
    Unconfirmed,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackgroundEffect {
    Reply {
        request: u64,
        reply: BackgroundReply,
    },
    /// Call begin_write before submitting I/O. Cancellation may discard this
    /// prepared effect, and begin_write then returns None.
    PrepareWrite { id: PersistentWriteId },
    /// Integration displays a failure without claiming a remembered permission
    /// or a successful login-start change. Existing durable settings survive.
    PersistenceFailed { id: PersistentWriteId },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RequestPhase {
    Prompt,
    Saving,
    Finished,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestRecord {
    scope: BackgroundRequestScope,
    call: BackgroundOperation,
    recipe: Option<RegisteredStartupRecipe>,
    revision: u64,
    expires_millis: u64,
    retire_millis: u64,
    phase: RequestPhase,
    reply_live: bool,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LossFence {
    scope: LossScope,
    expires_millis: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case", deny_unknown_fields)]
enum LossScope {
    Sender {
        relay: BackgroundProcessIdentity,
        sender: String,
    },
    Relay {
        relay: BackgroundProcessIdentity,
    },
    ApplicationInstance {
        application_instance: DesktopApplicationInstance,
    },
}
impl LossScope {
    fn contains(&self, owner: &BackgroundOwner) -> bool {
        match self {
            Self::Sender { relay, sender } => {
                *relay == owner.scope.relay && *sender == owner.scope.sender
            }
            Self::Relay { relay } => *relay == owner.scope.relay,
            Self::ApplicationInstance {
                application_instance,
            } => *application_instance == owner.application_instance,
        }
    }
    fn validate(&self) -> Result<(), BackgroundValidationError> {
        match self {
            Self::Sender { relay, sender } => {
                relay.validate()?;
                if valid_background_sender(sender) {
                    Ok(())
                } else {
                    Err(BackgroundValidationError)
                }
            }
            Self::Relay { relay } => relay.validate(),
            Self::ApplicationInstance {
                application_instance,
            } => {
                if matches!(application_instance, DesktopApplicationInstance::Launch { serial } if *serial != 0)
                {
                    Ok(())
                } else {
                    Err(BackgroundValidationError)
                }
            }
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "target", rename_all = "snake_case", deny_unknown_fields)]
enum WriteTarget {
    Request {
        serial: u64,
        background: bool,
        autostart: bool,
    },
    Settings {
        request: u64,
        principal: RegisteredPrincipalId,
        clear_runs: bool,
        expires_millis: u64,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PendingWrite {
    write: BackgroundWrite,
    target: WriteTarget,
    submitted: bool,
    reply_live: bool,
}

/// Transient generation state only (never durable preferences); call validate after deserializing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackgroundAuthority {
    preferences: BackgroundPreferences,
    runs: Vec<BackgroundOwnerView>,
    requests: Vec<RequestRecord>,
    loss_fences: Vec<LossFence>,
    /// Bounded prefix fence for original protected-helper issue times. On
    /// compaction it covers every discarded individual fence's earlier work.
    minimum_issued_millis: u64,
    pending_write: Option<PendingWrite>,
    next_serial: u64,
    now_millis: u64,
}

fn reply(request: u64, answer: BackgroundReply) -> BackgroundEffect {
    BackgroundEffect::Reply {
        request,
        reply: answer,
    }
}
impl BackgroundAuthority {
    #[cfg(test)]
    pub fn new(preferences: BackgroundPreferences) -> Result<Self, BackgroundValidationError> {
        preferences.validate()?;
        Ok(Self {
            preferences,
            ..Self::default()
        })
    }
    pub fn preferences(&self) -> &BackgroundPreferences {
        &self.preferences
    }
    pub fn request_owner(&self, request: u64) -> Option<&BackgroundOwner> {
        self.requests
            .iter()
            .find(|record| record.scope.request == request)
            .map(|record| &record.scope.owner)
    }
    pub fn request_recipe(
        &self,
        scope: &BackgroundRequestScope,
    ) -> Option<&RegisteredStartupRecipe> {
        self.requests
            .iter()
            .find(|record| record.scope == *scope)
            .and_then(|record| record.recipe.as_ref())
    }
    /// Seed recovered preferences before accepting any call. Loss fences may
    /// already exist for application exits during recovery and must survive.
    pub fn initialize_preferences(
        &mut self,
        preferences: BackgroundPreferences,
    ) -> Result<(), BackgroundValidationError> {
        preferences.validate()?;
        if !self.requests.is_empty() || !self.runs.is_empty() || self.pending_write.is_some() {
            return Err(BackgroundValidationError);
        }
        self.preferences = preferences;
        Ok(())
    }
    pub fn snapshot(&self) -> BackgroundSnapshot {
        BackgroundSnapshot {
            revision: self.preferences.revision,
            preferences: self.preferences.records.clone(),
            owners: self.runs.clone(),
        }
    }
    pub fn prompts(&self) -> Vec<BackgroundPrompt> {
        self.requests
            .iter()
            .filter_map(|r| {
                if r.phase != RequestPhase::Prompt || !r.reply_live {
                    return None;
                }
                let BackgroundOperation::RequestBackground {
                    request_handle,
                    parent_window,
                    reason,
                    autostart,
                    ..
                } = &r.call
                else {
                    return None;
                };
                Some(BackgroundPrompt {
                    scope: r.scope.clone(),
                    request_handle: request_handle.clone(),
                    parent_window: parent_window.clone(),
                    reason: reason.clone(),
                    revision: r.revision,
                    expires_millis: r.expires_millis,
                    startup_requested: *autostart,
                    startup_available: r.recipe.is_some(),
                    startup_will_disable: !autostart
                        && self
                            .startup(&r.scope.owner.principal)
                            .is_some_and(|e| e.enabled),
                })
            })
            .collect()
    }
    pub fn pending_write(&self) -> Option<&BackgroundWrite> {
        self.pending_write.as_ref().map(|p| &p.write)
    }

    /// Loss fences are omitted from wakeups and pruned lazily when manual time advances.
    pub fn next_deadline_millis(&self) -> Option<u64> {
        let calls = self
            .requests
            .iter()
            .filter(|r| r.phase != RequestPhase::Finished)
            .map(|r| r.expires_millis);
        let settings = self
            .pending_write
            .as_ref()
            .filter(|p| p.reply_live)
            .and_then(|p| {
                if let WriteTarget::Settings { expires_millis, .. } = p.target {
                    Some(expires_millis)
                } else {
                    None
                }
            });
        calls.chain(settings).min()
    }

    fn timely_issue(&self, issued_millis: u64) -> bool {
        self.now_millis != u64::MAX
            && issued_millis >= self.minimum_issued_millis
            && issued_millis <= self.now_millis
            && self.now_millis - issued_millis < MAX_BACKGROUND_REQUEST_MILLIS
    }

    fn preference(&self, principal: &RegisteredPrincipalId) -> Option<&BackgroundPreference> {
        self.preferences
            .records
            .iter()
            .find(|r| &r.principal == principal)
    }
    fn permission(&self, principal: &RegisteredPrincipalId) -> BackgroundPermission {
        self.preference(principal)
            .map_or(BackgroundPermission::Ask, |p| p.permission)
    }
    fn startup(&self, principal: &RegisteredPrincipalId) -> Option<&ManagedStartupEntry> {
        self.preference(principal).and_then(|p| p.startup.as_ref())
    }
    fn fenced(&self, owner: &BackgroundOwner) -> bool {
        self.loss_fences
            .iter()
            .any(|fence| fence.scope.contains(owner))
    }
    fn ensure_run(&mut self, owner: &BackgroundOwner) -> bool {
        if self.fenced(owner) {
            return false;
        }
        if self.runs.iter().any(|r| r.owner == *owner) {
            return true;
        }
        if self.runs.len() == MAX_BACKGROUND_OWNERS {
            return false;
        }
        self.runs.push(BackgroundOwnerView {
            owner: owner.clone(),
            background: false,
            status: None,
        });
        true
    }
    fn approved(&self, owner: &BackgroundOwner) -> bool {
        !self.fenced(owner)
            && self.permission(&owner.principal) != BackgroundPermission::Block
            && (self.permission(&owner.principal) == BackgroundPermission::Allow
                || self.runs.iter().any(|r| r.owner == *owner && r.background))
    }
    fn finish_request(
        &mut self,
        serial: u64,
        background: bool,
        autostart: bool,
    ) -> Vec<BackgroundEffect> {
        let Some(index) = self.requests.iter().position(|r| r.scope.serial == serial) else {
            return vec![];
        };
        let owner = self.requests[index].scope.owner.clone();
        let live = self.requests[index].reply_live && !self.fenced(&owner);
        self.requests[index].phase = RequestPhase::Finished;
        self.requests[index].reply_live = false;
        if !live {
            return vec![];
        }
        if let Some(run) = self.runs.iter_mut().find(|r| r.owner == owner) {
            // A new denied request does not revoke an earlier per-run approval.
            run.background |= background;
        }
        vec![reply(
            self.requests[index].scope.request,
            BackgroundReply::Background {
                background,
                autostart,
            },
        )]
    }
    fn terminate(&mut self, serial: u64, answer: Option<BackgroundReply>) -> Vec<BackgroundEffect> {
        let Some(index) = self.requests.iter().position(|r| r.scope.serial == serial) else {
            return vec![];
        };
        let record = &mut self.requests[index];
        if record.phase == RequestPhase::Finished {
            return vec![];
        }
        record.phase = RequestPhase::Finished;
        let live = std::mem::replace(&mut record.reply_live, false);
        let request = record.scope.request;
        if self.pending_write.as_ref().is_some_and(|p| {
            !p.submitted
                && matches!(p.target, WriteTarget::Request { serial: s, .. } if s == serial)
        }) {
            self.pending_write = None;
        }
        if live {
            answer.map(|a| vec![reply(request, a)]).unwrap_or_default()
        } else {
            vec![]
        }
    }

    /// Fence the closed request before advancing deadlines so a close at expiry emits no reply.
    pub fn request_closed(&mut self, request: u64, now_millis: u64) -> Vec<BackgroundEffect> {
        let serials: Vec<_> = self
            .requests
            .iter()
            .filter(|r| r.scope.request == request)
            .map(|r| r.scope.serial)
            .collect();
        for serial in &serials {
            let _ = self.terminate(*serial, None);
        }
        if let Some(pending) = &mut self.pending_write {
            let matches = match &pending.target {
                WriteTarget::Request { serial, .. } => serials.contains(serial),
                WriteTarget::Settings {
                    request: target, ..
                } => *target == request,
            };
            if matches {
                pending.reply_live = false;
                if !pending.submitted {
                    self.pending_write = None;
                }
            }
        }
        self.advance(now_millis)
    }

    /// A lock or inactive session withdraws pending consent without revoking
    /// already completed cooperative decisions. Submitted saves reconcile
    /// silently, even if they committed before the session became inactive.
    pub fn withdraw_pending(&mut self, now_millis: u64) -> Vec<BackgroundEffect> {
        let serials: Vec<_> = self
            .requests
            .iter()
            .filter(|record| record.phase != RequestPhase::Finished)
            .map(|record| record.scope.serial)
            .collect();
        let mut effects = Vec::new();
        for serial in serials {
            effects.extend(self.terminate(serial, Some(BackgroundReply::Cancelled)));
        }
        if let Some(pending) = &mut self.pending_write {
            if let WriteTarget::Settings { request, .. } = pending.target {
                if pending.reply_live {
                    effects.push(reply(request, BackgroundReply::Cancelled));
                    pending.reply_live = false;
                }
            }
            if !pending.submitted {
                self.pending_write = None;
            }
        }
        effects.extend(self.advance(now_millis));
        effects
    }

    /// All times are supplied boot-monotonic milliseconds. Moving backwards
    /// cannot extend a lease. There is no clock read or polling in this model.
    pub fn advance(&mut self, now_millis: u64) -> Vec<BackgroundEffect> {
        self.now_millis = self.now_millis.max(now_millis);
        self.loss_fences
            .retain(|fence| fence.expires_millis > self.now_millis);
        let expired: Vec<_> = self
            .requests
            .iter()
            .filter(|r| r.phase != RequestPhase::Finished && r.expires_millis <= self.now_millis)
            .map(|r| r.scope.serial)
            .collect();
        let mut effects = Vec::new();
        for serial in expired {
            effects.extend(self.terminate(serial, Some(BackgroundReply::Expired)));
        }
        self.requests
            .retain(|r| r.phase != RequestPhase::Finished || r.retire_millis > self.now_millis);
        if let Some(pending) = &mut self.pending_write {
            if let WriteTarget::Settings {
                request,
                expires_millis,
                ..
            } = pending.target
            {
                if pending.reply_live && expires_millis <= self.now_millis {
                    pending.reply_live = false;
                    effects.push(reply(request, BackgroundReply::Expired));
                    // Retain submitted writes for reconciliation while suppressing any second
                    // terminal reply.
                    if !pending.submitted {
                        self.pending_write = None;
                    }
                }
            }
        }
        effects
    }

    /// Integration handles Settings and authenticated helper owner loss using
    /// their dedicated methods, not through this principal-requiring route.
    pub fn request(
        &mut self,
        request: u64,
        principal: Option<&VerifiedRegisteredPrincipal>,
        operation: BackgroundOperation,
        issued_millis: u64,
        now_millis: u64,
    ) -> Vec<BackgroundEffect> {
        let mut effects = self.advance(now_millis);
        let Some(principal) = principal else {
            effects.push(reply(request, BackgroundReply::NotAllowed));
            return effects;
        };
        let envelope = BackgroundRequest {
            service: BACKGROUND_SERVICE.into(),
            version: BACKGROUND_VERSION,
            issued_at_millis: Some(issued_millis),
            operation: operation.clone(),
        };
        if request == 0 || envelope.validate().is_err() {
            effects.push(reply(request, BackgroundReply::Invalid));
            return effects;
        }
        // Must use the original protected-helper issue timestamp, never generation delivery time.
        if matches!(
            operation,
            BackgroundOperation::RequestBackground { .. } | BackgroundOperation::SetStatus { .. }
        ) && !self.timely_issue(issued_millis)
        {
            effects.push(reply(request, BackgroundReply::Expired));
            return effects;
        }
        let sender = match &operation {
            BackgroundOperation::RequestBackground { sender, .. }
            | BackgroundOperation::SetStatus { sender, .. }
            | BackgroundOperation::Cancel { sender, .. } => sender,
            _ => {
                effects.push(reply(request, BackgroundReply::NotAllowed));
                return effects;
            }
        };
        if *sender != principal.owner.scope.sender || self.fenced(&principal.owner) {
            effects.push(reply(request, BackgroundReply::NotAllowed));
            return effects;
        }
        match &operation {
            BackgroundOperation::SetStatus { message, .. } => {
                if !self.approved(&principal.owner) {
                    effects.push(reply(request, BackgroundReply::NotAllowed));
                } else if !self.ensure_run(&principal.owner) {
                    effects.push(reply(request, BackgroundReply::Busy));
                } else {
                    let run = self
                        .runs
                        .iter_mut()
                        .find(|r| r.owner == principal.owner)
                        .expect("run admitted");
                    run.background = true;
                    run.status =
                        message
                            .as_ref()
                            .filter(|m| !m.is_empty())
                            .map(|m| BackgroundStatus {
                                message: m.clone(),
                                reported_at_millis: self.now_millis,
                            });
                    effects.push(reply(request, BackgroundReply::StatusSet));
                }
                return effects;
            }
            BackgroundOperation::Cancel { request_handle, .. } => {
                if let Some(serial) = self.requests.iter().find(|r| r.scope.owner == principal.owner && matches!(&r.call, BackgroundOperation::RequestBackground { request_handle: h, .. } if h == request_handle)).map(|r| r.scope.serial) {
                    effects.extend(self.terminate(serial, Some(BackgroundReply::Cancelled)));
                }
                effects.push(reply(request, BackgroundReply::Cancelled));
                return effects;
            }
            _ => {}
        }
        let BackgroundOperation::RequestBackground {
            request_handle,
            autostart,
            commandline,
            dbus_activatable,
            ..
        } = &operation
        else {
            unreachable!()
        };
        if self.requests.len() >= MAX_RETAINED_REQUESTS || self.requests.iter().filter(|r| r.phase != RequestPhase::Finished).count() >= MAX_BACKGROUND_PENDING
            || self.requests.iter().any(|r| r.scope.request == request || (r.scope.owner.scope.relay == principal.owner.scope.relay && r.scope.owner.scope.sender == principal.owner.scope.sender && matches!(&r.call, BackgroundOperation::RequestBackground { request_handle: h, .. } if h == request_handle))) {
            effects.push(reply(request, BackgroundReply::Busy)); return effects;
        }
        let Some(serial) = self.next_serial.checked_add(1) else {
            effects.push(reply(request, BackgroundReply::Busy));
            return effects;
        };
        let Some(expires_millis) = issued_millis.checked_add(MAX_BACKGROUND_REQUEST_MILLIS) else {
            effects.push(reply(request, BackgroundReply::Busy));
            return effects;
        };
        if !self.ensure_run(&principal.owner) {
            effects.push(reply(request, BackgroundReply::Busy));
            return effects;
        }
        self.next_serial = serial;
        let recipe = if !dbus_activatable
            && commandline
                .as_ref()
                .is_none_or(|c| principal.default_commandline.as_ref() == Some(c))
        {
            principal.default_recipe.clone()
        } else {
            None
        };
        let saved = self.startup(&principal.owner.principal);
        let startup_allowed = *autostart
            && recipe
                .as_ref()
                .is_some_and(|r| saved.is_some_and(|s| s.enabled && s.recipe == *r));
        let startup_change = if *autostart {
            recipe.is_some() && !startup_allowed
        } else {
            saved.is_some_and(|s| s.enabled)
        };
        let permission = self.permission(&principal.owner.principal);
        let background = self.approved(&principal.owner);
        self.requests.push(RequestRecord {
            scope: BackgroundRequestScope {
                owner: principal.owner.clone(),
                request,
                serial,
            },
            call: operation,
            recipe,
            revision: self.preferences.revision,
            expires_millis,
            retire_millis: expires_millis.saturating_add(MAX_BACKGROUND_REQUEST_MILLIS),
            phase: RequestPhase::Prompt,
            reply_live: true,
        });
        if permission == BackgroundPermission::Block || (background && !startup_change) {
            effects.extend(self.finish_request(
                serial,
                background,
                startup_allowed && permission != BackgroundPermission::Block,
            ));
        }
        effects
    }

    pub fn decide(
        &mut self,
        scope: &BackgroundRequestScope,
        expected_revision: u64,
        decision: BackgroundDecision,
        write_id: PersistentWriteId,
        now_millis: u64,
    ) -> Vec<BackgroundEffect> {
        let mut effects = self.advance(now_millis);
        let Some(record) = self
            .requests
            .iter()
            .find(|r| r.scope == *scope && r.phase == RequestPhase::Prompt)
            .cloned()
        else {
            return effects;
        };
        if record.revision != expected_revision || expected_revision != self.preferences.revision {
            effects.extend(self.terminate(scope.serial, Some(BackgroundReply::Stale)));
            return effects;
        }
        let BackgroundOperation::RequestBackground {
            autostart: requested,
            ..
        } = &record.call
        else {
            unreachable!()
        };
        if decision.autostart
            && (!requested
                || record.recipe.is_none()
                || decision.permission == BackgroundDecisionPermission::RememberBlock)
        {
            return effects;
        }
        let background = matches!(
            decision.permission,
            BackgroundDecisionPermission::AllowOnce | BackgroundDecisionPermission::RememberAllow
        );
        let mut preferences = self.preferences.clone();
        let mut desired =
            self.preference(&scope.owner.principal)
                .cloned()
                .unwrap_or(BackgroundPreference {
                    principal: scope.owner.principal.clone(),
                    permission: BackgroundPermission::Ask,
                    startup: None,
                });
        match decision.permission {
            BackgroundDecisionPermission::RememberAllow => {
                desired.permission = BackgroundPermission::Allow
            }
            BackgroundDecisionPermission::RememberBlock => {
                desired.permission = BackgroundPermission::Block
            }
            _ => {}
        }
        if decision.autostart {
            desired.startup = Some(ManagedStartupEntry {
                principal: scope.owner.principal.clone(),
                recipe: record.recipe.clone().expect("eligible checked"),
                enabled: true,
            });
        } else if (!requested
            || record.recipe.is_some()
            || decision.permission == BackgroundDecisionPermission::RememberBlock)
            && desired.startup.is_some()
        {
            desired.startup.as_mut().unwrap().enabled = false;
        }
        let changed = self
            .preference(&scope.owner.principal)
            .is_some_and(|old| old != &desired)
            || (self.preference(&scope.owner.principal).is_none()
                && (desired.permission != BackgroundPermission::Ask || desired.startup.is_some()));
        if !changed {
            effects.extend(self.finish_request(scope.serial, background, decision.autostart));
            return effects;
        }
        if self.pending_write.is_some() || preferences.revision == u64::MAX {
            return effects;
        }
        if let Some(old) = preferences
            .records
            .iter_mut()
            .find(|p| p.principal == desired.principal)
        {
            *old = desired;
        } else if preferences.records.len() < MAX_BACKGROUND_PREFERENCES {
            preferences.records.push(desired);
        } else {
            effects.extend(self.terminate(scope.serial, Some(BackgroundReply::Busy)));
            return effects;
        }
        preferences.revision += 1;
        if preferences.validate().is_err() {
            return effects;
        }
        self.requests
            .iter_mut()
            .find(|r| r.scope == *scope)
            .unwrap()
            .phase = RequestPhase::Saving;
        self.pending_write = Some(PendingWrite {
            write: BackgroundWrite {
                id: write_id,
                expected_revision,
                preferences,
            },
            target: WriteTarget::Request {
                serial: scope.serial,
                background,
                autostart: decision.autostart,
            },
            submitted: false,
            reply_live: true,
        });
        effects.push(BackgroundEffect::PrepareWrite { id: write_id });
        effects
    }

    /// This is the cancellation/save commit boundary. Integration submits only
    /// a returned transaction. Afterwards cancellation suppresses grants/replies
    /// but never deletes either prior settings or a write that really committed.
    pub fn begin_write(&mut self, id: PersistentWriteId) -> Option<BackgroundWrite> {
        let pending = self.pending_write.as_mut()?;
        if pending.write.id != id || pending.submitted {
            return None;
        }
        pending.submitted = true;
        Some(pending.write.clone())
    }

    /// Pass Saved only after the receipt matches the full durable document, not just this subtree.
    pub fn write_result(
        &mut self,
        write: &BackgroundWrite,
        outcome: BackgroundWriteOutcome,
        now_millis: u64,
    ) -> Vec<BackgroundEffect> {
        let mut effects = self.advance(now_millis);
        let Some(pending) = self
            .pending_write
            .as_ref()
            .filter(|p| p.submitted && p.write == *write)
            .cloned()
        else {
            return effects;
        };
        if outcome == BackgroundWriteOutcome::Unconfirmed {
            // Keep the uncertain write lane fenced until an exact outcome is
            // reconciled. A late Saved may update settings, but cannot reply twice.
            if let WriteTarget::Request {
                serial, background, ..
            } = pending.target
            {
                effects.extend(self.finish_request(serial, background, false));
            } else if let WriteTarget::Settings { request, .. } = pending.target {
                if pending.reply_live {
                    effects.push(reply(request, BackgroundReply::Failed));
                }
            }
            self.pending_write.as_mut().unwrap().reply_live = false;
            effects.push(BackgroundEffect::PersistenceFailed { id: write.id });
            return effects;
        }
        self.pending_write = None;
        if outcome == BackgroundWriteOutcome::Saved {
            self.preferences = write.preferences.clone();
            for run in &mut self.runs {
                if self.preferences.records.iter().any(|p| {
                    p.principal == run.owner.principal
                        && p.permission == BackgroundPermission::Block
                }) {
                    run.background = false;
                    run.status = None;
                }
            }
            if let WriteTarget::Settings {
                principal,
                clear_runs: true,
                ..
            } = &pending.target
            {
                effects.extend(self.clear_principal_runs(principal));
            }
            let stale: Vec<_> = self
                .requests
                .iter()
                .filter(|r| {
                    r.phase == RequestPhase::Prompt && r.revision != self.preferences.revision
                })
                .map(|r| r.scope.serial)
                .collect();
            for serial in stale {
                effects.extend(self.terminate(serial, Some(BackgroundReply::Stale)));
            }
        } else {
            effects.push(BackgroundEffect::PersistenceFailed { id: write.id });
        }
        match pending.target {
            WriteTarget::Request {
                serial,
                background,
                autostart,
            } => effects.extend(self.finish_request(
                serial,
                background,
                autostart && outcome == BackgroundWriteOutcome::Saved,
            )),
            WriteTarget::Settings { request, .. } => {
                if pending.reply_live {
                    effects.push(reply(
                        request,
                        if outcome == BackgroundWriteOutcome::Saved {
                            BackgroundReply::Settings {
                                snapshot: self.snapshot(),
                            }
                        } else {
                            BackgroundReply::Failed
                        },
                    ));
                }
            }
        }
        effects
    }

    fn clear_principal_runs(&mut self, principal: &RegisteredPrincipalId) -> Vec<BackgroundEffect> {
        self.runs.retain(|r| &r.owner.principal != principal);
        let serials: Vec<_> = self
            .requests
            .iter()
            .filter(|r| &r.scope.owner.principal == principal && r.phase != RequestPhase::Finished)
            .map(|r| r.scope.serial)
            .collect();
        let mut effects = Vec::new();
        for serial in serials {
            effects.extend(self.terminate(serial, Some(BackgroundReply::NotAllowed)));
        }
        effects
    }

    /// At fence capacity, raise minimum_issued_millis to now+1 before dropping fences so queued
    /// pre-loss calls stay rejected.
    fn lose_scope(&mut self, scope: LossScope, now_millis: u64) -> Vec<BackgroundEffect> {
        let mut effects = self.advance(now_millis);
        if scope.validate().is_err() {
            return effects;
        }
        if !self.loss_fences.iter().any(|f| f.scope == scope) {
            if self.loss_fences.len() == MAX_LOSS_FENCES {
                self.minimum_issued_millis = self
                    .minimum_issued_millis
                    .max(self.now_millis.saturating_add(1));
                self.loss_fences.clear();
            }
            let expires_millis = self.now_millis.saturating_add(LOSS_FENCE_MILLIS);
            if expires_millis > self.now_millis {
                self.loss_fences.push(LossFence {
                    scope: scope.clone(),
                    expires_millis,
                });
            }
        }
        self.runs.retain(|r| !scope.contains(&r.owner));
        let serials: Vec<_> = self
            .requests
            .iter()
            .filter(|r| scope.contains(&r.scope.owner))
            .map(|r| r.scope.serial)
            .collect();
        for serial in serials {
            effects.extend(self.terminate(serial, Some(BackgroundReply::Cancelled)));
        }
        effects
    }

    /// Authenticate the retained helper first; no delegated caller is needed.
    /// Cleanup remains valid after a long delay and never grants or writes.
    pub fn owner_lost(
        &mut self,
        relay: BackgroundProcessIdentity,
        sender: &str,
        now_millis: u64,
    ) -> Vec<BackgroundEffect> {
        self.lose_scope(
            LossScope::Sender {
                relay,
                sender: sender.into(),
            },
            now_millis,
        )
    }

    #[cfg(test)]
    fn relay_lost(
        &mut self,
        relay: BackgroundProcessIdentity,
        now_millis: u64,
    ) -> Vec<BackgroundEffect> {
        self.lose_scope(LossScope::Relay { relay }, now_millis)
    }

    pub fn application_instance_lost(
        &mut self,
        application_instance: DesktopApplicationInstance,
        now_millis: u64,
    ) -> Vec<BackgroundEffect> {
        self.lose_scope(
            LossScope::ApplicationInstance {
                application_instance,
            },
            now_millis,
        )
    }

    /// Handles are never reused within a helper incarnation, so withdrawal needs no issue
    /// timestamp.
    pub fn cancel_from_relay(
        &mut self,
        request: u64,
        relay: BackgroundProcessIdentity,
        sender: &str,
        request_handle: &str,
        now_millis: u64,
    ) -> Vec<BackgroundEffect> {
        let mut effects = self.advance(now_millis);
        let envelope = BackgroundRequest {
            service: BACKGROUND_SERVICE.into(),
            version: BACKGROUND_VERSION,
            issued_at_millis: None,
            operation: BackgroundOperation::Cancel {
                sender: sender.into(),
                request_handle: request_handle.into(),
            },
        };
        if relay.validate().is_err() || envelope.validate().is_err() {
            effects.push(reply(request, BackgroundReply::Invalid));
            return effects;
        }
        let serials: Vec<_> = self.requests.iter().filter(|r| r.scope.owner.scope.relay == relay && r.scope.owner.scope.sender == sender
            && matches!(&r.call, BackgroundOperation::RequestBackground { request_handle: h, .. } if h == request_handle)).map(|r| r.scope.serial).collect();
        for serial in serials {
            effects.extend(self.terminate(serial, Some(BackgroundReply::Cancelled)));
        }
        effects.push(reply(request, BackgroundReply::Cancelled));
        effects
    }

    pub fn settings(
        &mut self,
        call: BackgroundSettingsCall,
        operation: BackgroundSettingsOperation,
        confirmation: Option<&LocalBackgroundConfirmation>,
        default_recipe: Option<RegisteredStartupRecipe>,
        write_id: PersistentWriteId,
        now_millis: u64,
    ) -> Vec<BackgroundEffect> {
        let mut effects = self.advance(now_millis);
        let request = call.request;
        if request == 0 {
            effects.push(reply(request, BackgroundReply::Invalid));
            return effects;
        }
        let Some(expires_millis) = call
            .admitted_millis
            .checked_add(MAX_BACKGROUND_REQUEST_MILLIS)
        else {
            effects.push(reply(request, BackgroundReply::Expired));
            return effects;
        };
        if call.admitted_millis > self.now_millis || expires_millis <= self.now_millis {
            effects.push(reply(request, BackgroundReply::Expired));
            return effects;
        }
        let Some((principal, revision)) = operation.target() else {
            effects.push(reply(
                request,
                BackgroundReply::Settings {
                    snapshot: self.snapshot(),
                },
            ));
            return effects;
        };
        if !confirmation.is_some_and(|c| c.0 == operation) {
            effects.push(reply(request, BackgroundReply::NotAllowed));
            return effects;
        }
        if revision != self.preferences.revision {
            effects.push(reply(request, BackgroundReply::Stale));
            return effects;
        }
        if self.pending_write.is_some() || revision == u64::MAX {
            effects.push(reply(request, BackgroundReply::Busy));
            return effects;
        }
        let mut preferences = self.preferences.clone();
        let mut desired = self
            .preference(principal)
            .cloned()
            .unwrap_or(BackgroundPreference {
                principal: principal.clone(),
                permission: BackgroundPermission::Ask,
                startup: None,
            });
        let clear_runs = matches!(
            operation,
            BackgroundSettingsOperation::Revoke { .. } | BackgroundSettingsOperation::Forget { .. }
        );
        match &operation {
            BackgroundSettingsOperation::Revoke { .. } => {
                desired.permission = BackgroundPermission::Block;
                if let Some(startup) = &mut desired.startup {
                    startup.enabled = false;
                }
            }
            BackgroundSettingsOperation::Forget { .. } => {
                preferences.records.retain(|p| &p.principal != principal);
            }
            BackgroundSettingsOperation::RemoveStartup { .. } => {
                desired.startup = None;
            }
            BackgroundSettingsOperation::SetStartup { enabled, .. } => {
                if *enabled {
                    let Some(recipe) = default_recipe
                        .filter(|r| r.application_id == *principal && r.validate().is_ok())
                    else {
                        effects.push(reply(request, BackgroundReply::NotAllowed));
                        return effects;
                    };
                    if desired.permission == BackgroundPermission::Block {
                        effects.push(reply(request, BackgroundReply::NotAllowed));
                        return effects;
                    }
                    desired.startup = Some(ManagedStartupEntry {
                        principal: principal.clone(),
                        recipe,
                        enabled: true,
                    });
                } else if let Some(startup) = &mut desired.startup {
                    startup.enabled = false;
                }
            }
            BackgroundSettingsOperation::Snapshot => unreachable!(),
        }
        if !matches!(operation, BackgroundSettingsOperation::Forget { .. }) {
            if let Some(old) = preferences
                .records
                .iter_mut()
                .find(|p| p.principal == desired.principal)
            {
                *old = desired;
            } else if desired.permission != BackgroundPermission::Ask || desired.startup.is_some() {
                if preferences.records.len() == MAX_BACKGROUND_PREFERENCES {
                    effects.push(reply(request, BackgroundReply::Busy));
                    return effects;
                }
                preferences.records.push(desired);
            }
        }
        if preferences == self.preferences {
            if clear_runs {
                effects.extend(self.clear_principal_runs(principal));
            }
            effects.push(reply(
                request,
                BackgroundReply::Settings {
                    snapshot: self.snapshot(),
                },
            ));
            return effects;
        }
        preferences.revision += 1;
        if preferences.validate().is_err() {
            effects.push(reply(request, BackgroundReply::Invalid));
            return effects;
        }
        self.pending_write = Some(PendingWrite {
            write: BackgroundWrite {
                id: write_id,
                expected_revision: revision,
                preferences,
            },
            target: WriteTarget::Settings {
                request,
                principal: principal.clone(),
                clear_runs,
                expires_millis,
            },
            submitted: false,
            reply_live: true,
        });
        effects.push(BackgroundEffect::PrepareWrite { id: write_id });
        effects
    }

    pub fn validate(&self) -> Result<(), BackgroundValidationError> {
        self.snapshot().validate()?;
        let check = |ok: bool| {
            if ok {
                Ok(())
            } else {
                Err(BackgroundValidationError)
            }
        };
        check(
            self.requests.len() <= MAX_RETAINED_REQUESTS
                && self.loss_fences.len() <= MAX_LOSS_FENCES
                && self
                    .requests
                    .iter()
                    .filter(|r| r.phase != RequestPhase::Finished)
                    .count()
                    <= MAX_BACKGROUND_PENDING,
        )?;
        let mut serials = BTreeSet::new();
        let mut services = BTreeSet::new();
        let mut handles = BTreeSet::new();
        for record in &self.requests {
            record.scope.owner.validate()?;
            let envelope = BackgroundRequest {
                service: BACKGROUND_SERVICE.into(),
                version: BACKGROUND_VERSION,
                issued_at_millis: Some(0),
                operation: record.call.clone(),
            };
            envelope.validate()?;
            let BackgroundOperation::RequestBackground {
                sender,
                request_handle,
                ..
            } = &record.call
            else {
                return Err(BackgroundValidationError);
            };
            check(
                *sender == record.scope.owner.scope.sender
                    && record.scope.request != 0
                    && record.scope.serial != 0
                    && record.scope.serial <= self.next_serial
                    && serials.insert(record.scope.serial)
                    && services.insert(record.scope.request)
                    && handles.insert((record.scope.owner.scope.relay, sender, request_handle))
                    && record.expires_millis <= record.retire_millis
                    && record.revision <= self.preferences.revision
                    && (record.phase == RequestPhase::Finished
                        || (record.reply_live
                            && record.expires_millis > self.now_millis
                            && !self.fenced(&record.scope.owner))),
            )?;
            if let Some(recipe) = &record.recipe {
                recipe.validate()?;
                check(recipe.application_id == record.scope.owner.principal)?;
            }
        }
        for fence in &self.loss_fences {
            fence.scope.validate()?;
            check(
                fence.expires_millis > self.now_millis
                    && fence.expires_millis - self.now_millis <= LOSS_FENCE_MILLIS,
            )?;
        }
        for run in &self.runs {
            check(
                !self.fenced(&run.owner)
                    && (run.background || run.status.is_none())
                    && (self.permission(&run.owner.principal) != BackgroundPermission::Block
                        || !run.background),
            )?;
        }
        if let Some(pending) = &self.pending_write {
            pending.write.preferences.validate()?;
            check(
                pending.write.expected_revision == self.preferences.revision
                    && self.preferences.revision.checked_add(1)
                        == Some(pending.write.preferences.revision),
            )?;
            if let WriteTarget::Request { serial, .. } = &pending.target {
                check(
                    pending.submitted
                        || self.requests.iter().any(|r| {
                            r.scope.serial == *serial
                                && r.phase == RequestPhase::Saving
                                && r.reply_live
                        }),
                )?;
            }
            if let WriteTarget::Settings {
                request,
                expires_millis,
                ..
            } = &pending.target
            {
                check(
                    *request != 0
                        && (!pending.reply_live
                            || (*expires_millis > self.now_millis
                                && *expires_millis - self.now_millis
                                    <= MAX_BACKGROUND_REQUEST_MILLIS)),
                )?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> RegisteredPrincipalId {
        RegisteredPrincipalId::new("example.app").unwrap()
    }
    fn write_id(n: u64) -> PersistentWriteId {
        serde_json::from_str(&format!("\"{n:032x}\"")).unwrap()
    }
    fn recipe() -> RegisteredStartupRecipe {
        RegisteredStartupRecipe::new(id(), "a".repeat(64)).unwrap()
    }
    fn principal(serial: u64, relay: u32, sender: &str) -> VerifiedRegisteredPrincipal {
        VerifiedRegisteredPrincipal::from_attestation(
            Some(id()),
            Some(DesktopApplicationInstance::Launch { serial }),
            BackgroundCallerScope {
                relay: BackgroundProcessIdentity {
                    pid: relay,
                    start_ticks: 100,
                },
                caller: BackgroundProcessIdentity {
                    pid: 200 + serial as u32,
                    start_ticks: 120,
                },
                sender: sender.into(),
            },
            Some(recipe()),
            Some(vec!["/approved/program".into()]),
        )
        .unwrap()
    }
    fn call(sender: &str, handle: &str, autostart: bool) -> BackgroundOperation {
        BackgroundOperation::RequestBackground {
            sender: sender.into(),
            request_handle: handle.into(),
            parent_window: String::new(),
            reason: Some("Keep a task available".into()),
            autostart,
            commandline: None,
            dbus_activatable: false,
        }
    }
    fn once() -> BackgroundDecision {
        BackgroundDecision {
            permission: BackgroundDecisionPermission::AllowOnce,
            autostart: false,
        }
    }
    fn answer(effects: &[BackgroundEffect], request: u64) -> Option<&BackgroundReply> {
        effects.iter().find_map(|e| match e {
            BackgroundEffect::Reply { request: r, reply } if *r == request => Some(reply),
            _ => None,
        })
    }
    fn consent(model: &mut BackgroundAuthority, p: &VerifiedRegisteredPrincipal, request: u64) {
        assert!(model
            .request(
                request,
                Some(p),
                call(&p.owner.scope.sender, &format!("/request/{request}"), false),
                0,
                0
            )
            .is_empty());
        let prompt = model
            .prompts()
            .into_iter()
            .find(|p| p.scope.request == request)
            .unwrap();
        assert_eq!(
            answer(
                &model.decide(&prompt.scope, prompt.revision, once(), write_id(request), 1),
                request
            ),
            Some(&BackgroundReply::Background {
                background: true,
                autostart: false
            })
        );
    }
    fn enabled_preferences() -> BackgroundPreferences {
        BackgroundPreferences {
            revision: 4,
            records: vec![BackgroundPreference {
                principal: id(),
                permission: BackgroundPermission::Allow,
                startup: Some(ManagedStartupEntry {
                    principal: id(),
                    recipe: recipe(),
                    enabled: true,
                }),
            }],
        }
    }

    #[test]
    fn unverified_and_process_principals_never_get_a_fallback_prompt() {
        let mut model = BackgroundAuthority::default();
        assert_eq!(
            answer(
                &model.request(1, None, call(":1.2", "/request/1", false), 0, 0),
                1
            ),
            Some(&BackgroundReply::NotAllowed)
        );
        assert!(model.prompts().is_empty());
        let p = principal(1, 5, ":1.2");
        assert!(VerifiedRegisteredPrincipal::from_attestation(
            None,
            Some(p.owner.application_instance),
            p.owner.scope.clone(),
            None,
            None
        )
        .is_none());
        assert!(VerifiedRegisteredPrincipal::from_attestation(
            Some(id()),
            Some(DesktopApplicationInstance::Process {
                pid: 1,
                start_ticks: 2
            }),
            p.owner.scope.clone(),
            None,
            None
        )
        .is_none());
    }

    #[test]
    fn fresh_consent_is_per_exact_run_and_settings_lists_owners_without_preferences() {
        let mut model = BackgroundAuthority::default();
        let p = principal(1, 5, ":1.2");
        consent(&mut model, &p, 1);
        assert!(model.preferences.records.is_empty());
        assert!(model.snapshot().owners[0].background);
        let other = principal(2, 5, ":1.3");
        assert!(model
            .request(2, Some(&other), call(":1.3", "/request/2", false), 2, 2)
            .is_empty());
        assert_eq!(model.prompts().len(), 1);
        assert!(!model.snapshot().owners[1].background);
        assert!(model.validate().is_ok());
    }

    #[test]
    fn status_is_unicode_bounded_reported_text_and_clears_without_liveness() {
        let mut model = BackgroundAuthority::default();
        let p = principal(1, 5, ":1.2");
        consent(&mut model, &p, 1);
        let text = "🦀".repeat(96);
        let op = BackgroundOperation::SetStatus {
            sender: ":1.2".into(),
            message: Some(text.clone()),
        };
        assert_eq!(
            answer(&model.request(2, Some(&p), op, 500, 500), 2),
            Some(&BackgroundReply::StatusSet)
        );
        assert_eq!(
            model.snapshot().owners[0].status,
            Some(BackgroundStatus {
                message: text,
                reported_at_millis: 500
            })
        );
        let op = BackgroundOperation::SetStatus {
            sender: ":1.2".into(),
            message: Some("🦀".repeat(97)),
        };
        assert_eq!(
            answer(&model.request(3, Some(&p), op, 501, 501), 3),
            Some(&BackgroundReply::Invalid)
        );
        assert!(model.snapshot().owners[0].status.is_some());
        assert_eq!(
            answer(
                &model.request(
                    4,
                    Some(&p),
                    BackgroundOperation::SetStatus {
                        sender: ":1.2".into(),
                        message: None
                    },
                    502,
                    502
                ),
                4
            ),
            Some(&BackgroundReply::StatusSet)
        );
        assert!(model.snapshot().owners[0].status.is_none());
    }

    #[test]
    fn owner_loss_is_helper_incarnation_and_sender_scoped_even_without_principal() {
        let mut model = BackgroundAuthority::default();
        let p = principal(1, 5, ":1.2");
        let other_bus = principal(2, 6, ":1.2");
        consent(&mut model, &p, 1);
        consent(&mut model, &other_bus, 2);
        model.owner_lost(
            BackgroundProcessIdentity {
                pid: 5,
                start_ticks: 99,
            },
            ":1.2",
            0,
        );
        assert_eq!(model.snapshot().owners.len(), 2);
        model.owner_lost(p.owner.scope.relay, ":1.2", 0);
        assert_eq!(model.snapshot().owners.len(), 1);
        assert_eq!(model.snapshot().owners[0].owner, other_bus.owner);
        assert_eq!(
            answer(
                &model.request(3, Some(&p), call(":1.2", "/new", false), 3, 3),
                3
            ),
            Some(&BackgroundReply::NotAllowed)
        );
        assert!(model.validate().is_ok());
    }

    #[test]
    fn caller_birth_sender_and_instance_all_scope_cancellation_and_status() {
        let mut model = BackgroundAuthority::default();
        let p = principal(1, 5, ":1.2");
        consent(&mut model, &p, 1);
        let mut changed = p.clone();
        changed.owner.scope.caller.start_ticks += 1;
        let status = BackgroundOperation::SetStatus {
            sender: ":1.2".into(),
            message: Some("Working".into()),
        };
        assert_eq!(
            answer(&model.request(2, Some(&changed), status, 1, 1), 2),
            Some(&BackgroundReply::NotAllowed)
        );
        let op = call(":1.9", "/forged", false);
        assert_eq!(
            answer(&model.request(3, Some(&p), op, 1, 1), 3),
            Some(&BackgroundReply::NotAllowed)
        );
        let mut changed_instance = p.clone();
        changed_instance.owner.application_instance =
            DesktopApplicationInstance::Launch { serial: 2 };
        model.request(
            4,
            Some(&changed_instance),
            call(":1.2", "/same-handle", false),
            1,
            1,
        );
        model.request(
            5,
            Some(&p),
            BackgroundOperation::Cancel {
                sender: ":1.2".into(),
                request_handle: "/same-handle".into(),
            },
            1,
            1,
        );
        assert_eq!(model.prompts().len(), 1);
    }

    #[test]
    fn custom_command_and_dbus_refuse_only_autostart() {
        for dbus in [false, true] {
            let mut model = BackgroundAuthority::default();
            let p = principal(1, 5, ":1.2");
            let mut op = call(":1.2", "/custom", true);
            if let BackgroundOperation::RequestBackground {
                commandline,
                dbus_activatable,
                ..
            } = &mut op
            {
                *commandline = Some(vec!["/other/program".into()]);
                *dbus_activatable = dbus;
            }
            model.request(1, Some(&p), op, 0, 0);
            let prompt = model.prompts().pop().unwrap();
            assert!(!prompt.startup_available);
            assert_eq!(
                answer(&model.decide(&prompt.scope, 0, once(), write_id(1), 1), 1),
                Some(&BackgroundReply::Background {
                    background: true,
                    autostart: false
                })
            );
            assert!(model.pending_write().is_none());
        }
    }

    #[test]
    fn startup_success_requires_exact_submitted_write_receipt() {
        let mut model = BackgroundAuthority::default();
        let p = principal(1, 5, ":1.2");
        let mut op = call(":1.2", "/default", true);
        if let BackgroundOperation::RequestBackground { commandline, .. } = &mut op {
            *commandline = p.default_commandline.clone();
        }
        model.request(1, Some(&p), op, 0, 0);
        let prompt = model.prompts().pop().unwrap();
        let decision = BackgroundDecision {
            autostart: true,
            ..once()
        };
        let effects = model.decide(&prompt.scope, 0, decision, write_id(1), 1);
        assert_eq!(
            effects,
            vec![BackgroundEffect::PrepareWrite { id: write_id(1) }]
        );
        assert!(model.preferences.records.is_empty());
        let prepared = model.pending_write().unwrap().clone();
        assert!(model
            .write_result(&prepared, BackgroundWriteOutcome::Saved, 1)
            .is_empty());
        let exact = model.begin_write(write_id(1)).unwrap();
        let mut mismatch = exact.clone();
        mismatch.preferences.records[0]
            .startup
            .as_mut()
            .unwrap()
            .enabled = false;
        assert!(model
            .write_result(&mismatch, BackgroundWriteOutcome::Saved, 2)
            .is_empty());
        assert!(model.preferences.records.is_empty());
        assert_eq!(
            answer(
                &model.write_result(&exact, BackgroundWriteOutcome::Saved, 3),
                1
            ),
            Some(&BackgroundReply::Background {
                background: true,
                autostart: true
            })
        );
        assert!(model
            .write_result(&exact, BackgroundWriteOutcome::Saved, 3)
            .is_empty());
        assert!(model.validate().is_ok());
    }

    #[test]
    fn startup_false_prompts_before_disabling_only_the_owned_entry() {
        let mut model = BackgroundAuthority::new(enabled_preferences()).unwrap();
        let p = principal(1, 5, ":1.2");
        assert!(model
            .request(1, Some(&p), call(":1.2", "/disable", false), 0, 0)
            .is_empty());
        let prompt = model.prompts().pop().unwrap();
        assert!(prompt.startup_will_disable);
        model.decide(&prompt.scope, 4, once(), write_id(1), 1);
        assert!(
            model.preferences.records[0]
                .startup
                .as_ref()
                .unwrap()
                .enabled
        );
        let write = model.begin_write(write_id(1)).unwrap();
        model.write_result(&write, BackgroundWriteOutcome::Saved, 2);
        assert!(
            !model.preferences.records[0]
                .startup
                .as_ref()
                .unwrap()
                .enabled
        );
        assert_eq!(
            model.preferences.records[0].permission,
            BackgroundPermission::Allow
        );
    }

    #[test]
    fn cancel_before_submission_discards_prepared_effect_without_reverting_prior_settings() {
        let original = enabled_preferences();
        let mut model = BackgroundAuthority::new(original.clone()).unwrap();
        let p = principal(1, 5, ":1.2");
        model.request(1, Some(&p), call(":1.2", "/disable", false), 0, 0);
        let prompt = model.prompts().pop().unwrap();
        model.decide(&prompt.scope, 4, once(), write_id(1), 1);
        let effects = model.request(
            2,
            Some(&p),
            BackgroundOperation::Cancel {
                sender: ":1.2".into(),
                request_handle: "/disable".into(),
            },
            2,
            2,
        );
        assert_eq!(answer(&effects, 1), Some(&BackgroundReply::Cancelled));
        assert!(model.begin_write(write_id(1)).is_none());
        assert_eq!(model.preferences, original);
        assert!(model.validate().is_ok());
    }

    #[test]
    fn cancel_after_submission_preserves_real_commit_but_never_grants_or_replies_late() {
        let mut model = BackgroundAuthority::new(enabled_preferences()).unwrap();
        let p = principal(1, 5, ":1.2");
        model.request(1, Some(&p), call(":1.2", "/disable", false), 0, 0);
        let prompt = model.prompts().pop().unwrap();
        model.decide(&prompt.scope, 4, once(), write_id(1), 1);
        let write = model.begin_write(write_id(1)).unwrap();
        model.request(
            2,
            Some(&p),
            BackgroundOperation::Cancel {
                sender: ":1.2".into(),
                request_handle: "/disable".into(),
            },
            2,
            2,
        );
        assert!(model
            .write_result(&write, BackgroundWriteOutcome::Saved, 3)
            .is_empty());
        assert_eq!(model.preferences.revision, 5);
        assert!(
            !model.preferences.records[0]
                .startup
                .as_ref()
                .unwrap()
                .enabled
        );
        assert!(!model.runs[0].background);
        assert!(model.validate().is_ok());
    }

    #[test]
    fn expiry_and_owner_loss_fence_decisions_and_submitted_completions() {
        for lost in [false, true] {
            let mut model = BackgroundAuthority::default();
            let p = principal(1, 5, ":1.2");
            model.request(1, Some(&p), call(":1.2", "/enable", true), 0, 0);
            let prompt = model.prompts().pop().unwrap();
            model.decide(
                &prompt.scope,
                0,
                BackgroundDecision {
                    autostart: true,
                    ..once()
                },
                write_id(1),
                1,
            );
            let write = model.begin_write(write_id(1)).unwrap();
            if lost {
                model.owner_lost(p.owner.scope.relay, ":1.2", 0);
            } else {
                assert_eq!(
                    answer(&model.advance(MAX_BACKGROUND_REQUEST_MILLIS), 1),
                    Some(&BackgroundReply::Expired)
                );
            }
            assert!(model
                .decide(
                    &prompt.scope,
                    0,
                    once(),
                    write_id(2),
                    MAX_BACKGROUND_REQUEST_MILLIS
                )
                .is_empty());
            assert!(model
                .write_result(
                    &write,
                    BackgroundWriteOutcome::Saved,
                    MAX_BACKGROUND_REQUEST_MILLIS + 1
                )
                .is_empty());
            assert!(
                model.preferences.records[0]
                    .startup
                    .as_ref()
                    .unwrap()
                    .enabled
            );
            assert!(model.runs.iter().all(|r| !r.background));
            assert!(model.validate().is_ok());
        }
    }

    #[test]
    fn failed_or_uncertain_persistence_never_reports_autostart_success() {
        for outcome in [
            BackgroundWriteOutcome::Failed,
            BackgroundWriteOutcome::Unconfirmed,
        ] {
            let mut model = BackgroundAuthority::default();
            let p = principal(1, 5, ":1.2");
            model.request(1, Some(&p), call(":1.2", "/enable", true), 0, 0);
            let prompt = model.prompts().pop().unwrap();
            model.decide(
                &prompt.scope,
                0,
                BackgroundDecision {
                    autostart: true,
                    permission: BackgroundDecisionPermission::RememberAllow,
                },
                write_id(1),
                1,
            );
            let write = model.begin_write(write_id(1)).unwrap();
            assert_eq!(
                answer(&model.write_result(&write, outcome, 2), 1),
                Some(&BackgroundReply::Background {
                    background: true,
                    autostart: false
                })
            );
            assert!(model.preferences.records.is_empty());
            if outcome == BackgroundWriteOutcome::Unconfirmed {
                assert!(model.pending_write().is_some());
                assert!(model
                    .write_result(&write, BackgroundWriteOutcome::Saved, 3)
                    .is_empty());
                assert_eq!(
                    model.preferences.records[0].permission,
                    BackgroundPermission::Allow
                );
            }
            assert!(model.validate().is_ok());
        }
    }

    #[test]
    fn settings_require_exact_local_confirmation_and_revision_before_write() {
        let mut model = BackgroundAuthority::new(enabled_preferences()).unwrap();
        let op = BackgroundSettingsOperation::Revoke {
            principal: id(),
            expected_revision: 4,
        };
        assert_eq!(
            answer(
                &model.settings(
                    BackgroundSettingsCall {
                        request: 1,
                        admitted_millis: 0
                    },
                    op.clone(),
                    None,
                    None,
                    write_id(1),
                    0
                ),
                1
            ),
            Some(&BackgroundReply::NotAllowed)
        );
        let other =
            LocalBackgroundConfirmation::confirmed_locally(BackgroundSettingsOperation::Forget {
                principal: id(),
                expected_revision: 4,
            });
        assert_eq!(
            answer(
                &model.settings(
                    BackgroundSettingsCall {
                        request: 2,
                        admitted_millis: 0
                    },
                    op.clone(),
                    Some(&other),
                    None,
                    write_id(2),
                    0
                ),
                2
            ),
            Some(&BackgroundReply::NotAllowed)
        );
        let stale = BackgroundSettingsOperation::Revoke {
            principal: id(),
            expected_revision: 3,
        };
        let confirmation = LocalBackgroundConfirmation::confirmed_locally(stale.clone());
        assert_eq!(
            answer(
                &model.settings(
                    BackgroundSettingsCall {
                        request: 3,
                        admitted_millis: 0
                    },
                    stale,
                    Some(&confirmation),
                    None,
                    write_id(3),
                    0
                ),
                3
            ),
            Some(&BackgroundReply::Stale)
        );
        assert!(model.pending_write().is_none());
    }

    #[test]
    fn helper_cancel_after_caller_exit_cannot_cross_helper_or_sender() {
        let mut model = BackgroundAuthority::default();
        let p = principal(1, 5, ":1.2");
        model.request(1, Some(&p), call(":1.2", "/pending", false), 0, 0);
        model.cancel_from_relay(
            2,
            BackgroundProcessIdentity {
                pid: 6,
                start_ticks: 100,
            },
            ":1.2",
            "/pending",
            1,
        );
        model.cancel_from_relay(3, p.owner.scope.relay, ":1.3", "/pending", 1);
        assert_eq!(model.prompts().len(), 1);
        assert_eq!(
            answer(
                &model.cancel_from_relay(4, p.owner.scope.relay, ":1.2", "/pending", 2),
                1
            ),
            Some(&BackgroundReply::Cancelled)
        );
        assert!(model.prompts().is_empty());
        assert!(model.preferences.records.is_empty());
        assert!(model.validate().is_ok());
    }

    #[test]
    fn settings_can_create_owned_startup_after_local_choice_without_background_grant() {
        let mut model = BackgroundAuthority::default();
        let op = BackgroundSettingsOperation::SetStartup {
            principal: id(),
            expected_revision: 0,
            enabled: true,
        };
        let local = LocalBackgroundConfirmation::confirmed_locally(op.clone());
        model.settings(
            BackgroundSettingsCall {
                request: 1,
                admitted_millis: 0,
            },
            op,
            Some(&local),
            Some(recipe()),
            write_id(1),
            0,
        );
        let write = model.begin_write(write_id(1)).unwrap();
        model.write_result(&write, BackgroundWriteOutcome::Saved, 1);
        assert_eq!(
            model.preferences.records[0].permission,
            BackgroundPermission::Ask
        );
        assert!(
            model.preferences.records[0]
                .startup
                .as_ref()
                .unwrap()
                .enabled
        );
        assert!(model.snapshot().owners.is_empty());
        assert!(model.validate().is_ok());
    }

    #[test]
    fn uncertain_settings_receipt_is_fenced_and_never_answers_twice() {
        let mut model = BackgroundAuthority::new(enabled_preferences()).unwrap();
        let op = BackgroundSettingsOperation::Revoke {
            principal: id(),
            expected_revision: 4,
        };
        let local = LocalBackgroundConfirmation::confirmed_locally(op.clone());
        model.settings(
            BackgroundSettingsCall {
                request: 1,
                admitted_millis: 0,
            },
            op,
            Some(&local),
            None,
            write_id(1),
            0,
        );
        let write = model.begin_write(write_id(1)).unwrap();
        assert_eq!(
            answer(
                &model.write_result(&write, BackgroundWriteOutcome::Unconfirmed, 1),
                1
            ),
            Some(&BackgroundReply::Failed)
        );
        let op = BackgroundSettingsOperation::Forget {
            principal: id(),
            expected_revision: 4,
        };
        let local = LocalBackgroundConfirmation::confirmed_locally(op.clone());
        assert_eq!(
            answer(
                &model.settings(
                    BackgroundSettingsCall {
                        request: 2,
                        admitted_millis: 0
                    },
                    op,
                    Some(&local),
                    None,
                    write_id(2),
                    2
                ),
                2
            ),
            Some(&BackgroundReply::Busy)
        );
        assert!(model
            .write_result(&write, BackgroundWriteOutcome::Saved, 3)
            .is_empty());
        assert_eq!(
            model.preferences.records[0].permission,
            BackgroundPermission::Block
        );
        assert!(model.validate().is_ok());
    }

    #[test]
    fn settings_revoke_blocks_status_disables_only_owned_startup_and_invalidates_other_prompts() {
        let mut model = BackgroundAuthority::new(enabled_preferences()).unwrap();
        let p = principal(1, 5, ":1.2");
        model.request(
            1,
            Some(&p),
            BackgroundOperation::SetStatus {
                sender: ":1.2".into(),
                message: Some("Working".into()),
            },
            0,
            0,
        );
        model.request(4, Some(&p), call(":1.2", "/pending-disable", false), 0, 0);
        assert_eq!(model.prompts().len(), 1);
        let op = BackgroundSettingsOperation::Revoke {
            principal: id(),
            expected_revision: 4,
        };
        let local = LocalBackgroundConfirmation::confirmed_locally(op.clone());
        model.settings(
            BackgroundSettingsCall {
                request: 2,
                admitted_millis: 0,
            },
            op,
            Some(&local),
            None,
            write_id(1),
            0,
        );
        let write = model.begin_write(write_id(1)).unwrap();
        assert_eq!(
            answer(
                &model.write_result(&write, BackgroundWriteOutcome::Saved, 1),
                4
            ),
            Some(&BackgroundReply::NotAllowed)
        );
        assert!(model.snapshot().owners.is_empty());
        assert_eq!(
            model.preferences.records[0].permission,
            BackgroundPermission::Block
        );
        assert!(
            !model.preferences.records[0]
                .startup
                .as_ref()
                .unwrap()
                .enabled
        );
        assert_eq!(
            answer(
                &model.request(3, Some(&p), call(":1.2", "/again", true), 2, 2),
                3
            ),
            Some(&BackgroundReply::Background {
                background: false,
                autostart: false
            })
        );
        assert!(model.prompts().is_empty());
        assert!(model.validate().is_ok());
    }

    #[test]
    fn remembered_block_disables_owned_startup_and_future_run_approval() {
        let mut preferences = enabled_preferences();
        preferences.records[0].permission = BackgroundPermission::Ask;
        let mut model = BackgroundAuthority::new(preferences).unwrap();
        let p = principal(1, 5, ":1.2");
        model.request(1, Some(&p), call(":1.2", "/block", false), 0, 0);
        let prompt = model.prompts().pop().unwrap();
        model.decide(
            &prompt.scope,
            4,
            BackgroundDecision {
                permission: BackgroundDecisionPermission::RememberBlock,
                autostart: false,
            },
            write_id(1),
            1,
        );
        let write = model.begin_write(write_id(1)).unwrap();
        assert_eq!(
            answer(
                &model.write_result(&write, BackgroundWriteOutcome::Saved, 2),
                1
            ),
            Some(&BackgroundReply::Background {
                background: false,
                autostart: false
            })
        );
        let next = principal(2, 5, ":1.3");
        assert_eq!(
            answer(
                &model.request(2, Some(&next), call(":1.3", "/future", true), 3, 3),
                2
            ),
            Some(&BackgroundReply::Background {
                background: false,
                autostart: false
            })
        );
        assert!(
            !model.preferences.records[0]
                .startup
                .as_ref()
                .unwrap()
                .enabled
        );
        assert!(model.validate().is_ok());
    }

    #[test]
    fn remove_startup_keeps_permission_while_forget_returns_to_fresh_consent() {
        let mut model = BackgroundAuthority::new(enabled_preferences()).unwrap();
        let op = BackgroundSettingsOperation::RemoveStartup {
            principal: id(),
            expected_revision: 4,
        };
        let local = LocalBackgroundConfirmation::confirmed_locally(op.clone());
        model.settings(
            BackgroundSettingsCall {
                request: 1,
                admitted_millis: 0,
            },
            op,
            Some(&local),
            None,
            write_id(1),
            0,
        );
        let write = model.begin_write(write_id(1)).unwrap();
        model.write_result(&write, BackgroundWriteOutcome::Saved, 1);
        assert_eq!(
            model.preferences.records[0].permission,
            BackgroundPermission::Allow
        );
        assert!(model.preferences.records[0].startup.is_none());
        let op = BackgroundSettingsOperation::Forget {
            principal: id(),
            expected_revision: 5,
        };
        let local = LocalBackgroundConfirmation::confirmed_locally(op.clone());
        model.settings(
            BackgroundSettingsCall {
                request: 2,
                admitted_millis: 0,
            },
            op,
            Some(&local),
            None,
            write_id(2),
            2,
        );
        let write = model.begin_write(write_id(2)).unwrap();
        model.write_result(&write, BackgroundWriteOutcome::Saved, 3);
        assert!(model.preferences.records.is_empty());
        let p = principal(1, 5, ":1.2");
        assert!(model
            .request(3, Some(&p), call(":1.2", "/fresh", false), 4, 4)
            .is_empty());
        assert_eq!(model.prompts().len(), 1);
    }

    #[test]
    fn prompt_revision_changes_and_handle_reuse_cannot_redeem_stale_consent() {
        let mut model = BackgroundAuthority::default();
        let p = principal(1, 5, ":1.2");
        model.request(1, Some(&p), call(":1.2", "/first", true), 0, 0);
        model.request(2, Some(&p), call(":1.2", "/second", false), 0, 0);
        let first = model.prompts()[0].clone();
        let second = model.prompts()[1].clone();
        model.decide(
            &first.scope,
            0,
            BackgroundDecision {
                autostart: true,
                ..once()
            },
            write_id(1),
            1,
        );
        let write = model.begin_write(write_id(1)).unwrap();
        assert_eq!(
            answer(
                &model.write_result(&write, BackgroundWriteOutcome::Saved, 2),
                2
            ),
            Some(&BackgroundReply::Stale)
        );
        assert!(model
            .decide(&second.scope, 0, once(), write_id(2), 3)
            .is_empty());
        assert_eq!(
            answer(
                &model.request(3, Some(&p), call(":1.2", "/first", false), 4, 4),
                3
            ),
            Some(&BackgroundReply::Busy)
        );
        model.advance(2 * MAX_BACKGROUND_REQUEST_MILLIS);
        model.request(
            4,
            Some(&p),
            call(":1.2", "/first", false),
            2 * MAX_BACKGROUND_REQUEST_MILLIS,
            2 * MAX_BACKGROUND_REQUEST_MILLIS,
        );
        assert!(model.prompts()[0].scope.serial > first.scope.serial);
        assert!(model
            .decide(
                &first.scope,
                model.preferences.revision,
                once(),
                write_id(3),
                2 * MAX_BACKGROUND_REQUEST_MILLIS
            )
            .is_empty());
    }

    #[test]
    fn bounded_prompts_and_retention_are_manual_and_never_evict_live_requests() {
        let mut model = BackgroundAuthority::default();
        let p = principal(1, 5, ":1.2");
        for n in 1..=MAX_BACKGROUND_PENDING as u64 {
            assert!(model
                .request(n, Some(&p), call(":1.2", &format!("/r/{n}"), false), 0, 0)
                .is_empty());
        }
        assert_eq!(model.prompts().len(), MAX_BACKGROUND_PENDING);
        assert_eq!(
            answer(
                &model.request(99, Some(&p), call(":1.2", "/overflow", false), 0, 0),
                99
            ),
            Some(&BackgroundReply::Busy)
        );
        assert_eq!(
            model.advance(MAX_BACKGROUND_REQUEST_MILLIS).len(),
            MAX_BACKGROUND_PENDING
        );
        assert!(model.prompts().is_empty());
        assert_eq!(model.requests.len(), MAX_BACKGROUND_PENDING);
        model.advance(0);
        assert_eq!(model.now_millis, MAX_BACKGROUND_REQUEST_MILLIS);
        model.advance(2 * MAX_BACKGROUND_REQUEST_MILLIS);
        assert!(model.requests.is_empty());
        assert!(model.validate().is_ok());
    }

    #[test]
    fn original_issue_time_rejects_future_expired_and_pre_loss_queued_work() {
        let mut model = BackgroundAuthority::default();
        let p = principal(1, 5, ":1.2");
        assert_eq!(
            answer(
                &model.request(1, Some(&p), call(":1.2", "/future", false), 1, 0),
                1
            ),
            Some(&BackgroundReply::Expired)
        );
        // No run exists yet: cleanup must also fence a helper call still queued
        // outside the generation, with an original timestamp before this loss.
        model.owner_lost(p.owner.scope.relay, ":1.2", 10);
        assert_eq!(
            answer(
                &model.request(2, Some(&p), call(":1.2", "/queued", false), 5, 20),
                2
            ),
            Some(&BackgroundReply::NotAllowed)
        );
        model.advance(10 + LOSS_FENCE_MILLIS);
        assert!(model.loss_fences.is_empty());
        assert_eq!(
            answer(
                &model.request(
                    3,
                    Some(&p),
                    call(":1.2", "/very-late", false),
                    5,
                    10 + LOSS_FENCE_MILLIS
                ),
                3
            ),
            Some(&BackgroundReply::Expired)
        );
        let now = 10 + LOSS_FENCE_MILLIS;
        let fresh = principal(2, 6, ":1.3");
        assert!(model
            .request(4, Some(&fresh), call(":1.3", "/fresh", false), now, now)
            .is_empty());
        assert_eq!(
            model.prompts()[0].expires_millis,
            now + MAX_BACKGROUND_REQUEST_MILLIS
        );
        assert!(model.validate().is_ok());
    }

    #[test]
    fn fence_compaction_rejects_late_first_delivery_without_blocking_fresh_callers_or_live_writes()
    {
        let mut model = BackgroundAuthority::default();
        let live = principal(1, 5, ":1.live");
        model.request(1, Some(&live), call(":1.live", "/live-write", true), 0, 0);
        let prompt = model.prompts().pop().unwrap();
        model.decide(
            &prompt.scope,
            0,
            BackgroundDecision {
                autostart: true,
                ..once()
            },
            write_id(1),
            1,
        );
        let write = model.begin_write(write_id(1)).unwrap();
        let queued = principal(2, 6, ":1.lost_0");
        for n in 0..=MAX_LOSS_FENCES {
            model.owner_lost(queued.owner.scope.relay, &format!(":1.lost_{n}"), 10);
            assert!(model.loss_fences.len() <= MAX_LOSS_FENCES);
        }
        assert_eq!(model.minimum_issued_millis, 11);
        assert!(!model.fenced(&queued.owner)); // Its individual fence was compacted.
                                               // First generation delivery, still only ten milliseconds old. The
                                               // prefix floor, not ordinary age expiry, must reject this old helper work.
        assert_eq!(
            answer(
                &model.request(2, Some(&queued), call(":1.lost_0", "/old", false), 0, 10),
                2
            ),
            Some(&BackgroundReply::Expired)
        );
        assert_eq!(
            answer(
                &model.write_result(&write, BackgroundWriteOutcome::Saved, 11),
                1
            ),
            Some(&BackgroundReply::Background {
                background: true,
                autostart: true
            })
        );
        let fresh = principal(3, 7, ":1.fresh");
        assert_eq!(
            answer(
                &model.request(3, Some(&fresh), call(":1.fresh", "/new", true), 11, 11),
                3
            ),
            None
        );
        assert_eq!(model.prompts().len(), 1);
        // A delayed withdrawal is not a new grant and ignores the issue floor.
        model.owner_lost(live.owner.scope.relay, ":1.live", 12);
        assert!(!model
            .snapshot()
            .owners
            .iter()
            .any(|r| r.owner == live.owner));
        assert!(model.validate().is_ok());
    }

    #[test]
    fn teardown_removes_only_the_exact_relay_or_application_instance() {
        let mut model = BackgroundAuthority::default();
        let first = principal(1, 5, ":1.1");
        let other_instance = principal(2, 5, ":1.2");
        let other_relay = principal(1, 6, ":1.1");
        consent(&mut model, &first, 1);
        consent(&mut model, &other_instance, 2);
        consent(&mut model, &other_relay, 3);
        model.relay_lost(first.owner.scope.relay, 2);
        assert_eq!(model.snapshot().owners.len(), 1);
        assert_eq!(model.snapshot().owners[0].owner, other_relay.owner);
        assert_eq!(
            answer(
                &model.request(
                    4,
                    Some(&other_instance),
                    call(":1.2", "/late-relay", false),
                    1,
                    2
                ),
                4
            ),
            Some(&BackgroundReply::NotAllowed)
        );
        model.application_instance_lost(first.owner.application_instance, 3);
        assert!(model.snapshot().owners.is_empty());
        assert_eq!(
            answer(
                &model.request(
                    5,
                    Some(&other_relay),
                    call(":1.1", "/late-instance", false),
                    2,
                    3
                ),
                5
            ),
            Some(&BackgroundReply::NotAllowed)
        );
        let unrelated = principal(3, 7, ":1.4");
        assert!(model
            .request(6, Some(&unrelated), call(":1.4", "/unrelated", false), 3, 3)
            .is_empty());
        assert!(model.validate().is_ok());
    }

    #[test]
    fn settings_deadline_includes_consent_and_late_receipt_never_replies_twice() {
        for submitted in [false, true] {
            let original = enabled_preferences();
            let mut model = BackgroundAuthority::new(original.clone()).unwrap();
            let op = BackgroundSettingsOperation::Revoke {
                principal: id(),
                expected_revision: 4,
            };
            let local = LocalBackgroundConfirmation::confirmed_locally(op.clone());
            model.settings(
                BackgroundSettingsCall {
                    request: 1,
                    admitted_millis: 0,
                },
                op,
                Some(&local),
                None,
                write_id(1),
                MAX_BACKGROUND_REQUEST_MILLIS - 1,
            );
            let write = if submitted {
                model.begin_write(write_id(1)).unwrap()
            } else {
                model.pending_write().unwrap().clone()
            };
            assert_eq!(
                model.next_deadline_millis(),
                Some(MAX_BACKGROUND_REQUEST_MILLIS)
            );
            assert_eq!(
                answer(&model.advance(MAX_BACKGROUND_REQUEST_MILLIS), 1),
                Some(&BackgroundReply::Expired)
            );
            assert!(model.advance(MAX_BACKGROUND_REQUEST_MILLIS + 1).is_empty());
            assert_eq!(model.next_deadline_millis(), None);
            assert!(model
                .write_result(
                    &write,
                    BackgroundWriteOutcome::Saved,
                    MAX_BACKGROUND_REQUEST_MILLIS + 2
                )
                .is_empty());
            if submitted {
                assert_eq!(
                    model.preferences.records[0].permission,
                    BackgroundPermission::Block
                );
            } else {
                assert_eq!(model.preferences, original);
                assert!(model.begin_write(write_id(1)).is_none());
            }
            assert!(model.validate().is_ok());
        }
        let mut model = BackgroundAuthority::default();
        assert_eq!(
            answer(
                &model.settings(
                    BackgroundSettingsCall {
                        request: 1,
                        admitted_millis: 0
                    },
                    BackgroundSettingsOperation::Snapshot,
                    None,
                    None,
                    write_id(1),
                    MAX_BACKGROUND_REQUEST_MILLIS
                ),
                1
            ),
            Some(&BackgroundReply::Expired)
        );
    }

    #[test]
    fn request_close_fences_only_the_exact_public_call_before_deadline_or_late_receipt() {
        for submitted in [false, true] {
            let mut model = BackgroundAuthority::default();
            let p = principal(1, 5, ":1.2");
            model.request(1, Some(&p), call(":1.2", "/closed", true), 0, 0);
            model.request(2, Some(&p), call(":1.2", "/other", false), 1, 1);
            let prompt = model.prompts()[0].clone();
            model.decide(
                &prompt.scope,
                0,
                BackgroundDecision {
                    autostart: true,
                    ..once()
                },
                write_id(1),
                2,
            );
            let write = if submitted {
                model.begin_write(write_id(1)).unwrap()
            } else {
                model.pending_write().unwrap().clone()
            };
            // Closing at the exact deadline must not produce even an Expired
            // reply to request1, while request2's later deadline remains live.
            assert!(model
                .request_closed(1, MAX_BACKGROUND_REQUEST_MILLIS)
                .is_empty());
            assert_eq!(model.prompts().len(), 1);
            assert_eq!(model.prompts()[0].scope.request, 2);
            assert_eq!(
                model.next_deadline_millis(),
                Some(MAX_BACKGROUND_REQUEST_MILLIS + 1)
            );
            assert!(model
                .decide(
                    &prompt.scope,
                    0,
                    once(),
                    write_id(2),
                    MAX_BACKGROUND_REQUEST_MILLIS
                )
                .is_empty());
            assert!(model.runs.iter().all(|r| !r.background));
            let effects = model.write_result(
                &write,
                BackgroundWriteOutcome::Saved,
                MAX_BACKGROUND_REQUEST_MILLIS,
            );
            assert!(answer(&effects, 1).is_none());
            assert!(model.runs.iter().all(|r| !r.background));
            if submitted {
                assert!(
                    model.preferences.records[0]
                        .startup
                        .as_ref()
                        .unwrap()
                        .enabled
                );
            } else {
                assert!(model.preferences.records.is_empty());
                assert!(model.begin_write(write_id(1)).is_none());
            }
            assert!(model.validate().is_ok());
        }
    }

    #[test]
    fn request_close_discards_prepared_settings_and_retains_submitted_reconciliation_silently() {
        for submitted in [false, true] {
            let original = enabled_preferences();
            let mut model = BackgroundAuthority::new(original.clone()).unwrap();
            let op = BackgroundSettingsOperation::Revoke {
                principal: id(),
                expected_revision: 4,
            };
            let local = LocalBackgroundConfirmation::confirmed_locally(op.clone());
            model.settings(
                BackgroundSettingsCall {
                    request: 7,
                    admitted_millis: 0,
                },
                op,
                Some(&local),
                None,
                write_id(1),
                1,
            );
            let write = if submitted {
                model.begin_write(write_id(1)).unwrap()
            } else {
                model.pending_write().unwrap().clone()
            };
            assert!(model.request_closed(99, 2).is_empty());
            assert!(model.pending_write().is_some());
            assert!(model
                .request_closed(7, MAX_BACKGROUND_REQUEST_MILLIS)
                .is_empty());
            assert!(model
                .request_closed(7, MAX_BACKGROUND_REQUEST_MILLIS + 1)
                .is_empty());
            assert_eq!(model.next_deadline_millis(), None);
            assert!(model
                .write_result(
                    &write,
                    BackgroundWriteOutcome::Unconfirmed,
                    MAX_BACKGROUND_REQUEST_MILLIS + 2
                )
                .iter()
                .all(|e| !matches!(e, BackgroundEffect::Reply { .. })));
            assert!(model
                .write_result(
                    &write,
                    BackgroundWriteOutcome::Saved,
                    MAX_BACKGROUND_REQUEST_MILLIS + 3
                )
                .is_empty());
            if submitted {
                assert_eq!(
                    model.preferences.records[0].permission,
                    BackgroundPermission::Block
                );
            } else {
                assert_eq!(model.preferences, original);
                assert!(model.begin_write(write_id(1)).is_none());
            }
            assert!(model.validate().is_ok());
        }
    }

    #[test]
    fn closing_a_completed_call_preserves_its_already_granted_run_and_status() {
        let mut model = BackgroundAuthority::default();
        let p = principal(1, 5, ":1.2");
        consent(&mut model, &p, 1);
        model.request(
            2,
            Some(&p),
            BackgroundOperation::SetStatus {
                sender: ":1.2".into(),
                message: Some("Working".into()),
            },
            2,
            2,
        );
        let before = model.snapshot();
        assert!(model.request_closed(1, 3).is_empty());
        assert_eq!(model.snapshot(), before);
        assert!(model.validate().is_ok());
    }

    #[test]
    fn compatible_reload_retains_status_prompts_and_exact_submitted_write() {
        let mut model = BackgroundAuthority::default();
        let p = principal(1, 5, ":1.2");
        consent(&mut model, &p, 1);
        model.request(
            2,
            Some(&p),
            BackgroundOperation::SetStatus {
                sender: ":1.2".into(),
                message: Some("Transferring".into()),
            },
            4,
            4,
        );
        model.request(3, Some(&p), call(":1.2", "/enable", true), 5, 5);
        let prompt = model.prompts().pop().unwrap();
        model.decide(
            &prompt.scope,
            0,
            BackgroundDecision {
                autostart: true,
                ..once()
            },
            write_id(1),
            6,
        );
        let write = model.begin_write(write_id(1)).unwrap();
        let bytes = serde_json::to_vec(&model).unwrap();
        let mut restored: BackgroundAuthority = serde_json::from_slice(&bytes).unwrap();
        assert!(restored.validate().is_ok());
        assert_eq!(restored, model);
        assert_eq!(
            restored.snapshot().owners[0]
                .status
                .as_ref()
                .unwrap()
                .message,
            "Transferring"
        );
        assert_eq!(
            answer(
                &restored.write_result(&write, BackgroundWriteOutcome::Saved, 7),
                3
            ),
            Some(&BackgroundReply::Background {
                background: true,
                autostart: true
            })
        );
        restored.runs.push(restored.runs[0].clone());
        assert!(restored.validate().is_err());
    }
}

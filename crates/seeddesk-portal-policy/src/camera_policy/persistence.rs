//! One explicitly confirmed Camera preference write, retained through reload.
use super::*;
use seeddesk_core::desktop_protocol::DesktopWindow;
use seeddesk_core::desktop_protocol::PersistentWriteId;
use seeddesk_core::shell_protocol::SETTINGS_APPLICATION_ID;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "owner_kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WriteOwner {
    Access { owner: CameraOwner },
    Settings { owner: CameraSettingsOwner },
}
impl WriteOwner {
    fn valid(&self) -> bool {
        match self {
            Self::Access { owner } => owner.valid(),
            Self::Settings { owner } => owner.valid(),
        }
    }
    fn instance(&self) -> DesktopApplicationInstance {
        match self {
            Self::Access { owner } => owner.instance,
            Self::Settings { owner } => owner.instance,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case", deny_unknown_fields)]
pub enum WriteReply {
    Access { value: CameraReply },
    Settings,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingWrite {
    tag: PersistentWriteId,
    request: u64,
    owner: WriteOwner,
    target: CameraVerifiedPrincipal,
    expected: CameraPreferences,
    previous: CameraPreferences,
    reply: WriteReply,
    cancelled: bool,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunPermission {
    pub target: CameraVerifiedPrincipal,
    pub permission: CameraPermission,
}
pub struct WriteContext {
    request: u64,
    owner: WriteOwner,
    target: CameraVerifiedPrincipal,
}
impl CameraAuthority {
    pub fn write_fences_principal(&self, principal: Option<&str>) -> bool {
        self.write
            .as_ref()
            .is_some_and(|write| Some(write.target.id.as_str()) == principal)
    }
    pub fn write_fences_owner(&self, owner: &CameraOwner) -> bool {
        self.grants.iter().any(|grant| {
            &grant.owner == owner
                && self.write_fences_principal(
                    grant
                        .principal
                        .as_ref()
                        .map(|principal| principal.id.as_str()),
                )
        })
    }
    pub fn permission(
        &self,
        prefs: &CameraPreferences,
        principal: Option<&str>,
    ) -> CameraPermission {
        self.run_permissions
            .iter()
            .find(|rule| Some(rule.target.id.as_str()) == principal)
            .map_or_else(|| prefs.permission(principal), |rule| rule.permission)
    }
    pub fn effective_preferences(&self, prefs: &CameraPreferences) -> CameraPreferences {
        self.effective_without(prefs, None)
    }
    pub fn effective_without(
        &self,
        prefs: &CameraPreferences,
        except: Option<&str>,
    ) -> CameraPreferences {
        let mut effective = prefs.clone();
        for rule in &self.run_permissions {
            if Some(rule.target.id.as_str()) == except {
                continue;
            }
            effective
                .entries
                .retain(|entry| entry.principal != rule.target.id);
            if rule.permission != CameraPermission::Ask {
                effective.entries.push(CameraPermissionEntry {
                    principal: rule.target.id.clone(),
                    label: rule.target.label.clone(),
                    permission: rule.permission,
                });
            }
        }
        effective
            .entries
            .sort_by(|a, b| a.principal.cmp(&b.principal));
        effective
    }
    pub fn write_context(
        &self,
        view: &CameraConsentView,
        choice: CameraConsentChoice,
    ) -> Result<Option<WriteContext>, CameraError> {
        if !matches!(
            choice,
            CameraConsentChoice::RememberAllow
                | CameraConsentChoice::RememberBlock
                | CameraConsentChoice::ConfirmChange
        ) {
            return Ok(None);
        }
        if self.write.is_some() {
            return Err(CameraError::LimitReached);
        }
        let (owner, target) = match &view.purpose {
            CameraConsentPurpose::Access => {
                let pending = self
                    .pending
                    .iter()
                    .find(|p| p.request == view.request)
                    .ok_or(CameraError::Stale)?;
                (
                    WriteOwner::Access {
                        owner: pending.owner.clone(),
                    },
                    pending.principal.clone().ok_or(CameraError::NotAllowed)?,
                )
            }
            CameraConsentPurpose::SettingsChange { .. } => {
                let pending = self
                    .settings_pending
                    .iter()
                    .find(|p| p.request == view.request)
                    .ok_or(CameraError::Stale)?;
                (
                    WriteOwner::Settings {
                        owner: pending.owner.clone(),
                    },
                    pending.target.clone(),
                )
            }
        };
        if matches!(&self.persistence,CameraPersistenceStatus::Failed{principal,..} if *principal!=target.id)
        {
            return Err(CameraError::LimitReached);
        }
        Ok(Some(WriteContext {
            request: view.request,
            owner,
            target,
        }))
    }
    pub fn hold_write(
        &mut self,
        context: WriteContext,
        previous: CameraPreferences,
        expected: CameraPreferences,
        effects: &mut Vec<CameraEffect>,
    ) {
        let terminal = effects.iter().position(|effect| match effect {
            CameraEffect::Reply { request, .. } => *request == context.request,
            CameraEffect::SettingsReply { request, reply } => {
                *request == context.request
                    && matches!(reply.result, CameraSettingsResult::Changed { .. })
            }
            _ => false,
        });
        let Some(index) = terminal else {
            return;
        };
        let reply = match effects.remove(index) {
            CameraEffect::Reply { reply, .. } => WriteReply::Access { value: reply },
            CameraEffect::SettingsReply { .. } => WriteReply::Settings,
            _ => unreachable!(),
        };
        let tag = PersistentWriteId::allocate();
        self.write = Some(PendingWrite {
            tag,
            request: context.request,
            owner: context.owner,
            target: context.target,
            expected,
            previous,
            reply,
            cancelled: false,
        });
        self.persistence = CameraPersistenceStatus::Saving;
        effects.push(CameraEffect::Save { tag });
    }
    pub fn cancel_write(&mut self, request: u64) {
        if let Some(write) = self.write.as_mut().filter(|write| write.request == request) {
            write.cancelled = true;
        }
    }
    pub fn cancel_instance_write(
        &mut self,
        instance: DesktopApplicationInstance,
    ) -> Vec<CameraEffect> {
        let request = self
            .write
            .as_ref()
            .filter(|write| write.owner.instance() == instance && !write.cancelled)
            .map(|write| write.request);
        request.map_or_else(Vec::new, |request| {
            self.cancel_write(request);
            vec![CameraEffect::EndRegistration { request }]
        })
    }
    pub fn cancel_matched_write(
        &mut self,
        matched: &impl Fn(&CameraOwner) -> bool,
    ) -> Vec<CameraEffect> {
        let request = self.write.as_ref().and_then(|write| match &write.owner {
            WriteOwner::Access { owner } if !write.cancelled && matched(owner) => {
                Some(write.request)
            }
            _ => None,
        });
        request.map_or_else(Vec::new, |request| {
            self.cancel_write(request);
            vec![CameraEffect::EndRegistration { request }]
        })
    }
    pub fn cancel_revoked_write(&mut self, grants: &BTreeSet<u64>) {
        if let Some(write) = &mut self.write {
            if matches!(&write.reply,WriteReply::Access{value:CameraReply::Allowed{grant}} if grants.contains(grant))
            {
                write.cancelled = true;
            }
        }
    }
    pub fn cancel_hidden_write(&mut self, windows: &[DesktopWindow]) -> Vec<CameraEffect> {
        let request = self.write.as_ref().and_then(|write| match &write.owner {
            WriteOwner::Settings { owner }
                if !write.cancelled
                    && !windows.iter().any(|window| {
                        window.application_instance == Some(owner.instance)
                            && window.application_id.as_deref() == Some(SETTINGS_APPLICATION_ID)
                    }) =>
            {
                Some(write.request)
            }
            _ => None,
        });
        request.map_or_else(Vec::new, |request| {
            self.cancel_write(request);
            vec![CameraEffect::SettingsReply {
                request,
                reply: CameraSettingsReply {
                    version: CAMERA_WIRE_VERSION,
                    result: CameraSettingsResult::Refused {
                        reason: CameraError::Cancelled,
                    },
                },
            }]
        })
    }
    pub fn write_is_live(&self, request: u64) -> bool {
        self.write
            .as_ref()
            .is_some_and(|write| write.request == request && !write.cancelled)
    }
    pub fn saved_write(
        &mut self,
        prefs: &mut CameraPreferences,
        tag: Option<PersistentWriteId>,
        saved: Option<&CameraPreferences>,
        failed: bool,
    ) -> Vec<CameraEffect> {
        if !self
            .write
            .as_ref()
            .is_some_and(|write| Some(write.tag) == tag)
        {
            return vec![];
        }
        let write = self.write.take().expect("matched receipt");
        let success = !failed && saved == Some(&write.expected) && *prefs == write.expected;
        let mut effects = vec![];
        if success {
            self.persistence = CameraPersistenceStatus::Saved;
        } else {
            if *prefs == write.expected {
                *prefs = write.previous.clone();
            }
            let permission =
                if write.expected.permission(Some(&write.target.id)) == CameraPermission::Block {
                    CameraPermission::Block
                } else {
                    CameraPermission::Ask
                };
            self.run_permissions
                .retain(|rule| rule.target.id != write.target.id);
            self.run_permissions.push(RunPermission {
                target: write.target.clone(),
                permission,
            });
            effects.extend(self.bump());
            let grants = self
                .grants
                .iter()
                .filter(|grant| {
                    grant
                        .principal
                        .as_ref()
                        .is_some_and(|principal| principal.id == write.target.id)
                })
                .map(|grant| grant.id)
                .collect();
            effects.extend(self.revoke_grants(&grants));
            self.persistence = CameraPersistenceStatus::Failed {
                principal: write.target.id.clone(),
                previous: write.previous.permission(Some(&write.target.id)),
            };
        }
        if write.cancelled {
            return effects;
        }
        // Suppress EndRegistration here so the terminal refusal reply delivers the failure before
        // closing.
        effects.retain(|effect|!matches!(effect,CameraEffect::EndRegistration{request} if *request==write.request));
        match write.reply {
            WriteReply::Access { value } => {
                let value = if !success {
                    CameraReply::Refused {
                        reason: CameraError::PersistenceFailed,
                    }
                } else {
                    match value {
                        CameraReply::Allowed { grant }
                            if !self
                                .grants
                                .iter()
                                .any(|g| g.id == grant && g.registration == write.request)
                                || !self.active =>
                        {
                            CameraReply::Refused {
                                reason: CameraError::Stale,
                            }
                        }
                        value => value,
                    }
                };
                effects.push(CameraEffect::Reply {
                    request: write.request,
                    reply: value,
                });
            }
            WriteReply::Settings => effects.push(CameraEffect::SettingsReply {
                request: write.request,
                reply: CameraSettingsReply {
                    version: CAMERA_WIRE_VERSION,
                    result: if success {
                        CameraSettingsResult::Changed {
                            snapshot: self.snapshot(prefs),
                        }
                    } else {
                        CameraSettingsResult::Refused {
                            reason: CameraError::PersistenceFailed,
                        }
                    },
                },
            }),
        }
        effects
    }
    pub fn validate_write(&self, prefs: &CameraPreferences) -> bool {
        self.run_permissions.len() <= 1
            && self
                .run_permissions
                .iter()
                .enumerate()
                .all(|(index, rule)| {
                    rule.target.valid()
                        && !self.run_permissions[..index]
                            .iter()
                            .any(|old| old.target.id == rule.target.id)
                })
            && self.effective_preferences(prefs).validate()
            && self.write.as_ref().is_none_or(|write| {
                write.request != 0
                    && write.owner.valid()
                    && write.target.valid()
                    && write.previous.validate()
                    && write.expected.validate()
            })
            && (self.write.is_some() == matches!(self.persistence, CameraPersistenceStatus::Saving))
            && match &self.persistence {
                CameraPersistenceStatus::Failed { principal, .. } => {
                    valid_camera_id(principal)
                        && self
                            .run_permissions
                            .iter()
                            .any(|rule| &rule.target.id == principal)
                }
                _ => self.run_permissions.is_empty(),
            }
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::*;
    use super::*;

    #[test]
    fn camera_write_success_requires_matching_tag_and_exact_camera_snapshot() {
        let (mut authority, mut prefs, tag) = remember(CameraConsentChoice::RememberAllow);
        let expected = prefs.clone();
        assert!(authority.validate(&prefs));
        let wrong: PersistentWriteId =
            serde_json::from_str("\"00000000000000000000000000000001\"").unwrap();
        assert!(authority
            .saved_write(&mut prefs, Some(wrong), Some(&expected), false)
            .is_empty());
        assert!(matches!(
            authority.persistence,
            CameraPersistenceStatus::Saving
        ));
        let effects = authority.saved_write(&mut prefs, Some(tag), Some(&expected), false);
        assert!(matches!(
            effects.as_slice(),
            [CameraEffect::Reply {
                request: 10,
                reply: CameraReply::Allowed { .. }
            }]
        ));
        assert!(matches!(
            authority.persistence,
            CameraPersistenceStatus::Saved
        ));
        assert!(authority
            .saved_write(&mut prefs, Some(tag), Some(&expected), false)
            .is_empty());
        let (mut authority, mut prefs, tag) = remember(CameraConsentChoice::RememberBlock);
        let effects = authority.saved_write(
            &mut prefs,
            Some(tag),
            Some(&CameraPreferences::default()),
            false,
        );
        assert!(effects.iter().any(|effect| matches!(
            effect,
            CameraEffect::Reply {
                reply: CameraReply::Refused {
                    reason: CameraError::PersistenceFailed
                },
                ..
            }
        )));
        assert!(matches!(
            authority.persistence,
            CameraPersistenceStatus::Failed { .. }
        ));
        assert!(authority.write.is_none());
    }
    #[test]
    fn camera_failed_remembering_revokes_every_remote_and_applies_only_a_session_override() {
        let mut authority = CameraAuthority::default();
        authority.set_backend(CameraBackendStatus::Ready, 7);
        let mut prefs = CameraPreferences::default();
        let mut existing = owner();
        existing.bus_pid = 12;
        existing.caller_pid = 22;
        existing.instance = DesktopApplicationInstance::Launch { serial: 2 };
        authority
            .access(
                &prefs,
                5,
                camera_request_path(&existing.sender, "running").unwrap(),
                existing.clone(),
                Some(target()),
                "Sample".into(),
            )
            .unwrap();
        let view = authority.consent_views().remove(0);
        authority
            .decide(&mut prefs, &view, CameraConsentChoice::AllowForRun, true)
            .unwrap();
        for request in [30, 31] {
            let ticket = authority
                .authorize_open(request + 10, &prefs, &existing)
                .unwrap();
            authority
                .commit_remote(&prefs, &existing, ticket, request)
                .unwrap();
            authority.adopted(request, existing.instance, Some(request + 20));
        }
        authority
            .access(
                &prefs,
                10,
                camera_request_path(":1.2", "remember").unwrap(),
                owner(),
                Some(target()),
                "Sample".into(),
            )
            .unwrap();
        let view = authority.consent_views().remove(0);
        let context = authority
            .write_context(&view, CameraConsentChoice::RememberAllow)
            .unwrap()
            .unwrap();
        let previous = prefs.clone();
        let mut changes = authority
            .decide(&mut prefs, &view, CameraConsentChoice::RememberAllow, true)
            .unwrap();
        authority.hold_write(context, previous, prefs.clone(), &mut changes);
        for request in [30, 31] {
            assert!(changes.iter().any(
                |effect| matches!(effect,CameraEffect::EndRegistration{request:id} if *id==request)
            ));
        }
        assert!(authority.remotes.is_empty());
        let tag = authority.write.as_ref().unwrap().tag;
        let expected = prefs.clone();
        let effects = authority.saved_write(&mut prefs, Some(tag), Some(&expected), true);
        assert!(!effects
            .iter()
            .any(|effect| matches!(effect, CameraEffect::EndRegistration { request: 10 })));
        assert!(effects.iter().any(|effect| matches!(
            effect,
            CameraEffect::Reply {
                request: 10,
                reply: CameraReply::Refused {
                    reason: CameraError::PersistenceFailed
                }
            }
        )));
        assert!(prefs.entries.is_empty());
        assert!(authority.grants.is_empty());
        assert!(authority.remotes.is_empty());
        assert_eq!(
            authority.permission(&prefs, Some(&target().id)),
            CameraPermission::Ask
        );
        assert!(authority.validate(&prefs));
        let (mut authority, mut prefs, tag) = remember(CameraConsentChoice::RememberBlock);
        let expected = prefs.clone();
        authority.saved_write(&mut prefs, Some(tag), Some(&expected), true);
        assert!(prefs.entries.is_empty());
        assert_eq!(
            authority.permission(&prefs, Some(&target().id)),
            CameraPermission::Block
        );
        let snapshot = authority.snapshot(&prefs);
        assert_eq!(snapshot.entries[0].permission, CameraPermission::Block);
        assert!(snapshot.validate());
    }
    #[test]
    fn camera_saving_permission_fences_new_authority_across_private_buses() {
        let (mut authority, mut prefs, tag) = remember(CameraConsentChoice::RememberAllow);
        let mut other = owner();
        other.instance = DesktopApplicationInstance::Launch { serial: 2 };
        other.bus_pid = 12;
        other.caller_pid = 22;
        for caller in [owner(), other.clone()] {
            assert_eq!(
                authority.access(
                    &prefs,
                    50,
                    camera_request_path(&caller.sender, "before_save").unwrap(),
                    caller,
                    Some(target()),
                    "Sample".into()
                ),
                Err(CameraError::LimitReached)
            );
        }
        assert_eq!(
            authority.authorize_open(60, &prefs, &owner()),
            Err(CameraError::LimitReached)
        );
        let ticket = CameraOpenTicket {
            id: 2,
            grant: authority.grants[0].id,
            revision: authority.revision,
            backend_epoch: 7,
        };
        assert_eq!(
            authority.commit_remote(&prefs, &owner(), ticket, 70),
            Err(CameraError::LimitReached)
        );
        assert!(authority.openings.is_empty());
        assert!(authority.remotes.is_empty());
        let expected = prefs.clone();
        let effects = authority.saved_write(&mut prefs, Some(tag), Some(&expected), false);
        assert!(matches!(
            effects.as_slice(),
            [CameraEffect::Reply {
                request: 10,
                reply: CameraReply::Allowed { .. }
            }]
        ));
        let ticket = authority.authorize_open(60, &prefs, &owner()).unwrap();
        authority
            .commit_remote(&prefs, &owner(), ticket, 70)
            .unwrap();
        assert!(authority
            .access(
                &prefs,
                50,
                camera_request_path(&other.sender, "after_save").unwrap(),
                other,
                Some(target()),
                "Sample".into()
            )
            .unwrap()
            .is_some());
        assert!(authority.validate(&prefs));
    }
    #[test]
    fn camera_cancelled_write_receipt_survives_reload_without_recreating_or_replying() {
        let (mut authority, mut prefs, tag) = remember(CameraConsentChoice::RememberAllow);
        let expected = prefs.clone();
        authority.withdraw_request(10);
        let mut restored: CameraAuthority =
            serde_json::from_value(serde_json::to_value(&authority).unwrap()).unwrap();
        assert!(restored.validate(&prefs));
        assert!(restored
            .saved_write(&mut prefs, Some(tag), Some(&expected), false)
            .is_empty());
        assert!(restored.grants.is_empty());
        assert!(restored.remotes.is_empty());
        assert!(matches!(
            restored.persistence,
            CameraPersistenceStatus::Saved
        ));
        let mut authority = CameraAuthority::default();
        authority.set_backend(CameraBackendStatus::Ready, 7);
        let prefs = CameraPreferences::default();
        let before = prefs.clone();
        authority
            .access(
                &prefs,
                11,
                camera_request_path(":1.2", "cancel").unwrap(),
                owner(),
                Some(target()),
                "Sample".into(),
            )
            .unwrap();
        authority.withdraw_request(11);
        assert!(authority.write.is_none());
        assert_eq!(prefs, before);
    }
    #[test]
    fn camera_preference_writes_serialize_and_explicit_retry_clears_failure() {
        let (mut authority, mut prefs, tag) = remember(CameraConsentChoice::RememberBlock);
        let settings = CameraSettingsOwner {
            instance: DesktopApplicationInstance::Launch { serial: 2 },
            pid: 30,
            start: 31,
        };
        let command = CameraSettingsRequest::new(CameraSettingsCommand::SetPermission {
            principal: target().id,
            permission: CameraPermission::Allow,
        });
        let before = prefs.clone();
        let (reply, effects) = authority.settings(
            &mut prefs,
            &command,
            50,
            Some(settings.clone()),
            true,
            false,
        );
        assert!(matches!(
            reply.result,
            CameraSettingsResult::Refused {
                reason: CameraError::LimitReached
            }
        ));
        assert!(effects.is_empty());
        assert_eq!(prefs, before);
        authority.saved_write(&mut prefs, Some(tag), Some(&before), true);
        let (reply, _) = authority.settings(&mut prefs, &command, 51, Some(settings), true, false);
        assert!(matches!(reply.result, CameraSettingsResult::Pending { .. }));
        let view = authority.consent_views().remove(0);
        let context = authority
            .write_context(&view, CameraConsentChoice::ConfirmChange)
            .unwrap()
            .unwrap();
        let previous = prefs.clone();
        let mut effects = authority
            .decide(&mut prefs, &view, CameraConsentChoice::ConfirmChange, true)
            .unwrap();
        authority.hold_write(context, previous, prefs.clone(), &mut effects);
        assert!(authority.validate(&prefs));
        let retry = authority.write.as_ref().unwrap().tag;
        assert_ne!(retry, tag);
        let saved = prefs.clone();
        let effects = authority.saved_write(&mut prefs, Some(retry), Some(&saved), false);
        assert!(
            matches!(effects.as_slice(),[CameraEffect::SettingsReply{request:51,reply:CameraSettingsReply{result:CameraSettingsResult::Changed{snapshot},..}}] if snapshot.persistence==CameraPersistenceStatus::Saved)
        );
        assert!(authority.run_permissions.is_empty());
        assert!(authority.validate(&prefs));
    }

    #[test]
    fn camera_failed_block_keeps_previous_allow_visible_and_prevents_unrelated_edits() {
        let mut authority = CameraAuthority::default();
        authority.set_backend(CameraBackendStatus::Ready, 7);
        let target = target();
        let mut prefs = CameraPreferences {
            entries: vec![CameraPermissionEntry {
                principal: target.id.clone(),
                label: target.label.clone(),
                permission: CameraPermission::Allow,
            }],
        };
        let request = CameraSettingsRequest::new(CameraSettingsCommand::SetPermission {
            principal: target.id.clone(),
            permission: CameraPermission::Block,
        });
        let settings = CameraSettingsOwner {
            instance: DesktopApplicationInstance::Launch { serial: 2 },
            pid: 30,
            start: 31,
        };
        authority.settings(
            &mut prefs,
            &request,
            50,
            Some(settings.clone()),
            true,
            false,
        );
        let view = authority.consent_views().remove(0);
        let context = authority
            .write_context(&view, CameraConsentChoice::ConfirmChange)
            .unwrap()
            .unwrap();
        let previous = prefs.clone();
        let mut effects = authority
            .decide(&mut prefs, &view, CameraConsentChoice::ConfirmChange, true)
            .unwrap();
        authority.hold_write(context, previous.clone(), prefs.clone(), &mut effects);
        let tag = authority.write.as_ref().unwrap().tag;
        let expected = prefs.clone();
        authority.saved_write(&mut prefs, Some(tag), Some(&expected), true);
        assert_eq!(prefs, previous);
        assert_eq!(
            authority.permission(&prefs, Some(&target.id)),
            CameraPermission::Block
        );
        assert!(matches!(
            authority.snapshot(&prefs).persistence,
            CameraPersistenceStatus::Failed {
                previous: CameraPermission::Allow,
                ..
            }
        ));
        let mut other = CameraSettingsRequest::new(CameraSettingsCommand::Forget {
            principal: "registered:other".into(),
        });
        let (reply, _) =
            authority.settings(&mut prefs, &other, 51, Some(settings.clone()), true, false);
        assert!(matches!(
            reply.result,
            CameraSettingsResult::Refused {
                reason: CameraError::LimitReached
            }
        ));
        other.command = CameraSettingsCommand::Snapshot;
        let (reply, _) =
            authority.settings(&mut prefs, &other, 52, Some(settings.clone()), true, false);
        assert!(matches!(
            reply.result,
            CameraSettingsResult::Snapshot { .. }
        ));
        let mut restored: CameraAuthority =
            serde_json::from_value(serde_json::to_value(&authority).unwrap()).unwrap();
        assert!(restored.validate(&prefs));
        let (reply, _) = restored.settings(&mut prefs, &request, 53, Some(settings), true, false);
        assert!(matches!(reply.result, CameraSettingsResult::Pending { .. }));
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod fixture {
    use super::*;
    pub fn owner() -> CameraOwner {
        CameraOwner {
            instance: DesktopApplicationInstance::Launch { serial: 1 },
            bus_pid: 10,
            bus_start: 11,
            caller_pid: 20,
            caller_start: 21,
            sender: ":1.2".into(),
        }
    }
    pub fn target() -> CameraVerifiedPrincipal {
        CameraVerifiedPrincipal {
            id: "registered:sample".into(),
            label: "Sample".into(),
        }
    }
    pub fn remember(
        choice: CameraConsentChoice,
    ) -> (CameraAuthority, CameraPreferences, PersistentWriteId) {
        let mut authority = CameraAuthority::default();
        authority.set_backend(CameraBackendStatus::Ready, 7);
        let mut prefs = CameraPreferences::default();
        authority
            .access(
                &prefs,
                10,
                camera_request_path(":1.2", "remember").unwrap(),
                owner(),
                Some(target()),
                "Sample".into(),
            )
            .unwrap();
        let view = authority.consent_views().remove(0);
        let context = authority.write_context(&view, choice).unwrap().unwrap();
        let previous = prefs.clone();
        let mut effects = authority.decide(&mut prefs, &view, choice, true).unwrap();
        authority.hold_write(context, previous, prefs.clone(), &mut effects);
        assert!(effects
            .iter()
            .all(|effect| !matches!(effect, CameraEffect::Reply { .. })));
        let tag = authority.write.as_ref().unwrap().tag;
        (authority, prefs, tag)
    }
}

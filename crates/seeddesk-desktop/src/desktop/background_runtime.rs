//! Generation integration for cooperative Background permission. The broker
//! supplies identity; this module never observes or stops application processes.
use super::background_policy::*;
use super::*;
use anyhow::ensure;
use seeddesk_core::desktop_protocol::PersistentWriteId;
use seeddesk_core::{background_portal::*, service_principal::DesktopServicePrincipal};

const MAX_SETTINGS_QUESTIONS: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsQuestion {
    call: BackgroundSettingsCall,
    operation: BackgroundSettingsOperation,
    instance: DesktopApplicationInstance,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FullWrite {
    write: BackgroundWrite,
    expected: serde_json::Value,
    previous: BackgroundPreferences,
    separate: Option<(String, Option<StartupMode>)>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct BackgroundRuntime {
    initialized: bool,
    authority: BackgroundAuthority,
    settings: Vec<SettingsQuestion>,
    write: Option<FullWrite>,
}

fn now_millis() -> u64 {
    u64::try_from(seeddesk_core::clock::behaviour_monotonic().as_millis()).unwrap_or(u64::MAX)
}

fn active(state: &DesktopState) -> bool {
    !generation_state(state).locked()
        && state.power.session_active
        && !state.power.preparing
        && !state.power.lock_required
}

fn reply(request: u64, reply: BackgroundReply) -> DesktopAction {
    json_service_reply(request, reply)
}

pub(super) fn initialize_background(state: &mut DesktopState) {
    // Do not build permission authority from fallback defaults while preference recovery may still
    // replace the saved document.
    if generation_state(state).preferences_read_error.is_some() {
        return;
    }
    if !generation_state(state).background_portal.initialized {
        let preferences = persistent_state(state).background_portal.clone();
        update_generation_state(state, |g| {
            g.background_portal.initialized = g
                .background_portal
                .authority
                .initialize_preferences(preferences)
                .is_ok();
        });
    }
}

fn registered(principal: Option<&DesktopServicePrincipal>) -> Option<RegisteredPrincipalId> {
    principal?.validate().ok()?;
    match principal? {
        DesktopServicePrincipal::Registered { application_id } => {
            RegisteredPrincipalId::new(application_id).ok()
        }
        DesktopServicePrincipal::Flatpak { .. } => None,
    }
}

fn default_recipe(principal: &RegisteredPrincipalId) -> Option<RegisteredStartupRecipe> {
    super::background_startup::default_recipe_for_request(
        principal,
        &catalog_applications(),
        &repository_application_environment(),
        &[],
        false,
    )
    .ok()
}

pub(super) struct BackgroundServiceAdmission<'a> {
    pub application_id: &'a str,
    pub instance: DesktopApplicationInstance,
    pub origin: &'a DesktopServiceOrigin,
    pub principal: Option<&'a DesktopServicePrincipal>,
    pub authenticated_relay: bool,
}

pub(super) fn handle_background_service(
    state: &mut DesktopState,
    request: u64,
    admission: BackgroundServiceAdmission<'_>,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    if request == 0 {
        return reply(request, BackgroundReply::Invalid);
    }
    initialize_background(state);
    if !generation_state(state).background_portal.initialized {
        return reply(request, BackgroundReply::NotAllowed);
    }
    let Ok(call) = BackgroundRequest::decode(body) else {
        return reply(request, BackgroundReply::Invalid);
    };
    if descriptor {
        return reply(request, BackgroundReply::Invalid);
    }
    let now = now_millis();
    let principal = registered(admission.principal);
    let mut generation = owned_generation_state(state);
    let runtime = &mut generation.background_portal;
    let effects = if let BackgroundOperation::Settings { operation } = call.operation {
        if admission.application_id != SETTINGS_APPLICATION_ID
            || principal.as_ref().map(RegisteredPrincipalId::as_str)
                != Some(SETTINGS_APPLICATION_ID)
            || !matches!(admission.instance, DesktopApplicationInstance::Launch { serial } if serial != 0)
        {
            return reply(request, BackgroundReply::NotAllowed);
        }
        let original = BackgroundSettingsCall {
            request,
            admitted_millis: now,
        };
        if operation == BackgroundSettingsOperation::Snapshot {
            runtime.authority.settings(
                original,
                operation,
                None,
                None,
                PersistentWriteId::allocate(),
                now,
            )
        } else {
            if !active(state)
                || runtime.settings.len() >= MAX_SETTINGS_QUESTIONS
                || !state.windows.iter().any(|w| {
                    w.application_id.as_deref() == Some(SETTINGS_APPLICATION_ID)
                        && w.application_instance == Some(admission.instance)
                })
            {
                return reply(request, BackgroundReply::NotAllowed);
            }
            if operation
                .target()
                .is_none_or(|(_, revision)| revision != runtime.authority.preferences().revision)
            {
                return reply(request, BackgroundReply::Stale);
            }
            runtime.settings.push(SettingsQuestion {
                call: original,
                operation,
                instance: admission.instance,
            });
            Vec::new()
        }
    } else {
        if !admission.authenticated_relay {
            return reply(request, BackgroundReply::NotAllowed);
        }
        let relay = BackgroundProcessIdentity {
            pid: admission.origin.peer.pid,
            start_ticks: admission.origin.peer.start_ticks,
        };
        match call.operation {
            BackgroundOperation::OwnerLost { sender } => {
                let mut effects = runtime.authority.owner_lost(relay, &sender, now);
                effects.push(BackgroundEffect::Reply {
                    request,
                    reply: BackgroundReply::Cancelled,
                });
                effects
            }
            BackgroundOperation::Cancel {
                sender,
                request_handle,
            } => runtime
                .authority
                .cancel_from_relay(request, relay, &sender, &request_handle, now),
            operation => {
                let sender = match &operation {
                    BackgroundOperation::RequestBackground {
                        sender,
                        parent_window,
                        ..
                    } => {
                        if file_chooser::parent_for_request(
                            state,
                            admission.application_id,
                            admission.instance,
                            parent_window,
                        )
                        .is_err()
                        {
                            return reply(request, BackgroundReply::Invalid);
                        }
                        sender.clone()
                    }
                    BackgroundOperation::SetStatus { sender, .. } => sender.clone(),
                    _ => return reply(request, BackgroundReply::NotAllowed),
                };
                if !active(state) {
                    return reply(request, BackgroundReply::NotAllowed);
                }
                let verified = admission.origin.delegated.as_ref().and_then(|caller| {
                    let recipe = principal
                        .as_ref()
                        .and_then(default_recipe)
                        .filter(|r| background_startup_eligible(state, r));
                    VerifiedRegisteredPrincipal::from_attestation(
                        principal,
                        Some(admission.instance),
                        BackgroundCallerScope {
                            relay,
                            caller: BackgroundProcessIdentity {
                                pid: caller.pid,
                                start_ticks: caller.start_ticks,
                            },
                            sender,
                        },
                        recipe,
                        None,
                    )
                });
                runtime.authority.request(
                    request,
                    verified.as_ref(),
                    operation,
                    call.issued_at_millis.unwrap_or(u64::MAX),
                    now,
                )
            }
        }
    };
    write_generation_state_if_changed(state, generation);
    background_effects(state, effects, None)
}

pub(super) fn background_consent_views(state: &DesktopState) -> Vec<BackgroundConsentView> {
    let g = generation_state(state);
    let mut views = g
        .background_portal
        .authority
        .prompts()
        .into_iter()
        .map(|prompt| BackgroundConsentView {
            principal: prompt.scope.owner.principal.clone(),
            purpose: BackgroundConsentPurpose::Application(prompt),
        })
        .collect::<Vec<_>>();
    views.extend(g.background_portal.settings.iter().filter_map(|q| {
        Some(BackgroundConsentView {
            principal: q.operation.target()?.0.clone(),
            purpose: BackgroundConsentPurpose::Settings {
                call: q.call,
                operation: q.operation.clone(),
            },
        })
    }));
    views
}

pub(super) fn decide_background_consent(
    state: &mut DesktopState,
    view: &BackgroundConsentView,
    choice: BackgroundConsentChoice,
    local: bool,
) -> DesktopAction {
    if !local || !active(state) || !background_consent_views(state).contains(view) {
        return DesktopAction::None;
    }
    let now = now_millis();
    let mut generation = owned_generation_state(state);
    let runtime = &mut generation.background_portal;
    let mut separate = None;
    let effects = match &view.purpose {
        BackgroundConsentPurpose::Application(prompt) => {
            let permission = match choice {
                BackgroundConsentChoice::DenyOnce => BackgroundDecisionPermission::DenyOnce,
                BackgroundConsentChoice::RememberBlock => {
                    BackgroundDecisionPermission::RememberBlock
                }
                BackgroundConsentChoice::AllowOnce => BackgroundDecisionPermission::AllowOnce,
                BackgroundConsentChoice::RememberAllow => {
                    BackgroundDecisionPermission::RememberAllow
                }
                _ => return DesktopAction::None,
            };
            let allows = matches!(
                permission,
                BackgroundDecisionPermission::AllowOnce
                    | BackgroundDecisionPermission::RememberAllow
            );
            let startup_current =
                runtime
                    .authority
                    .request_recipe(&prompt.scope)
                    .is_some_and(|approved| {
                        default_recipe(&view.principal).as_ref() == Some(approved)
                            && background_startup_eligible(state, approved)
                    });
            runtime.authority.decide(
                &prompt.scope,
                prompt.revision,
                BackgroundDecision {
                    permission,
                    autostart: allows
                        && prompt.startup_requested
                        && prompt.startup_available
                        && startup_current,
                },
                PersistentWriteId::allocate(),
                now,
            )
        }
        BackgroundConsentPurpose::Settings { call, operation } => {
            let owner_live = runtime
                .settings
                .iter()
                .find(|q| q.call == *call && q.operation == *operation)
                .is_some_and(|q| {
                    state.windows.iter().any(|window| {
                        window.application_id.as_deref() == Some(SETTINGS_APPLICATION_ID)
                            && window.application_instance == Some(q.instance)
                    })
                });
            runtime
                .settings
                .retain(|q| q.call != *call || q.operation != *operation);
            if choice == BackgroundConsentChoice::CancelChange || !owner_live {
                write_generation_state_if_changed(state, generation);
                return reply(call.request, BackgroundReply::Cancelled);
            }
            if choice != BackgroundConsentChoice::ConfirmChange {
                return DesktopAction::None;
            }
            let recipe = if matches!(
                operation,
                BackgroundSettingsOperation::SetStartup { enabled: true, .. }
            ) {
                separate = Some(background_startup_key(&view.principal));
                default_recipe(&view.principal)
            } else {
                None
            };
            let confirmed = LocalBackgroundConfirmation::confirmed_locally(operation.clone());
            runtime.authority.settings(
                *call,
                operation.clone(),
                Some(&confirmed),
                recipe,
                PersistentWriteId::allocate(),
                now,
            )
        }
    };
    write_generation_state_if_changed(state, generation);
    background_effects(state, effects, separate)
}

fn background_effects(
    state: &mut DesktopState,
    effects: Vec<BackgroundEffect>,
    separate: Option<String>,
) -> DesktopAction {
    let mut actions = Vec::new();
    for effect in effects {
        match effect {
            BackgroundEffect::Reply {
                request,
                reply: answer,
            } => {
                // The receipt proves the saved choice. A changed recipe or XDG
                // veto can still make startup unavailable while it was saving.
                let answer = match answer {
                    BackgroundReply::Background {
                        background,
                        autostart: true,
                    } => {
                        let g = generation_state(state);
                        let p = persistent_state(state);
                        let effective = g
                            .background_portal
                            .authority
                            .request_owner(request)
                            .is_some_and(|owner| {
                                p.background_portal
                                    .records
                                    .iter()
                                    .find(|record| record.principal == owner.principal)
                                    .and_then(|record| record.startup.as_ref())
                                    .is_some_and(|entry| {
                                        entry.enabled
                                            && default_recipe(&owner.principal).as_ref()
                                                == Some(&entry.recipe)
                                            && background_startup_eligible(state, &entry.recipe)
                                    })
                            });
                        BackgroundReply::Background {
                            background,
                            autostart: effective,
                        }
                    }
                    other => other,
                };
                actions.push(reply(request, answer));
            }
            BackgroundEffect::PersistenceFailed { .. } => {
                report_operational_notice(state, "Background choice could not be saved".into(),
                    "Open Startup Applications in Settings, refresh, and check the app's choices before trying again.".into(), None);
            }
            BackgroundEffect::PrepareWrite { id } => {
                let mut g = owned_generation_state(state);
                let runtime = &mut g.background_portal;
                let Some(write) = runtime.authority.begin_write(id) else {
                    continue;
                };
                let mut prefs = owned_persistent_state(state);
                let previous = runtime.authority.preferences().clone();
                prefs.background_portal = write.preferences.clone();
                let separate = separate.as_ref().map(|key| {
                    let before = prefs.autostart.insert(key.clone(), StartupMode::Separate);
                    (key.clone(), before)
                });
                let expected = encode_private(&prefs);
                if serde_json::to_vec(&expected).map_or(true, |b| {
                    b.len() > seeddesk_core::desktop_protocol::MAX_PERSISTENT_STATE_BYTES
                }) {
                    let failed = runtime.authority.write_result(
                        &write,
                        BackgroundWriteOutcome::Failed,
                        now_millis(),
                    );
                    write_generation_state_if_changed(state, g);
                    actions.push(background_effects(state, failed, None));
                    continue;
                }
                runtime.write = Some(FullWrite {
                    write,
                    expected: expected.clone(),
                    previous,
                    separate,
                });
                write_generation_state_if_changed(state, g);
                write_persistent_state(state, prefs);
                actions.push(DesktopAction::SavePersistentState { request: Some(id) });
            }
        }
    }
    desktop_actions(actions)
}

pub(super) fn background_preferences_saved(
    state: &mut DesktopState,
    request: Option<PersistentWriteId>,
    saved: &serde_json::Value,
    error: Option<&str>,
) -> DesktopAction {
    let mut g = owned_generation_state(state);
    let Some(full) = g
        .background_portal
        .write
        .clone()
        .filter(|w| Some(w.write.id) == request)
    else {
        return DesktopAction::None;
    };
    // Neither a matching subtree nor another writer's success confirms this save.
    let outcome = if saved != &full.expected {
        BackgroundWriteOutcome::Unconfirmed
    } else if error.is_some() {
        BackgroundWriteOutcome::Failed
    } else {
        BackgroundWriteOutcome::Saved
    };
    let effects = g
        .background_portal
        .authority
        .write_result(&full.write, outcome, now_millis());
    if outcome != BackgroundWriteOutcome::Unconfirmed {
        g.background_portal.write = None;
    }
    if outcome == BackgroundWriteOutcome::Failed {
        update_persistent_state(state, |p| {
            if p.background_portal == full.write.preferences {
                p.background_portal = full.previous.clone();
            }
            if let Some((key, before)) = &full.separate {
                if p.autostart.get(key) == Some(&StartupMode::Separate) {
                    if let Some(mode) = before {
                        p.autostart.insert(key.clone(), *mode);
                    } else {
                        p.autostart.remove(key);
                    }
                }
            }
        });
    }
    write_generation_state_if_changed(state, g);
    background_effects(state, effects, None)
}

pub(super) fn background_request_closed(state: &mut DesktopState, request: u64) -> DesktopAction {
    let mut g = owned_generation_state(state);
    g.background_portal
        .settings
        .retain(|q| q.call.request != request);
    let effects = g
        .background_portal
        .authority
        .request_closed(request, now_millis());
    write_generation_state_if_changed(state, g);
    background_effects(state, effects, None)
}

pub(super) fn background_instance_lost(
    state: &mut DesktopState,
    instance: DesktopApplicationInstance,
) -> DesktopAction {
    let mut g = owned_generation_state(state);
    let mut effects = g
        .background_portal
        .authority
        .application_instance_lost(instance, now_millis());
    g.background_portal.settings.retain(|q| {
        if q.instance == instance {
            effects.push(BackgroundEffect::Reply {
                request: q.call.request,
                reply: BackgroundReply::Cancelled,
            });
            false
        } else {
            true
        }
    });
    write_generation_state_if_changed(state, g);
    background_effects(state, effects, None)
}

pub(super) fn settle_background(state: &mut DesktopState) -> DesktopAction {
    initialize_background(state);
    let current = generation_state(state);
    if current.background_portal.settings.is_empty()
        && current
            .background_portal
            .authority
            .next_deadline_millis()
            .is_none()
    {
        return DesktopAction::None;
    }
    let now = now_millis();
    let mut g = owned_generation_state(state);
    let runtime = &mut g.background_portal;
    let mut effects = if active(state) {
        runtime.authority.advance(now)
    } else {
        runtime.authority.withdraw_pending(now)
    };
    runtime.settings.retain(|q| {
        let expired = q
            .call
            .admitted_millis
            .saturating_add(MAX_BACKGROUND_REQUEST_MILLIS)
            <= now;
        let valid = active(state)
            && state.windows.iter().any(|w| {
                w.application_id.as_deref() == Some(SETTINGS_APPLICATION_ID)
                    && w.application_instance == Some(q.instance)
            });
        if expired || !valid {
            effects.push(BackgroundEffect::Reply {
                request: q.call.request,
                reply: if expired {
                    BackgroundReply::Expired
                } else {
                    BackgroundReply::Cancelled
                },
            });
            false
        } else {
            true
        }
    });
    let deadline = runtime
        .settings
        .iter()
        .map(|q| {
            q.call
                .admitted_millis
                .saturating_add(MAX_BACKGROUND_REQUEST_MILLIS)
        })
        .chain(runtime.authority.next_deadline_millis())
        .min();
    write_generation_state_if_changed(state, g);
    if let Some(deadline) = deadline {
        request_wake(
            state,
            deadline
                .saturating_sub(now)
                .saturating_mul(1000)
                .max(MIN_DESKTOP_WAKE_MICROS),
        );
    }
    background_effects(state, effects, None)
}

pub(super) fn validate_background(state: &DesktopState) -> Result<()> {
    let prefs = persistent_state(state);
    prefs.background_portal.validate()?;
    let g = generation_state(state);
    let runtime = &g.background_portal;
    runtime.authority.validate()?;
    ensure!(
        runtime.settings.len() <= MAX_SETTINGS_QUESTIONS,
        "Background questions exceed bounds"
    );
    let mut requests = BTreeSet::new();
    for question in &runtime.settings {
        ensure!(
            question.call.request != 0 && requests.insert(question.call.request),
            "Background question identity is invalid"
        );
        ensure!(
            matches!(question.instance, DesktopApplicationInstance::Launch { serial } if serial != 0),
            "Background Settings instance is invalid"
        );
        ensure!(
            question
                .call
                .admitted_millis
                .checked_add(MAX_BACKGROUND_REQUEST_MILLIS)
                .is_some(),
            "Background question deadline is invalid"
        );
        let Some((principal, _)) = question.operation.target() else {
            anyhow::bail!("Background mutation has no target");
        };
        RegisteredPrincipalId::new(principal.as_str())?;
    }
    if runtime.initialized {
        let expected = runtime
            .write
            .as_ref()
            .map_or(runtime.authority.preferences(), |w| &w.write.preferences);
        ensure!(
            expected == &prefs.background_portal,
            "Background durable and transient choices disagree"
        );
    }
    if let Some(full) = &runtime.write {
        ensure!(
            runtime.authority.pending_write() == Some(&full.write),
            "Background save identity disagrees"
        );
        ensure!(
            serde_json::to_vec(&full.expected)?.len()
                <= seeddesk_core::desktop_protocol::MAX_PERSISTENT_STATE_BYTES,
            "Background save exceeds bounds"
        );
        let document: PersistentState = serde_json::from_value(full.expected.clone())?;
        ensure!(
            document.background_portal == full.write.preferences,
            "Background save document disagrees"
        );
        full.previous.validate()?;
        ensure!(
            &full.previous == runtime.authority.preferences(),
            "Background prior choices disagree"
        );
        if let Some((key, _)) = &full.separate {
            ensure!(
                full.write.preferences.records.iter().any(|record| {
                    key == &background_startup_key(&record.principal)
                        && record.startup.as_ref().is_some_and(|entry| entry.enabled)
                }) && document.autostart.get(key) == Some(&StartupMode::Separate),
                "Background separate startup save disagrees"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "background_runtime_tests.rs"]
mod tests;

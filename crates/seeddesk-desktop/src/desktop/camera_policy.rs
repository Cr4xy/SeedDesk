//! Broker/generation camera orchestration; the authority is a lower policy owner.
pub(crate) use persistence::camera_preferences_saved;
use seeddesk_core::camera_portal::*;
use seeddesk_core::desktop_protocol::DesktopApplicationInstance;
pub(crate) use seeddesk_portal_policy::camera_policy::*;
use std::collections::BTreeSet;
mod persistence;
// Generation entry points. The GUI calls these actions; it owns no permission
// cache and never constructs a principal from what a client calls itself.
use super::{
    desktop_actions, generation_state, owned_generation_state, persistent_state,
    update_persistent_state, write_generation_state_if_changed, DesktopAction,
    DesktopServiceOrigin, DesktopState, SETTINGS_APPLICATION_ID,
};

pub(crate) fn camera_consent_views(state: &DesktopState) -> Vec<CameraConsentView> {
    generation_state(state).camera.consent_views()
}
pub(crate) fn camera_consent_is_pending(state: &DesktopState) -> bool {
    !camera_consent_views(state).is_empty()
}
pub(crate) fn decide_camera_consent(
    state: &mut DesktopState,
    view: &CameraConsentView,
    choice: CameraConsentChoice,
    local: bool,
) -> DesktopAction {
    let settled = settle_camera_activity(state);
    let mut generation = owned_generation_state(state);
    let mut prefs = persistent_state(state).camera.clone();
    let before = prefs.clone();
    let local = local
        && !generation.locked()
        && state.power.session_active
        && !state.power.preparing
        && !state.power.lock_required;
    let effects = generation
        .camera
        .write_context(view, choice)
        .and_then(|context| {
            let mut effects = generation.camera.decide(&mut prefs, view, choice, local)?;
            if let Some(context) = context {
                generation
                    .camera
                    .hold_write(context, before.clone(), prefs.clone(), &mut effects);
            }
            Ok::<_, CameraError>(effects)
        });
    if prefs != before {
        update_persistent_state(state, |p| p.camera = prefs)
    }
    let effects = effects.unwrap_or_default();
    write_generation_state_if_changed(state, generation);
    desktop_actions([settled, camera_effects(state, effects)])
}
pub(crate) fn camera_request_closed(state: &mut DesktopState, request: u64) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    let effects = generation.camera.withdraw_request(request);
    write_generation_state_if_changed(state, generation);
    camera_effects(state, effects)
}
pub(crate) fn camera_instance_lost(
    state: &mut DesktopState,
    instance: DesktopApplicationInstance,
) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    let effects = generation.camera.instance_lost(instance);
    write_generation_state_if_changed(state, generation);
    camera_effects(state, effects)
}
pub(crate) fn camera_session_suspending(state: &mut DesktopState) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    let effects = generation.camera.set_active(false);
    write_generation_state_if_changed(state, generation);
    camera_effects(state, effects)
}
pub(crate) fn settle_camera_activity(state: &mut DesktopState) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    let active = !generation.locked()
        && state.power.session_active
        && !state.power.preparing
        && !state.power.lock_required;
    let mut effects = generation.camera.set_active(active);
    effects.extend(generation.camera.cancel_hidden_write(&state.windows));
    effects.extend(
        generation
            .camera
            .cancel_hidden_settings(&state.windows, SETTINGS_APPLICATION_ID),
    );
    write_generation_state_if_changed(state, generation);
    camera_effects(state, effects)
}
/// Called with native observations, never an application payload.
pub(crate) fn camera_backend_observed(
    state: &mut DesktopState,
    status: CameraBackendStatus,
    epoch: u64,
) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    let mut effects = generation.camera.set_backend(status, epoch);
    effects.extend(
        generation
            .camera
            .resolve_discovery(&persistent_state(state).camera),
    );
    write_generation_state_if_changed(state, generation);
    camera_effects(state, effects)
}
thread_local! {
    // General desktop events only poll a holder whose feature was actually used.
    static CAMERA_OBSERVATION_REQUESTED:std::cell::Cell<bool>=const {std::cell::Cell::new(false)};
}
/// Starts watching for cameras, for a portal request or for the recording
/// toolbar, which offers Camera only once one has been seen.
pub(crate) fn request_camera_observation() {
    CAMERA_OBSERVATION_REQUESTED.with(|requested| requested.set(true));
}

/// Facts admitted by the service broker, independent of the request payload.
pub(crate) struct CameraServiceAdmission<'a> {
    pub application_id: &'a str,
    pub instance: DesktopApplicationInstance,
    pub origin: &'a DesktopServiceOrigin,
    pub principal: Option<&'a CameraVerifiedPrincipal>,
    pub authenticated_relay: bool,
}
pub(crate) fn handle_camera_service(
    state: &mut DesktopState,
    request: u64,
    admission: CameraServiceAdmission<'_>,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let CameraServiceAdmission {
        application_id,
        instance,
        origin,
        principal,
        authenticated_relay,
    } = admission;
    let principal = principal.cloned();
    let prefs = persistent_state(state).camera.clone();
    let mut generation = owned_generation_state(state);
    let active = !generation.locked()
        && state.power.session_active
        && !state.power.preparing
        && !state.power.lock_required;
    let mut effects = generation.camera.set_active(active);
    if let Ok(settings) = decode_camera::<CameraSettingsRequest>(body) {
        let mut prefs = prefs;
        let before = prefs.clone();
        let process = origin.delegated.as_ref().unwrap_or(&origin.peer);
        let owner = CameraSettingsOwner::new(instance, process.pid, process.start_ticks);
        if application_id == SETTINGS_APPLICATION_ID
            && principal
                .as_ref()
                .is_some_and(|p| p.id == "registered:settings")
        {
            request_camera_observation();
        }
        let (reply, more) = generation.camera.settings(
            &mut prefs,
            &settings,
            request,
            Some(owner),
            application_id == SETTINGS_APPLICATION_ID
                && (!matches!(
                    settings.command,
                    CameraSettingsCommand::SetPermission { .. }
                        | CameraSettingsCommand::Forget { .. }
                ) || state.windows.iter().any(|w| {
                    w.application_instance == Some(instance)
                        && w.application_id.as_deref() == Some(SETTINGS_APPLICATION_ID)
                }))
                && principal
                    .as_ref()
                    .is_some_and(|p| p.id == "registered:settings"),
            descriptor,
        );
        effects.extend(more);
        if prefs != before {
            update_persistent_state(state, |p| p.camera = prefs)
        }
        write_generation_state_if_changed(state, generation);
        effects.push(CameraEffect::SettingsReply { request, reply });
        return camera_effects(state, effects);
    }
    let parsed = decode_camera::<CameraRequest>(body).and_then(|call| {
        if call.validate() {
            Ok(call)
        } else {
            Err(CameraError::InvalidArgument)
        }
    });
    let work = (|| -> Result<(), CameraError> {
        let call = parsed?;
        if !authenticated_relay {
            return Err(CameraError::NotAllowed);
        }
        request_camera_observation();
        if descriptor != matches!(call.call, CameraCall::CommitRemote { .. }) {
            return Err(CameraError::InvalidArgument);
        }
        if let CameraCall::OwnerLost { sender } = &call.call {
            effects.extend(generation.camera.bus_owner_lost(
                origin.peer.pid,
                origin.peer.start_ticks,
                sender,
            ));
            effects.push(CameraEffect::Reply {
                request,
                reply: CameraReply::Cancelled,
            });
            return Ok(());
        }
        let process = origin.delegated.as_ref().ok_or(CameraError::NotAllowed)?;
        let sender = match &call.call {
            CameraCall::Access { sender, .. }
            | CameraCall::Cancel { sender, .. }
            | CameraCall::AuthorizeOpen { sender }
            | CameraCall::AbortOpen { sender, .. }
            | CameraCall::CommitRemote { sender, .. } => sender,
            CameraCall::OwnerLost { .. } => unreachable!(),
        };
        let owner = CameraOwner {
            instance,
            bus_pid: origin.peer.pid,
            bus_start: origin.peer.start_ticks,
            caller_pid: process.pid,
            caller_start: process.start_ticks,
            sender: sender.clone(),
        };
        if !owner.valid() {
            return Err(CameraError::NotAllowed);
        }
        if matches!(
            call.call,
            CameraCall::AuthorizeOpen { .. } | CameraCall::CommitRemote { .. }
        ) && !generation
            .camera
            .principal_matches(&owner, principal.as_ref())
        {
            effects.extend(generation.camera.owner_lost(&owner));
            return Err(CameraError::NotAllowed);
        }
        match call.call {
            CameraCall::Access { request_handle, .. } => {
                let display = principal
                    .as_ref()
                    .map_or_else(|| process.program.clone(), |p| p.label.clone());
                if let Some(grant) = generation.camera.access(
                    &prefs,
                    request,
                    request_handle,
                    owner,
                    principal,
                    display,
                )? {
                    effects.push(CameraEffect::Reply {
                        request,
                        reply: CameraReply::Allowed { grant },
                    })
                }
            }
            CameraCall::Cancel { request_handle, .. } => {
                effects.extend(generation.camera.cancel(&owner, &request_handle));
                effects.push(CameraEffect::Reply {
                    request,
                    reply: CameraReply::Cancelled,
                })
            }
            CameraCall::AuthorizeOpen { .. } => {
                let ticket = generation.camera.authorize_open(request, &prefs, &owner)?;
                effects.push(CameraEffect::Reply {
                    request,
                    reply: CameraReply::Open { ticket },
                })
            }
            CameraCall::AbortOpen { ticket, .. } => {
                effects.extend(generation.camera.abort_open(&owner, ticket));
                effects.push(CameraEffect::Reply {
                    request,
                    reply: CameraReply::Cancelled,
                })
            }
            CameraCall::CommitRemote { ticket, .. } => effects.extend(
                generation
                    .camera
                    .commit_remote(&prefs, &owner, ticket, request)?,
            ),
            CameraCall::OwnerLost { .. } => unreachable!(),
        }
        Ok(())
    })();
    if let Err(reason) = work {
        effects.push(CameraEffect::Reply {
            request,
            reply: CameraReply::Refused { reason },
        })
    }
    write_generation_state_if_changed(state, generation);
    camera_effects(state, effects)
}
fn camera_effects(state: &DesktopState, effects: Vec<CameraEffect>) -> DesktopAction {
    let ending: BTreeSet<u64> = effects
        .iter()
        .filter_map(|effect| match effect {
            CameraEffect::EndRegistration { request } => Some(*request),
            _ => None,
        })
        .collect();
    let leases = state
        .service_sockets
        .iter()
        .filter(|lease| ending.contains(&lease.request))
        .cloned()
        .collect::<Vec<_>>();
    let revoke = (!leases.is_empty()).then_some(DesktopAction::RevokeServiceSockets { leases });
    desktop_actions(
        revoke
            .into_iter()
            .chain(effects.into_iter().map(|effect| match effect {
                CameraEffect::Save { tag } => {
                    DesktopAction::SavePersistentState { request: Some(tag) }
                }
                CameraEffect::Reply { request, reply } => {
                    let body = encode_camera(&reply).expect("bounded Camera reply");
                    if generation_state(state).camera.registration_is_live(request) {
                        DesktopAction::SendDesktopServiceEvent { request, body }
                    } else {
                        DesktopAction::AnswerDesktopServiceRequest { request, body }
                    }
                }
                CameraEffect::SettingsReply { request, reply } => {
                    let pending = matches!(reply.result, CameraSettingsResult::Pending { .. });
                    let body = encode_camera(&reply).expect("bounded Camera Settings reply");
                    if pending {
                        DesktopAction::SendDesktopServiceEvent { request, body }
                    } else {
                        DesktopAction::AnswerDesktopServiceRequest { request, body }
                    }
                }
                CameraEffect::Adopt { request, instance } => DesktopAction::AdoptServiceSocket {
                    request,
                    application_instance: instance,
                },
                CameraEffect::EndRegistration { request } => {
                    DesktopAction::AnswerDesktopServiceRequest {
                        request,
                        body: encode_camera(&CameraReply::Cancelled).expect("bounded cancellation"),
                    }
                }
            })),
    )
}

pub(crate) fn camera_socket_adopted(
    state: &mut DesktopState,
    request: u64,
    instance: DesktopApplicationInstance,
    outcome: seeddesk_core::desktop_protocol::DesktopServiceSocketOutcome,
) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    let lease = match outcome {
        seeddesk_core::desktop_protocol::DesktopServiceSocketOutcome::Adopted { lease } => {
            Some(lease.id)
        }
        seeddesk_core::desktop_protocol::DesktopServiceSocketOutcome::Refused { .. } => None,
    };
    let effects = generation.camera.adopted(request, instance, lease);
    write_generation_state_if_changed(state, generation);
    camera_effects(state, effects)
}
pub(crate) fn camera_socket_revoked(
    state: &mut DesktopState,
    lease: seeddesk_core::desktop_protocol::DesktopServiceSocketLease,
) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    generation.camera.lease_revoked(lease.id);
    write_generation_state_if_changed(state, generation);
    DesktopAction::None
}
pub(crate) fn camera_verified_principal(
    principal: &seeddesk_core::service_principal::DesktopServicePrincipal,
) -> Option<CameraVerifiedPrincipal> {
    let id = principal.permission_key().ok()?;
    let application = principal.application_id();
    let label = super::catalog_applications()
        .iter()
        .find(|app| app.id == application)
        .map_or_else(|| application.to_owned(), |app| app.title.clone());
    Some(CameraVerifiedPrincipal { id, label })
}
pub(crate) fn observe_camera_backend(state: &mut DesktopState) -> DesktopAction {
    #[cfg(test)]
    {
        let _ = state;
        DesktopAction::None
    }
    #[cfg(not(test))]
    {
        if !CAMERA_OBSERVATION_REQUESTED.with(|requested| requested.get())
            && !generation_state(state).camera.has_work()
        {
            return DesktopAction::None;
        }
        thread_local! {static OBSERVER:std::cell::RefCell<Option<(crate::camera_observer::Observer,std::sync::Arc<crate::camera_observer::Wake>)>>=const {std::cell::RefCell::new(None)};}
        let observed = OBSERVER.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.is_none() {
                let Ok(wake) = crate::camera_observer::Wake::new() else {
                    return Some((CameraBackendStatus::Unavailable, 0));
                };
                let Ok(observer) = crate::camera_observer::Observer::new(wake.clone()) else {
                    return Some((CameraBackendStatus::Unavailable, 0));
                };
                *slot = Some((observer, wake));
            }
            let (observer, wake) = slot.as_ref().expect("initialized observer");
            wake.drain();
            observer.snapshot()
        });
        apply_backend_observation(state, observed)
    }
}

fn apply_backend_observation(
    state: &mut DesktopState,
    observed: Option<(CameraBackendStatus, u64)>,
) -> DesktopAction {
    match observed {
        None => DesktopAction::None,
        Some((status, epoch)) => {
            let epoch = if epoch == 0 {
                generation_state(state).camera.backend_epoch()
            } else {
                epoch
            };
            camera_backend_observed(state, status, epoch)
        }
    }
}

/// Migration checks exact immutable broker lease facts. A revocation event may
/// arrive beside removal of its fact; event ingress alone allows that gap.
pub(crate) fn validate_camera_leases(state: &DesktopState, await_revocations: bool) -> bool {
    let generation = generation_state(state);
    let valid = generation
        .camera
        .remote_claims()
        .all(|(registration, instance, lease)| {
            lease.is_none_or(
                |id| match state.service_sockets.iter().find(|fact| fact.id == id) {
                    Some(fact) => {
                        fact.request == registration && fact.application_instance == instance
                    }
                    None => await_revocations,
                },
            )
        });
    valid
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_portal_policy::camera_policy::fixture::*;
    #[test]
    fn camera_adoption_callbacks_ignore_generic_leases_and_clean_exact_cancelled_custody() {
        use seeddesk_core::desktop_protocol::{
            DesktopServiceSocketLease, DesktopServiceSocketOutcome,
        };
        let mut state = super::super::tests::desk_state();
        let unrelated = DesktopServiceSocketLease {
            id: 900,
            request: 901,
            application_instance: owner(9).instance,
        };
        state.service_sockets.push(unrelated);
        assert_eq!(
            camera_socket_adopted(
                &mut state,
                901,
                unrelated.application_instance,
                DesktopServiceSocketOutcome::Adopted { lease: unrelated }
            ),
            DesktopAction::None
        );
        assert_eq!(state.service_sockets, vec![unrelated]);
        let mut a = ready();
        let mut prefs = CameraPreferences::default();
        let caller = owner(1);
        allow(&mut a, &mut prefs, caller.clone());
        let ticket = a.authorize_open(50, &prefs, &caller).unwrap();
        a.commit_remote(&prefs, &caller, ticket, 100).unwrap();
        let mut success = a.clone();
        success.adopted(100, caller.instance, Some(500));
        assert!((counts(&success).2 == 0));
        let mut refused = a.clone();
        refused.adopted(100, caller.instance, None);
        assert!((counts(&refused).2 == 0));
        assert!((counts(&refused).1 == 0));
        let mut legacy = serde_json::to_value(&a).unwrap();
        legacy.as_object_mut().unwrap().remove("adoptions");
        let mut legacy: CameraAuthority = serde_json::from_value(legacy).unwrap();
        assert!(legacy.validate(&prefs));
        assert!(matches!(
            legacy.adopted(100, caller.instance, Some(500)).as_slice(),
            [CameraEffect::Reply {
                reply: CameraReply::RemoteReady,
                ..
            }]
        ));
        a.set_active(false);
        let mut restored: CameraAuthority =
            serde_json::from_value(serde_json::to_value(a).unwrap()).unwrap();
        assert!(restored.validate(&prefs));
        assert!(restored
            .adopted(100, owner(2).instance, Some(500))
            .is_empty());
        assert_eq!(counts(&restored).2, 1);
        super::super::update_generation_state(&mut state, |generation| {
            generation.camera = restored
        });
        let lease = DesktopServiceSocketLease {
            id: 500,
            request: 100,
            application_instance: caller.instance,
        };
        state.service_sockets.push(lease);
        let canonical = state.service_sockets.clone();
        assert_eq!(
            camera_socket_adopted(
                &mut state,
                901,
                unrelated.application_instance,
                DesktopServiceSocketOutcome::Adopted { lease: unrelated }
            ),
            DesktopAction::None
        );
        assert_eq!(state.service_sockets, canonical);
        let action = camera_socket_adopted(
            &mut state,
            100,
            caller.instance,
            DesktopServiceSocketOutcome::Adopted { lease },
        );
        let DesktopAction::Batch { actions } = action else {
            panic!("late Camera adoption must revoke before ending its registration")
        };
        assert!(
            matches!(actions.first(),Some(DesktopAction::RevokeServiceSockets{leases}) if leases.as_slice()==std::slice::from_ref(&lease))
        );
        assert!(matches!(
            actions.last(),
            Some(DesktopAction::AnswerDesktopServiceRequest { request: 100, .. })
        ));
        assert_eq!(
            camera_socket_adopted(
                &mut state,
                100,
                caller.instance,
                DesktopServiceSocketOutcome::Refused {
                    reason: seeddesk_core::desktop_protocol::DesktopServiceSocketFailure::Capacity
                }
            ),
            DesktopAction::None
        );
        assert!((counts(&generation_state(&state).camera).2 == 0));
        assert_eq!(state.service_sockets[0], unrelated);
    }
    #[test]
    fn camera_unverified_relay_cannot_prompt_or_adopt_a_descriptor() {
        use seeddesk_core::desktop_protocol::{DesktopServiceOrigin, DesktopServiceProcess};
        let mut state = super::super::tests::desk_state();
        state.power.session_active = true;
        camera_backend_observed(&mut state, CameraBackendStatus::Ready, 1);
        let origin = DesktopServiceOrigin {
            installed_program: Default::default(),
            confined_application: None,
            peer: DesktopServiceProcess {
                pid: 40,
                start_ticks: 10,
                program: "not a portal helper".into(),
            },
            delegated: Some(DesktopServiceProcess {
                pid: 41,
                start_ticks: 11,
                program: "Browser".into(),
            }),
            bus_application_id: None,
            service_context: Default::default(),
        };
        let call = CameraRequest::new(CameraCall::Access {
            sender: ":1.2".into(),
            request_handle: camera_request_path(":1.2", "request").unwrap(),
        });
        let action = handle_camera_service(
            &mut state,
            100,
            CameraServiceAdmission {
                application_id: "browser",
                instance: DesktopApplicationInstance::Launch { serial: 1 },
                origin: &origin,
                principal: None,
                authenticated_relay: false,
            },
            &encode_camera(&call).unwrap(),
            false,
        );
        let DesktopAction::AnswerDesktopServiceRequest { body, .. } = action else {
            panic!("unverified relay must receive refusal")
        };
        assert_eq!(
            decode_camera::<CameraReply>(&body).unwrap(),
            CameraReply::Refused {
                reason: CameraError::NotAllowed
            }
        );
        assert!(camera_consent_views(&state).is_empty());
        let call = CameraRequest::new(CameraCall::CommitRemote {
            sender: ":1.2".into(),
            ticket: CameraOpenTicket {
                id: 1,
                grant: 1,
                revision: 1,
                backend_epoch: 1,
            },
        });
        let action = handle_camera_service(
            &mut state,
            101,
            CameraServiceAdmission {
                application_id: "browser",
                instance: DesktopApplicationInstance::Launch { serial: 1 },
                origin: &origin,
                principal: None,
                authenticated_relay: false,
            },
            &encode_camera(&call).unwrap(),
            true,
        );
        assert!(matches!(
            action,
            DesktopAction::AnswerDesktopServiceRequest { .. }
        ));
        assert!((counts(&generation_state(&state).camera).1 == 0));
    }
    #[test]
    fn camera_connecting_observation_preserves_reload_leases_and_cache_is_bounded() {
        let mut state = super::super::tests::desk_state();
        let mut a = ready();
        let mut prefs = CameraPreferences::default();
        let owner = owner(1);
        allow(&mut a, &mut prefs, owner.clone());
        let ticket = a.authorize_open(50, &prefs, &owner).unwrap();
        a.commit_remote(&prefs, &owner, ticket, 20).unwrap();
        a.adopted(20, owner.instance, Some(30));
        super::super::update_generation_state(&mut state, |generation| {
            generation.camera = a.clone()
        });
        let cache = crate::camera_observer::Cache::default();
        let wake = crate::camera_observer::Wake::new().unwrap();
        assert!(matches!(
            apply_backend_observation(&mut state, cache.snapshot()),
            DesktopAction::None
        ));
        cache.publish(&wake, None);
        assert!(matches!(
            apply_backend_observation(&mut state, cache.snapshot()),
            DesktopAction::None
        ));
        assert_eq!(generation_state(&state).camera, a);
        cache.publish(&wake, Some((CameraBackendStatus::Ready, a.backend_epoch())));
        let held = generation_state(&state);
        apply_backend_observation(&mut state, cache.snapshot());
        assert_eq!(generation_state(&state).camera, a);
        assert!(
            std::rc::Rc::ptr_eq(&held, &generation_state(&state)),
            "an unchanged backend observation must not replace the generation state"
        );
        cache.publish(&wake, Some((CameraBackendStatus::Unavailable, 0)));
        apply_backend_observation(&mut state, cache.snapshot());
        assert!((counts(&generation_state(&state).camera).1 == 0));
    }
    #[test]
    fn camera_lock_revokes_exact_broker_facts_before_registration_answers() {
        use seeddesk_core::desktop_protocol::DesktopServiceSocketLease;
        let mut state = super::super::tests::desk_state();
        let mut authority = ready();
        let mut prefs = CameraPreferences::default();
        let owner = owner(1);
        allow(&mut authority, &mut prefs, owner.clone());
        for (registration, lease) in [(100, 500), (101, 501)] {
            let ticket = authority
                .authorize_open(registration + 10, &prefs, &owner)
                .unwrap();
            authority
                .commit_remote(&prefs, &owner, ticket, registration)
                .unwrap();
            authority.adopted(registration, owner.instance, Some(lease));
            state.service_sockets.push(DesktopServiceSocketLease {
                id: lease,
                request: registration,
                application_instance: owner.instance,
            });
        }
        let expected = state.service_sockets.clone();
        state.service_sockets.push(DesktopServiceSocketLease {
            id: 900,
            request: 999,
            application_instance: owner.instance,
        });
        super::super::update_generation_state(&mut state, |generation| {
            generation.camera = authority
        });
        state.power.session_active = false;
        let DesktopAction::Batch { actions } = settle_camera_activity(&mut state) else {
            panic!("lock must revoke then close")
        };
        assert!(
            matches!(&actions[0],DesktopAction::RevokeServiceSockets{leases} if *leases==expected)
        );
        assert!(actions[1..].iter().all(|action|matches!(action,DesktopAction::AnswerDesktopServiceRequest{request,..} if *request!=999)));
        assert_eq!(actions.len(), 4);
        assert!((counts(&generation_state(&state).camera).0 == 0));
        assert!((counts(&generation_state(&state).camera).1 == 0));
    }
    #[test]
    fn camera_settings_pending_is_a_retained_event_and_confirmation_is_terminal() {
        use seeddesk_core::desktop_protocol::{DesktopServiceOrigin, DesktopServiceProcess};
        let mut state = super::super::tests::desk_state();
        state.power.session_active = true;
        let instance = DesktopApplicationInstance::Launch { serial: 10 };
        let window = state.windows.first_mut().expect("Settings window fixture");
        window.application_id = Some(SETTINGS_APPLICATION_ID.into());
        window.application_instance = Some(instance);
        let target = principal();
        let prefs = CameraPreferences {
            entries: vec![CameraPermissionEntry {
                principal: target.id.clone(),
                label: target.label.clone(),
                permission: CameraPermission::Allow,
            }],
        };
        update_persistent_state(&mut state, |p| p.camera = prefs);
        let origin = DesktopServiceOrigin {
            installed_program: Default::default(),
            confined_application: None,
            peer: DesktopServiceProcess {
                pid: 10,
                start_ticks: 11,
                program: "Settings".into(),
            },
            delegated: None,
            bus_application_id: None,
            service_context: Default::default(),
        };
        let body = encode_camera(&CameraSettingsRequest::new(
            CameraSettingsCommand::SetPermission {
                principal: target.id.clone(),
                permission: CameraPermission::Block,
            },
        ))
        .unwrap();
        let action = handle_camera_service(
            &mut state,
            77,
            CameraServiceAdmission {
                application_id: SETTINGS_APPLICATION_ID,
                instance,
                origin: &origin,
                principal: Some(&CameraVerifiedPrincipal {
                    id: "registered:settings".into(),
                    label: "Settings".into(),
                }),
                authenticated_relay: false,
            },
            &body,
            false,
        );
        let DesktopAction::SendDesktopServiceEvent { request: 77, body } = action else {
            panic!("Pending must retain registration")
        };
        let reply = decode_camera::<CameraSettingsReply>(&body).unwrap();
        assert!(reply.validate());
        let CameraSettingsResult::Pending { snapshot } = reply.result else {
            panic!("expected Pending")
        };
        assert_eq!(
            persistent_state(&state).camera.entries[0].permission,
            CameraPermission::Allow
        );
        let view = camera_consent_views(&state).remove(0);
        let action =
            decide_camera_consent(&mut state, &view, CameraConsentChoice::ConfirmChange, true);
        let DesktopAction::SavePersistentState { request: Some(tag) } = action else {
            panic!("confirmation must wait for durable receipt")
        };
        assert!(matches!(
            generation_state(&state).camera.persistence_status(),
            CameraPersistenceStatus::Saving
        ));
        let saved = serde_json::to_value(persistent_state(&state)).unwrap();
        let action = camera_preferences_saved(&mut state, Some(tag), &saved, None);
        let DesktopAction::AnswerDesktopServiceRequest { request: 77, body } = action else {
            panic!("durable receipt must terminate registration")
        };
        let reply = decode_camera::<CameraSettingsReply>(&body).unwrap();
        assert!(reply.validate());
        let CameraSettingsResult::Changed { snapshot: changed } = reply.result else {
            panic!("expected Changed")
        };
        assert!(changed.revision > snapshot.revision);
        assert_eq!(
            persistent_state(&state).camera.entries[0].permission,
            CameraPermission::Block
        );
    }
}

//! Integration of opening services with the existing generation and workers.
use super::*;
use seeddesk_ui::file_manager::DirectoryHandler;

/// Runs only on the FileManager IO worker, never during generation dispatch.
pub(super) fn directory_handler() -> Result<Option<DirectoryHandler>, String> {
    let sources = default_applications::association_sources()?;
    let resolution = default_applications::associations::Snapshot::of(&sources)
        .resolve(default_applications::associations::DIRECTORY_TYPE);
    Ok(directory_choice(&resolution))
}

fn directory_choice(
    resolution: &default_applications::associations::Resolution,
) -> Option<DirectoryHandler> {
    let id = resolution
        .user_choice
        .as_deref()
        .or(resolution.effective.as_deref())?;
    if id.is_empty() {
        return Some(DirectoryHandler::Unavailable {
            reason:
                "Your settings explicitly name no file manager. Choose one in Default Applications."
                    .into(),
        });
    }
    Some(
        match default_applications::associations::seeddesk_application_id(id) {
            Some(application) => DirectoryHandler::App {
                application: application.into(),
            },
            None => DirectoryHandler::Entry {
                desktop_id: id.into(),
            },
        },
    )
}

/// Update only resource_open so writing a whole-generation snapshot cannot undo callback changes to
/// activation state.
pub(super) fn with_resources(
    state: &mut DesktopState,
    operation: impl FnOnce(&mut resource_open::ResourceOpenState, &mut DesktopState) -> DesktopAction,
) -> DesktopAction {
    let mut resources = generation_state(state).resource_open.clone();
    let before = resources.chooser_instances();
    let action = operation(&mut resources, state);
    let after = resources.chooser_instances();
    let wake = resources.next_wake();
    update_generation_state(state, |generation| generation.resource_open = resources);
    let mut actions = vec![action];
    if before != after {
        let mut generation = owned_generation_state(state);
        for instance in before.difference(&after) {
            actions.extend(close_the_question_window(
                state,
                &mut generation,
                Some(*instance),
            ));
        }
        let withdrawn = generation.portal_withdrawn_question_windows;
        update_generation_state(state, |generation| {
            generation.portal_withdrawn_question_windows = withdrawn
        });
    }
    if let Some(wake) = wake {
        request_wake(state, wake);
    }
    desktop_actions(actions)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_resource_portal(
    state: &mut DesktopState,
    request: u64,
    application: String,
    instance: DesktopApplicationInstance,
    origin: DesktopServiceOrigin,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    with_resources(state, |resources, state| {
        resources.handle_portal(
            state,
            request,
            application,
            instance,
            origin,
            body,
            descriptor,
            |state, request, application, instance, origin, path, token| {
                file_manager::reveal_directory(
                    state,
                    request,
                    application,
                    instance,
                    origin,
                    path,
                    token.unwrap_or_default().to_owned(),
                )
            },
        )
    })
}

pub(super) fn handle_resource_choice(
    state: &mut DesktopState,
    request: u64,
    application: &str,
    instance: DesktopApplicationInstance,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    with_resources(state, |resources, _| {
        resources.handle_choice(request, application, instance, body, descriptor)
    })
}

pub(super) fn resource_request_closed(state: &mut DesktopState, request: u64) -> DesktopAction {
    if !generation_state(state).resource_open.active() {
        return DesktopAction::None;
    }
    with_resources(state, |resources, _| resources.request_closed(request))
}

pub(super) fn resource_application_exited(
    state: &mut DesktopState,
    application: &str,
    instance: DesktopApplicationInstance,
) -> DesktopAction {
    if !generation_state(state).resource_open.active() {
        return DesktopAction::None;
    }
    let action = with_resources(state, |resources, _| {
        resources.application_exited(application, instance)
    });
    if application == FILE_EXPLORER_APPLICATION_ID {
        // This exact launch is over, so no arriving window can still need its
        // cancellation. Keep the bounded queue for genuinely arriving tasks.
        update_generation_state(state, |generation| {
            generation
                .portal_withdrawn_question_windows
                .retain(|pending| *pending != instance)
        });
    }
    action
}

pub(super) fn advance_resources(
    state: &mut DesktopState,
    elapsed: u64,
    withdraw: bool,
) -> DesktopAction {
    let generation = generation_state(state);
    let locked = withdraw || generation.locked();
    if !generation.resource_open.active()
        || (!locked && generation.resource_open.next_wake().is_none())
    {
        return DesktopAction::None;
    }
    with_resources(state, |resources, _| resources.advance(locked, elapsed))
}

pub(super) fn schedule_resources(state: &mut DesktopState) {
    if let Some(wake) = generation_state(state).resource_open.next_wake() {
        request_wake(state, wake);
    }
}

pub(super) const OPEN_WEB_ADDRESS_SERVICE: &str = "open_web_address";
pub(super) const OPEN_WEB_ADDRESS_SERVICE_VERSION: u32 = 1;
const MAX_WEB_ADDRESS_BYTES: usize = 4096;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OpenWebAddressServiceRequest {
    pub(super) service: String,
    pub(super) version: u32,
    pub(super) address: String,
    /// The token the desktop issued for the press that asked, which the
    /// browser redeems to bring its window forward.
    pub(super) activation_token: Option<String>,
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum OpenWebAddressServiceReply {
    Opened { version: u32 },
    Unavailable { version: u32, reason: String },
}

fn open_web_address_unavailable(request: u64, reason: &str) -> DesktopAction {
    open_web_address_reply(
        request,
        OpenWebAddressServiceReply::Unavailable {
            version: OPEN_WEB_ADDRESS_SERVICE_VERSION,
            reason: reason.to_owned(),
        },
    )
}

fn open_web_address_reply(request: u64, reply: OpenWebAddressServiceReply) -> DesktopAction {
    json_service_reply(request, reply)
}

fn valid_web_address(address: &str) -> bool {
    let lowered = address.get(..8).unwrap_or(address).to_ascii_lowercase();
    let rest = if lowered.starts_with("https://") {
        &address[8..]
    } else if lowered.starts_with("http://") {
        &address[7..]
    } else {
        return false;
    };
    !rest.is_empty()
        && address.len() <= MAX_WEB_ADDRESS_BYTES
        && !address
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
}

/// Route through the file opener so the browser inherits the launcher's session bus and keyring
/// bridge, which the Mutator lacks.
pub(super) fn handle_mutator_web_address_request(
    state: &DesktopState,
    request: u64,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    let Some(call) =
        decode_service_call::<OpenWebAddressServiceRequest>(body, descriptor, |call| {
            call.service == OPEN_WEB_ADDRESS_SERVICE
                && call.version == OPEN_WEB_ADDRESS_SERVICE_VERSION
                && valid_web_address(&call.address)
                && call
                    .activation_token
                    .as_deref()
                    .is_none_or(|token| resource_open::valid_activation(Some(token)))
        })
    else {
        return open_web_address_unavailable(
            request,
            "Mutator sent an invalid request to open a web address. Close and reopen Mutator, then try again.",
        );
    };
    let parameters = BTreeMap::from([(OPEN_PATH_PARAMETER.to_owned(), call.address.into_bytes())]);
    if !application_spec(FILE_OPENER_APPLICATION_ID)
        .is_some_and(|spec| validate_launch_parameters(&spec, &parameters).is_ok())
    {
        return open_web_address_unavailable(
            request,
            "SeedDesk could not hand this address to your browser. Copy the address into your browser instead.",
        );
    }
    let Some(output) = output_under_pointer(state) else {
        return open_web_address_unavailable(
            request,
            "SeedDesk could not open your browser because no display is available. Reconnect a display, then try again.",
        );
    };
    let source = match call.activation_token {
        Some(token) => LaunchActivationSource::DesktopServiceRequestWithToken { request, token },
        None => LaunchActivationSource::DesktopServiceRequest { request },
    };
    desktop_actions([
        launch_application_with_activation_source(
            FILE_OPENER_APPLICATION_ID,
            centered_in_work_area(output, OPENED_WINDOW_WIDTH, OPENED_WINDOW_HEIGHT),
            LaunchSize::Program,
            parameters,
            LaunchActivationTarget::SystemSelectedApplication,
            source,
        ),
        open_web_address_reply(
            request,
            OpenWebAddressServiceReply::Opened {
                version: OPEN_WEB_ADDRESS_SERVICE_VERSION,
            },
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::super::tests::{desk_state, hold_catalog};
    use super::*;

    #[test]
    fn default_catalog_route_is_settings_only_and_never_launches() {
        let _catalog = hold_catalog(Vec::new());
        for (caller, source, descriptor, allowed) in [
            (
                SETTINGS_APPLICATION_ID,
                DesktopServiceRequestSource::Application,
                false,
                true,
            ),
            (
                FILE_EXPLORER_APPLICATION_ID,
                DesktopServiceRequestSource::Application,
                false,
                false,
            ),
            (
                FILE_OPENER_APPLICATION_ID,
                DesktopServiceRequestSource::Application,
                false,
                false,
            ),
            (
                "other",
                DesktopServiceRequestSource::Application,
                false,
                false,
            ),
            (
                SETTINGS_APPLICATION_ID,
                DesktopServiceRequestSource::ActiveDesktop,
                false,
                false,
            ),
            (
                SETTINGS_APPLICATION_ID,
                DesktopServiceRequestSource::Application,
                true,
                false,
            ),
        ] {
            let mut state = desk_state();
            let process = seeddesk_core::desktop_protocol::DesktopServiceProcess {
                pid: 42,
                start_ticks: 1,
                program: "fixture".into(),
            };
            let action = handle_desktop_service_request(
                &mut state, 17, source, caller.into(), DesktopApplicationInstance::Launch { serial: 7 },
                DesktopServiceOrigin { installed_program: Default::default(), confined_application: None, peer: process, delegated: None, bus_application_id: None, service_context: BTreeMap::new() },
                br#"{"service":"default_applications","version":1,"operation":"list_type","mime_type":"x-scheme-handler/https"}"#.to_vec(),
                descriptor,
            );
            let DesktopAction::AnswerDesktopServiceRequest { request, body } = action else {
                panic!("a default catalog query must only answer its caller");
            };
            assert_eq!(request, 17);
            let reply: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(
                reply["result"] == "programs",
                allowed,
                "caller={caller} source={source:?} descriptor={descriptor}: {reply}"
            );
        }
    }

    fn web_address_request(
        caller: &str,
        body: serde_json::Value,
        descriptor: bool,
    ) -> (Vec<DesktopAction>, serde_json::Value) {
        let mut state = desk_state();
        let process = seeddesk_core::desktop_protocol::DesktopServiceProcess {
            pid: 42,
            start_ticks: 1,
            program: "fixture".into(),
        };
        let action = handle_desktop_service_request(
            &mut state,
            17,
            DesktopServiceRequestSource::Application,
            caller.into(),
            DesktopApplicationInstance::Launch { serial: 7 },
            DesktopServiceOrigin {
                installed_program: Default::default(),
                confined_application: None,
                peer: process,
                delegated: None,
                bus_application_id: None,
                service_context: BTreeMap::new(),
            },
            serde_json::to_vec(&body).unwrap(),
            descriptor,
        );
        let actions = match action {
            DesktopAction::Batch { actions } => actions,
            action => vec![action],
        };
        let reply = actions
            .iter()
            .find_map(|action| match action {
                DesktopAction::AnswerDesktopServiceRequest { request: 17, body } => {
                    Some(serde_json::from_slice(body).unwrap())
                }
                _ => None,
            })
            .expect("every request to open a web address is answered");
        (actions, reply)
    }

    /// Verifies the Mutator-only `open_web_address` contract: only http/https addresses with an
    /// optional activation token are accepted, and launch always routes through the desktop's file
    /// opener unchanged.
    #[test]
    fn the_mutators_web_address_opens_only_through_the_file_opener() {
        let request = |address: &str, token: Option<&str>| {
            serde_json::json!({
                "service": OPEN_WEB_ADDRESS_SERVICE,
                "version": OPEN_WEB_ADDRESS_SERVICE_VERSION,
                "address": address,
                "activation_token": token,
            })
        };
        let launched = |actions: &[DesktopAction]| {
            actions
                .iter()
                .filter_map(|action| match action {
                    DesktopAction::LaunchApplication {
                        application_id,
                        parameters,
                        activation_target,
                        activation_source,
                        ..
                    } => Some((
                        application_id.clone(),
                        parameters.get(OPEN_PATH_PARAMETER).cloned(),
                        activation_target.clone(),
                        activation_source.clone(),
                    )),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        for (token, source) in [
            (
                Some("press-token"),
                LaunchActivationSource::DesktopServiceRequestWithToken {
                    request: 17,
                    token: "press-token".into(),
                },
            ),
            (
                None,
                LaunchActivationSource::DesktopServiceRequest { request: 17 },
            ),
        ] {
            let address = "HTTPS://example.test/a%2Fb?q=exact#part";
            let (actions, reply) =
                web_address_request(MUTATOR_APPLICATION_ID, request(address, token), false);
            assert_eq!(reply["result"], "opened", "{reply}");
            assert_eq!(
                launched(&actions),
                [(
                    FILE_OPENER_APPLICATION_ID.to_owned(),
                    Some(address.as_bytes().to_vec()),
                    LaunchActivationTarget::SystemSelectedApplication,
                    source,
                )]
            );
        }

        for (caller, body, descriptor) in [
            (
                MUTATOR_APPLICATION_ID,
                request("file:///etc/shadow", None),
                false,
            ),
            (MUTATOR_APPLICATION_ID, request("vscode://x", None), false),
            (MUTATOR_APPLICATION_ID, request("https://", None), false),
            (
                MUTATOR_APPLICATION_ID,
                request("https://exa mple.test", None),
                false,
            ),
            (
                MUTATOR_APPLICATION_ID,
                request(&format!("https://{}", "a".repeat(4096)), None),
                false,
            ),
            (
                MUTATOR_APPLICATION_ID,
                request("https://example.test/", Some("")),
                false,
            ),
            (
                MUTATOR_APPLICATION_ID,
                request("https://example.test/", None),
                true,
            ),
            (
                MUTATOR_APPLICATION_ID,
                serde_json::json!({"service": OPEN_WEB_ADDRESS_SERVICE, "version": 2,
                    "address": "https://example.test/", "activation_token": null}),
                false,
            ),
            (
                SETTINGS_APPLICATION_ID,
                request("https://example.test/", None),
                false,
            ),
            (
                FILE_EXPLORER_APPLICATION_ID,
                request("https://example.test/", None),
                false,
            ),
        ] {
            let (actions, reply) = web_address_request(caller, body.clone(), descriptor);
            assert_ne!(
                reply["result"], "opened",
                "{caller} {body} {descriptor}: {reply}"
            );
            assert!(
                launched(&actions).is_empty(),
                "{caller} {body} {descriptor} launched {actions:?}"
            );
        }
    }

    #[test]
    fn public_open_uri_service_reports_version_and_requires_original_caller() {
        use crate::dbus::{Message, MessageKind, Value, PROPERTIES_INTERFACE};
        let mut portal =
            crate::portal_dbus::PortalService::new(crate::portal_dbus::test_service::endpoint());
        let call = Message::call(
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            PROPERTIES_INTERFACE,
            "GetAll",
        )
        .with_body(vec![Value::Str("org.freedesktop.portal.OpenURI".into())]);
        let replies = portal
            .handle_from(&call, None)
            .expect("OpenURI owns its property request");
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].kind, MessageKind::MethodReturn);
        let Value::Array { items, .. } = &replies[0].body[0] else {
            panic!("properties dictionary expected")
        };
        assert!(items.iter().any(|entry| matches!(entry, Value::DictEntry(key,value) if key.as_str()==Some("version") && matches!(value.as_ref(),Value::Variant(version) if matches!(version.as_ref(),Value::Uint32(5))))));
        let mut call = Message::call(
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.OpenURI",
            "OpenURI",
        )
        .with_body(vec![
            Value::Str(String::new()),
            Value::Str("https://example.test/".into()),
            Value::Array {
                element: "{sv}".into(),
                items: Vec::new(),
            },
        ]);
        call.sender = Some(":1.20".into());
        assert!(crate::portal_dbus::requires_caller_pid(&call));
        let replies = portal.handle_from(&call, None).unwrap();
        assert_eq!(replies.len(), 1);
        assert_eq!(
            replies[0].kind,
            MessageKind::Error,
            "the portal helper's identity cannot stand in for the original caller"
        );
    }

    #[test]
    fn resource_callback_preserves_the_file_manager_intent_it_queues() {
        let mut explorer = super::super::tests::catalog_app("file-explorer", 800, 600);
        explorer.open_path = true;
        let _catalog = hold_catalog(vec![explorer]);
        let mut state = desk_state();
        let process = seeddesk_core::desktop_protocol::DesktopServiceProcess {
            pid: 42,
            start_ticks: 1,
            program: "fixture".into(),
        };
        let origin = DesktopServiceOrigin {
            installed_program: Default::default(),
            confined_application: None,
            peer: process.clone(),
            delegated: Some(process),
            bus_application_id: None,
            service_context: BTreeMap::new(),
        };
        assert!(file_manager::next_wake(&generation_state(&state).activation).is_none());
        let action = with_resources(&mut state, |_, state| {
            file_manager::reveal_directory(
                state,
                17,
                "requester",
                DesktopApplicationInstance::Launch { serial: 7 },
                &origin,
                PathBuf::from("/folder/exact-item"),
                String::new(),
            )
            .unwrap()
        });
        assert!(matches!(action, DesktopAction::LaunchApplication { .. }));
        assert!(
            file_manager::next_wake(&generation_state(&state).activation).is_some(),
            "writing resource policy erased the reveal callback's pending intent"
        );
    }

    #[test]
    fn directory_defaults_keep_explicit_missing_and_empty_choices() {
        use default_applications::associations::Resolution;
        assert_eq!(directory_choice(&Resolution::default()), None);
        assert_eq!(
            directory_choice(&Resolution {
                effective: Some("seeddesk-file-explorer.desktop".into()),
                ..Default::default()
            }),
            Some(DirectoryHandler::App {
                application: "file-explorer".into()
            })
        );
        assert_eq!(
            directory_choice(&Resolution {
                user_choice: Some("missing.desktop".into()),
                effective: Some("other.desktop".into()),
                ..Default::default()
            }),
            Some(DirectoryHandler::Entry {
                desktop_id: "missing.desktop".into()
            })
        );
        assert!(matches!(
            directory_choice(&Resolution {
                user_choice: Some(String::new()),
                effective: Some("other.desktop".into()),
                ..Default::default()
            }),
            Some(DirectoryHandler::Unavailable { .. })
        ));
    }

    #[test]
    fn repository_directory_choice_carries_full_identity() {
        use default_applications::associations::Resolution;
        assert_eq!(
            directory_choice(&Resolution {
                user_choice: Some("seeddesk-folders.photos.desktop".into()),
                effective: Some("seeddesk-folders.photos.desktop".into()),
                ..Default::default()
            }),
            Some(DirectoryHandler::App {
                application: "folders.photos".into()
            })
        );
    }
}

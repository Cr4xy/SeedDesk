use super::*;

#[cfg(test)]
mod executable_tests {
    use super::super::tests::{catalog_app, desk_state, hold_catalog};
    use super::*;
    use seeddesk_core::desktop_protocol::DesktopServiceProcess;

    #[test]
    fn failed_or_withdrawn_stream_setup_retires_its_session_and_remote_input_only() {
        fn actions(action: &DesktopAction) -> Vec<&DesktopAction> {
            match action {
                DesktopAction::Batch { actions: batch } => batch.iter().flat_map(actions).collect(),
                action => vec![action],
            }
        }
        for withdrawn in [false, true] {
            let mut state = desk_state();
            let instance = DesktopApplicationInstance::Launch { serial: 7 };
            let handle = "/org/freedesktop/portal/desktop/session/1_20/setup";
            let other = "/org/freedesktop/portal/desktop/session/1_20/long_lived";
            update_generation_state(&mut state, |generation| {
                for (session, capture, input) in [(handle, 101, 201), (other, 102, 202)] {
                    generation.portal_sessions.push(PortalSession {
                        handle: session.into(),
                        application_id: "fixture".into(),
                        application_instance: instance,
                        remote: Some(RemotePortalSession {
                            devices: Some(3),
                            input: Some(input),
                            connected: session == other,
                        }),
                        selection: (session == handle).then_some(PortalSelection {
                            multiple: false,
                            source_types: portal::SOURCE_MONITOR,
                            cursor_mode: portal::CURSOR_HIDDEN,
                        }),
                        start_attempted: true,
                        approved: (session == handle).then_some(PortalApproval {
                            capture,
                            source: DesktopCaptureSource::Monitor {
                                display: "fixture".into(),
                                region: Rect {
                                    x: 0,
                                    y: 0,
                                    width: 800,
                                    height: 600,
                                },
                            },
                            cursor_mode: DesktopCaptureCursorMode::Hidden,
                            scale_percent: 100,
                        }),
                        capture: None,
                        additional_approvals: Vec::new(),
                        additional_captures: BTreeSet::new(),
                        persistence: None,
                    });
                }
                generation.portal_pending.push(PortalPending {
                    broker_request: 301,
                    request_handle: "/org/freedesktop/portal/desktop/request/1_20/start".into(),
                    application_id: "fixture".into(),
                    application_instance: instance,
                    kind: PortalPendingKind::BeginStream {
                        session_handle: handle.into(),
                        capture: 101,
                    },
                });
            });
            let action = if withdrawn {
                portal_service_request_closed(&mut state, 301)
            } else {
                // The broker's accepted capture is already gone when its
                // startup completion reaches the generation.
                portal_capture_started(&mut state, 101)
            };
            let generation = generation_state(&state);
            assert!(generation.portal_pending.is_empty());
            assert_eq!(generation.portal_sessions.len(), 1);
            assert_eq!(generation.portal_sessions[0].handle, other);
            assert_eq!(
                generation.portal_sessions[0].remote.as_ref().unwrap().input,
                Some(202)
            );
            assert_eq!(actions(&action).iter().filter(|action| {
                matches!(action, DesktopAction::StopInputStreams { inputs } if inputs == &vec![201])
            }).count(), 1);
            assert!(matches!(
                portal_capture_started(&mut state, 101),
                DesktopAction::None
            ));
        }
    }

    #[test]
    fn print_attention_admission_uses_the_authenticated_catalogue_and_exact_service_name() {
        let _catalog = hold_catalog(vec![catalog_app("fixture-printing", 800, 600)]);
        let origin = DesktopServiceOrigin {
            installed_program: Default::default(),
            confined_application: None,
            service_context: BTreeMap::new(),
            peer: DesktopServiceProcess {
                pid: 42,
                start_ticks: 42,
                program: "fixture".into(),
            },
            delegated: None,
            bus_application_id: None,
        };
        for (caller, source, service, descriptor, admitted) in [
            (
                "fixture-printing",
                DesktopServiceRequestSource::Application,
                "printing_attention",
                false,
                true,
            ),
            (
                "fixture-unregistered",
                DesktopServiceRequestSource::Application,
                "printing_attention",
                false,
                false,
            ),
            (
                "fixture-printing",
                DesktopServiceRequestSource::Application,
                "printing_attention",
                true,
                false,
            ),
            (
                "fixture-printing",
                DesktopServiceRequestSource::Application,
                "printing_attention_other",
                false,
                false,
            ),
            (
                "fixture-printing",
                DesktopServiceRequestSource::ActiveDesktop,
                "printing_attention",
                false,
                false,
            ),
        ] {
            let mut state = desk_state();
            update_generation_state(&mut state, |generation| {
                crate::printing_attention::register(
                    &mut generation.printing_attention,
                    seeddesk_printing::JobIdentity {
                        destination: "Study".into(),
                        id: 42,
                    },
                )
                .unwrap();
            });
            let action = handle_desktop_service_request(
                &mut state, 101, source, caller.into(), DesktopApplicationInstance::Launch { serial: 7 }, origin.clone(),
                serde_json::to_vec(&serde_json::json!({
                    "service":service, "version":1, "operation":"register", "destination":"Study", "id":42,
                })).unwrap(), descriptor,
            );
            let DesktopAction::AnswerDesktopServiceRequest { body, .. } = action else {
                panic!("service answers");
            };
            let reply: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(
                reply.get("registered").and_then(serde_json::Value::as_bool) == Some(true),
                admitted
            );
            assert!(!generation_state(&state).printing_attention.is_idle());
            let restored: GenerationState =
                serde_json::from_value(state.generation_state.encode()).unwrap();
            assert!(!restored.printing_attention.is_idle());
        }
        let mut older = serde_json::to_value(GenerationState::default()).unwrap();
        older.as_object_mut().unwrap().remove("printing_attention");
        assert!(serde_json::from_value::<GenerationState>(older)
            .unwrap()
            .printing_attention
            .is_idle());
    }

    #[test]
    fn accepted_portal_print_registration_survives_request_retirement_without_new_consent() {
        let origin = DesktopServiceOrigin {
            installed_program: Default::default(),
            confined_application: None,
            service_context: BTreeMap::new(),
            peer: DesktopServiceProcess {
                pid: 42,
                start_ticks: 42,
                program: "fixture-portal".into(),
            },
            delegated: None,
            bus_application_id: None,
        };
        for (id, descriptor, accepted) in [(42, false, true), (42, true, false), (0, false, false)]
        {
            let mut state = desk_state();
            let action = handle_portal_service_request(
                &mut state,
                101,
                "fixture-printing".into(),
                DesktopApplicationInstance::Launch { serial: 7 },
                origin.clone(),
                portal::encode_policy_call(portal::PolicyCall::RegisterAcceptedPrintJob {
                    destination: "Study".into(),
                    id,
                })
                .unwrap(),
                descriptor,
            );
            let DesktopAction::AnswerDesktopServiceRequest { body, .. } = action else {
                panic!("metadata registration answers");
            };
            assert_eq!(
                portal::decode_policy_reply(&body).unwrap() == portal::PolicyReply::Accepted,
                accepted
            );
            assert_eq!(
                !generation_state(&state).printing_attention.is_idle(),
                accepted
            );
            assert!(generation_state(&state).portal_print.is_none());
            assert!(generation_state(&state).portal_print_completions.is_empty());
        }
    }

    #[test]
    fn only_the_shared_gvfs_owner_can_publish_its_writable_bridge() {
        use seeddesk_core::session_filesystems::Operation;
        let mut state = desk_state();
        let origin = DesktopServiceOrigin {
            installed_program: Default::default(),
            confined_application: None,
            service_context: BTreeMap::new(),
            peer: DesktopServiceProcess {
                pid: 42,
                start_ticks: 42,
                program: "fixture-owner".into(),
            },
            delegated: None,
            bus_application_id: None,
        };
        let owner = seeddesk_core::gvfs_protocol::SERVICE_APPLICATION;
        let name = "0123456789abcdef0123456789abcdef".to_owned();
        let mount = |read_only, subtype: &str| Operation::Mount {
            name: name.clone(),
            subtype: subtype.into(),
            read_only,
        };
        for (caller, operation, descriptor, allowed) in [
            (owner, Operation::List, false, true),
            (owner, Operation::List, true, false),
            // The broker mounts with a FUSE device of its own: an offered
            // descriptor is refused.
            (owner, mount(false, "gvfs"), false, true),
            (owner, mount(true, "gvfs"), false, false),
            (owner, mount(false, "sshfs"), false, false),
            (owner, mount(false, "gvfs"), true, false),
            (
                FILE_EXPLORER_APPLICATION_ID,
                mount(false, "gvfs"),
                false,
                false,
            ),
            (
                owner,
                Operation::Unmount {
                    name: name.clone(),
                    identity: 7,
                },
                false,
                true,
            ),
            (
                owner,
                Operation::Unmount {
                    name: name.clone(),
                    identity: 0,
                },
                false,
                false,
            ),
            (
                owner,
                Operation::Unmount {
                    name: "../other".into(),
                    identity: 7,
                },
                false,
                false,
            ),
            (
                owner,
                Operation::ShareUserSocket {
                    source: "/tmp/other-bus".into(),
                },
                false,
                false,
            ),
            (
                seeddesk_core::network_locations_protocol::SERVICE_APPLICATION,
                mount(false, "sshfs"),
                false,
                true,
            ),
            (
                seeddesk_core::network_locations_protocol::SERVICE_APPLICATION,
                mount(false, "sshfs"),
                true,
                false,
            ),
            (
                seeddesk_core::network_locations_protocol::SERVICE_APPLICATION,
                Operation::ShareUserSocket {
                    source: "/tmp/ssh-agent/agent.1".into(),
                },
                false,
                true,
            ),
        ] {
            let action = handle_desktop_service_request(
                &mut state,
                101,
                DesktopServiceRequestSource::Application,
                caller.into(),
                DesktopApplicationInstance::Launch { serial: 7 },
                origin.clone(),
                serde_json::to_vec(&serde_json::json!({
                    "service": "session_filesystem",
                    "operation": operation,
                }))
                .unwrap(),
                descriptor,
            );
            assert_eq!(
                matches!(
                    action,
                    DesktopAction::SessionFilesystem { request: 101, .. }
                ),
                allowed,
                "caller={caller}, operation={operation:?}, descriptor={descriptor}",
            );
        }
    }

    #[test]
    fn appearance_preview_restoration_requires_the_immutable_mutator_application_identity() {
        use seeddesk_ui::appearance::service::{Operation, Reply, Request};
        let mut state = desk_state();
        let origin = DesktopServiceOrigin {
            installed_program: Default::default(),
            confined_application: None,
            service_context: BTreeMap::new(),
            peer: DesktopServiceProcess {
                pid: 42,
                start_ticks: 42,
                program: "fixture".into(),
            },
            delegated: None,
            bus_application_id: None,
        };
        for (identity, allowed) in [
            (MUTATOR_APPLICATION_ID, true),
            (SETTINGS_APPLICATION_ID, true),
            (FILE_EXPLORER_APPLICATION_ID, true),
            ("fixture-unrelated", false),
        ] {
            let action = handle_desktop_service_request(
                &mut state,
                1,
                DesktopServiceRequestSource::Application,
                identity.into(),
                DesktopApplicationInstance::Launch { serial: 1 },
                origin.clone(),
                serde_json::to_vec(&Request::new(Operation::Poll { job: u64::MAX })).unwrap(),
                false,
            );
            let DesktopAction::AnswerDesktopServiceRequest { body, .. } = action else {
                panic!("the service returns an answer");
            };
            assert_eq!(
                serde_json::from_slice::<Reply>(&body).is_ok(),
                allowed,
                "identity {identity}"
            );
        }
    }

    #[test]
    fn executable_export_requires_mutator_and_a_valid_installed_application_request() {
        use seeddesk_core::desktop_service::{
            ApplicationExecutableRequest, APPLICATION_EXECUTABLE_SERVICE,
            APPLICATION_EXECUTABLE_VERSION,
        };
        let _catalog = hold_catalog(vec![catalog_app("file-explorer", 800, 600)]);
        let mut state = desk_state();
        let origin = DesktopServiceOrigin {
            installed_program: Default::default(),
            confined_application: None,
            service_context: BTreeMap::new(),
            peer: DesktopServiceProcess {
                pid: 42,
                start_ticks: 42,
                program: "mutator-host".to_owned(),
            },
            delegated: None,
            bus_application_id: None,
        };
        let body = |version, application: &str| {
            serde_json::to_vec(&ApplicationExecutableRequest {
                service: APPLICATION_EXECUTABLE_SERVICE.to_owned(),
                version,
                application: application.to_owned(),
            })
            .unwrap()
        };
        for (caller, version, application, descriptor, allowed) in [
            (
                MUTATOR_APPLICATION_ID,
                APPLICATION_EXECUTABLE_VERSION,
                "file-explorer",
                false,
                true,
            ),
            (
                FILE_EXPLORER_APPLICATION_ID,
                APPLICATION_EXECUTABLE_VERSION,
                "file-explorer",
                false,
                false,
            ),
            (
                MUTATOR_APPLICATION_ID,
                APPLICATION_EXECUTABLE_VERSION + 1,
                "file-explorer",
                false,
                false,
            ),
            (
                MUTATOR_APPLICATION_ID,
                APPLICATION_EXECUTABLE_VERSION,
                "missing",
                false,
                false,
            ),
            (
                MUTATOR_APPLICATION_ID,
                APPLICATION_EXECUTABLE_VERSION,
                "file-explorer",
                true,
                false,
            ),
        ] {
            let action = handle_desktop_service_request(
                &mut state,
                101,
                DesktopServiceRequestSource::Application,
                caller.to_owned(),
                DesktopApplicationInstance::Launch { serial: 7 },
                origin.clone(),
                body(version, application),
                descriptor,
            );
            assert_eq!(matches!(action, DesktopAction::ExportApplicationExecutable { request: 101, .. }), allowed,
                "caller={caller} version={version} application={application} descriptor={descriptor}");
        }
    }
}

pub(super) fn portal_reply(request: u64, reply: portal::PolicyReply) -> DesktopAction {
    let body = portal::encode_policy_reply(reply).expect("serialize bounded portal policy reply");
    DesktopAction::AnswerDesktopServiceRequest { request, body }
}

pub(super) fn portal_refusal(request: u64, reason: portal::Refusal) -> DesktopAction {
    portal_reply(request, portal::PolicyReply::Refused { reason })
}

pub(super) fn desktop_actions(actions: impl IntoIterator<Item = DesktopAction>) -> DesktopAction {
    fn append(actions: &mut Vec<DesktopAction>, action: DesktopAction) {
        match action {
            DesktopAction::None => {}
            DesktopAction::StopInputStreams { inputs } if inputs.is_empty() => {}
            DesktopAction::Batch { actions: nested } => {
                for action in nested {
                    append(actions, action);
                }
            }
            action => actions.push(action),
        }
    }

    let mut flattened = Vec::new();
    for action in actions {
        append(&mut flattened, action);
    }
    let mut actions = flattened;
    match actions.len() {
        0 => DesktopAction::None,
        1 => actions.pop().expect("one action"),
        _ => DesktopAction::Batch { actions },
    }
}

pub(super) fn stop_portal_captures(
    generation: &mut GenerationState,
    captures: BTreeSet<u64>,
) -> DesktopAction {
    generation.stopping_portal_captures.extend(&captures);
    let mut captures = captures.into_iter().collect::<Vec<_>>();
    match captures.len() {
        0 => DesktopAction::None,
        1 => DesktopAction::StopDesktopCapture {
            capture: captures.pop().expect("one portal capture"),
        },
        _ => DesktopAction::StopDesktopCaptures { captures },
    }
}

pub(super) fn valid_portal_handle(handle: &str, kind: &str) -> bool {
    let prefix = format!("/org/freedesktop/portal/desktop/{kind}/");
    handle.len() <= prefix.len() + 2 * portal::MAX_PORTAL_HANDLE_BYTES + 1
        && handle.starts_with(&prefix)
        && handle[prefix.len()..].split('/').count() == 2
        && handle[prefix.len()..].split('/').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
}

pub(super) fn portal_request_handle_in_use(
    generation: &GenerationState,
    application_instance: DesktopApplicationInstance,
    handle: &str,
) -> bool {
    generation
        .resource_open
        .contains_handle(application_instance, handle)
        || generation
            .portal_questions
            .iter()
            .any(|q| q.application_instance == application_instance && q.request_handle() == handle)
        || generation.portal_wallpaper.as_ref().is_some_and(|p| {
            p.application_instance == application_instance && p.request_handle == handle
        })
        || generation.portal_print.as_ref().is_some_and(|p| {
            p.application_instance == application_instance && p.request_handle == handle
        })
        || generation
            .portal_print_completions
            .iter()
            .any(|p| p.application_instance == application_instance && p.request_handle == handle)
        || generation.portal_pending.iter().any(|pending| {
            pending.application_instance == application_instance && pending.request_handle == handle
        })
        || generation.portal_picker.as_ref().is_some_and(|picker| {
            picker.application_instance == application_instance && picker.request_handle == handle
        })
        || generation
            .portal_file_chooser
            .as_ref()
            .is_some_and(|chooser| {
                chooser.application_instance == application_instance
                    && chooser.request_handle == handle
            })
        || generation.portal_file_completions.iter().any(|completion| {
            completion.application_instance == application_instance
                && completion.request_handle == handle
        })
        || generation
            .portal_color
            .as_ref()
            .is_some_and(|color| color.owns(application_instance, handle))
        || generation.portal_screenshots.iter().any(|approval| {
            approval.application_instance == application_instance
                && approval.request_handle == handle
        })
}

pub(super) fn next_portal_capture(
    state: &DesktopState,
    generation: &mut GenerationState,
) -> Option<u64> {
    let first = generation.next_capture.max(1);
    loop {
        let capture = generation.next_capture.max(1);
        generation.next_capture = capture.wrapping_add(1).max(1);
        let used = state
            .captures
            .iter()
            .any(|running| running.capture == capture)
            || generation.portal_sessions.iter().any(|session| {
                session.has_capture(capture)
                    || session.remote.as_ref().and_then(|r| r.input) == Some(capture)
            })
            || generation
                .portal_screenshots
                .iter()
                .any(|screenshot| screenshot.approval.capture == capture)
            || generation
                .portal_color
                .as_ref()
                .is_some_and(|color| color.capture == capture);
        if !used {
            return Some(capture);
        }
        if generation.next_capture == first {
            return None;
        }
    }
}

pub(super) fn portal_source(
    state: &DesktopState,
    choice: &PortalSourceChoice,
) -> Option<(DesktopCaptureSource, u32)> {
    match choice {
        PortalSourceChoice::Monitor { display } => state
            .displays
            .iter()
            .zip(&state.outputs)
            .find(|(candidate, _)| candidate.name == *display)
            .map(|(display, region)| {
                (
                    portal::monitor_source(display.name.clone(), *region),
                    display
                        .mirror_of
                        .as_ref()
                        .and_then(|name| state.displays.iter().find(|source| &source.name == name))
                        .unwrap_or(display)
                        .scale_percent,
                )
            }),
        PortalSourceChoice::Window { window } => state
            .windows
            .iter()
            .find(|candidate| {
                candidate.id == *window
                    && candidate.parent.is_none()
                    && candidate.mapped
                    && candidate.presentation.shown
            })
            .map(|window| {
                let region = window.rectangle;
                (
                    DesktopCaptureSource::Window {
                        window: window.id,
                        region,
                        include_popups: true,
                        chrome: portal_window_chrome(state, window),
                    },
                    recording_scale(state, region, RecordingQuality::High),
                )
            }),
    }
}

pub(super) fn portal_window_chrome(
    state: &DesktopState,
    window: &DesktopWindow,
) -> Vec<SolidSceneElement> {
    let Some(bar) = window_title_bar(window) else {
        return Vec::new();
    };
    let mut chrome = Vec::new();
    for (index, output) in state.outputs.iter().copied().enumerate() {
        if bar.x >= output.right()
            || bar.right() <= output.x
            || bar.y >= output.bottom()
            || bar.bottom() <= output.y
        {
            continue;
        }
        let from = chrome.len();
        push_window_title_bar(
            &mut chrome,
            OutputGrid::of(state, index),
            state,
            window,
            (bar, &[window.rectangle]),
            None,
            SceneDetail::FULL,
        );
        clip_elements_from(&mut chrome, from, &[window.rectangle]);
    }
    chrome
}

pub(super) const OPEN_FILE_SERVICE_VERSION: u32 = 1;
pub(super) const OPEN_DIRECTORY_SERVICE_VERSION: u32 = 1;
pub(super) const REVEAL_ITEM_SERVICE: &str = "reveal_item";
pub(super) const REVEAL_ITEM_SERVICE_VERSION: u32 = 1;
pub(super) const OPEN_TERMINAL_SERVICE_VERSION: u32 = 1;
pub(super) const APPLICATION_LAUNCHER_SERVICE_VERSION: u32 = 1;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OpenFileServiceRequest {
    pub(super) service: String,
    pub(super) version: u32,
    pub(super) mime_type: String,
    pub(super) path: Vec<u8>,
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum OpenFileServiceReply {
    Opened { version: u32, application: String },
    Unavailable { version: u32, reason: String },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OpenDirectoryServiceRequest {
    pub(super) service: String,
    pub(super) version: u32,
    pub(super) path: Vec<u8>,
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum OpenDirectoryServiceReply {
    Opened { version: u32 },
    Unavailable { version: u32, reason: String },
}

/// The Mutator asking File Explorer to show one file of a transcript link,
/// selected in its folder. `startup_id` is the activation token of the press
/// that followed the link, or empty.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RevealItemServiceRequest {
    pub(super) service: String,
    pub(super) version: u32,
    pub(super) path: Vec<u8>,
    #[serde(default)]
    pub(super) startup_id: String,
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum RevealItemServiceReply {
    Shown { version: u32 },
    Unavailable { version: u32, reason: String },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OpenTerminalServiceRequest {
    pub(super) service: String,
    pub(super) version: u32,
    pub(super) path: Vec<u8>,
    /// Argv to run inside the terminal (empty opens a bare shell, e.g. Open terminal here).
    /// Kept as an argv vector rather than a shell line so arguments with spaces are never re-split.
    #[serde(default)]
    pub(super) command: Vec<Vec<u8>>,
    /// What the terminal is for, when the one asking says so. Only the
    /// Mutator may, and only `AGENT_LAUNCH_PURPOSE` for a command: SeedTerm
    /// then marks that tab's control group as an agent's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) purpose: Option<String>,
}

/// How many arguments one terminal command may carry, and how long the whole
/// of it may be. Both stand far above a real command while keeping a request
/// inside the bounded service packet.
pub(super) const MAX_TERMINAL_COMMAND_ARGUMENTS: usize = 64;
pub(super) const MAX_TERMINAL_COMMAND_BYTES: usize = 8 * 1024;

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum OpenTerminalServiceReply {
    Opened { version: u32 },
    Unavailable { version: u32, reason: String },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ApplicationLauncherRequest {
    /// SeedTerm's one startup exchange. New SeedTerms use it to receive both
    /// the active command list and any one-shot editable text the desktop
    /// prepared for this launch. Older SeedTerms keep using `List` unchanged.
    Prepare {
        service: String,
        version: u32,
    },
    List {
        service: String,
        version: u32,
    },
    LaunchCommand {
        service: String,
        version: u32,
        application: String,
        arguments: Vec<String>,
    },
    Launch {
        service: String,
        version: u32,
        application: String,
    },
}

#[derive(Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum ApplicationLauncherReply {
    Prepared {
        version: u32,
        applications: Vec<String>,
        draft: Option<String>,
    },
    Applications {
        version: u32,
        applications: Vec<String>,
    },
    Launched {
        version: u32,
        application: String,
    },
    Unavailable {
        version: u32,
        reason: String,
    },
}

pub(super) fn open_file_unavailable(request: u64, reason: impl Into<String>) -> DesktopAction {
    json_service_reply(
        request,
        OpenFileServiceReply::Unavailable {
            version: OPEN_FILE_SERVICE_VERSION,
            reason: reason.into(),
        },
    )
}

pub(super) fn open_directory_unavailable(request: u64, reason: impl Into<String>) -> DesktopAction {
    json_service_reply(
        request,
        OpenDirectoryServiceReply::Unavailable {
            version: OPEN_DIRECTORY_SERVICE_VERSION,
            reason: reason.into(),
        },
    )
}

pub(super) fn open_terminal_unavailable(request: u64, reason: impl Into<String>) -> DesktopAction {
    json_service_reply(
        request,
        OpenTerminalServiceReply::Unavailable {
            version: OPEN_TERMINAL_SERVICE_VERSION,
            reason: reason.into(),
        },
    )
}

pub(super) fn application_launcher_unavailable(
    request: u64,
    reason: impl Into<String>,
) -> DesktopAction {
    json_service_reply(
        request,
        ApplicationLauncherReply::Unavailable {
            version: APPLICATION_LAUNCHER_SERVICE_VERSION,
            reason: reason.into(),
        },
    )
}

/// Handles SeedTerm private command links and File Explorer's pre-checked image comparison after
/// caller-identity dispatch.
/// Returning a registry launch keeps command names, catalog membership, and `starts_commands`
/// policy reloadable here rather than in the stable broker.
pub(super) fn handle_application_launcher_request(
    state: &mut DesktopState,
    request: u64,
    body: Vec<u8>,
    descriptor: bool,
    starts_commands: bool,
) -> DesktopAction {
    let Ok(call) = serde_json::from_slice::<ApplicationLauncherRequest>(&body) else {
        return application_launcher_unavailable(
            request,
            "SeedTerm sent an invalid application request. Close and reopen SeedTerm, then try again.",
        );
    };
    let applications = catalog_applications();
    if let ApplicationLauncherRequest::LaunchCommand {
        service,
        version,
        application,
        arguments,
    } = &call
    {
        let Some(application) = applications
            .iter()
            .find(|candidate| candidate.id == *application)
        else {
            return application_launcher_unavailable(
                request,
                "That application is no longer available.",
            );
        };
        if !starts_commands {
            return application_launcher_unavailable(request, UNPROVEN_PROGRAM_START);
        }
        if descriptor
            || service != "application_launcher"
            || *version != APPLICATION_LAUNCHER_SERVICE_VERSION
            || !application.command_argv
            || arguments.is_empty()
        {
            return application_launcher_unavailable(
                request,
                "This application cannot accept that command.",
            );
        }
        // The registry validates the encoded launch value. Validate the argv
        // it carries too, using the receiving app shell's command contract.
        if arguments.len() > 64
            || arguments[0].is_empty()
            || arguments.iter().any(|argument| argument.contains('\0'))
        {
            return application_launcher_unavailable(
                request,
                "That application command contains an invalid argument.",
            );
        }
        let parameters = BTreeMap::from([(
            REPOSITORY_APP_COMMAND_ARGV_PARAMETER.to_owned(),
            serde_json::to_vec(arguments).expect("serialize command arguments"),
        )]);
        if validate_launch_parameters(&repository_program_spec(application), &parameters).is_err() {
            return application_launcher_unavailable(
                request,
                "That application command is invalid or too long.",
            );
        }
        let Some(rectangle) = application_placement(
            state.pointer,
            &sized_outputs(state),
            application.width,
            application.height,
        ) else {
            return application_launcher_unavailable(
                request,
                "No display is available to open this application.",
            );
        };
        return desktop_actions([
            launch_application_from_service(
                &application.id,
                rectangle,
                LaunchSize::Desktop,
                parameters,
                request,
            ),
            json_service_reply(
                request,
                ApplicationLauncherReply::Launched {
                    version: APPLICATION_LAUNCHER_SERVICE_VERSION,
                    application: application.id.clone(),
                },
            ),
        ]);
    }
    match call {
        ApplicationLauncherRequest::Prepare { service, version }
            if !descriptor
                && service == "application_launcher"
                && version == APPLICATION_LAUNCHER_SERVICE_VERSION =>
        {
            let mut applications = applications
                .iter()
                .map(|application| application.id.clone())
                .collect::<Vec<_>>();
            applications.sort_unstable();
            let waiting = generation_state(state);
            let pending = waiting.pending_terminal_command.clone();
            let typed = waiting.pending_terminal_draft.clone();
            let draft = pending
                .as_ref()
                .and_then(TerminalCommand::text)
                .or_else(|| typed.clone());
            if pending.is_some() || typed.is_some() {
                update_generation_state(state, |generation| {
                    generation.pending_terminal_command = None;
                    generation.pending_terminal_draft = None;
                });
            }
            json_service_reply(
                request,
                ApplicationLauncherReply::Prepared {
                    version: APPLICATION_LAUNCHER_SERVICE_VERSION,
                    applications,
                    draft,
                },
            )
        }
        ApplicationLauncherRequest::List { service, version }
            if !descriptor
                && service == "application_launcher"
                && version == APPLICATION_LAUNCHER_SERVICE_VERSION =>
        {
            let mut applications = applications
                .iter()
                .map(|application| application.id.clone())
                .collect::<Vec<_>>();
            applications.sort_unstable();
            json_service_reply(
                request,
                ApplicationLauncherReply::Applications {
                    version: APPLICATION_LAUNCHER_SERVICE_VERSION,
                    applications,
                },
            )
        }
        ApplicationLauncherRequest::Launch {
            service,
            version,
            application,
        } if !descriptor
            && service == "application_launcher"
            && version == APPLICATION_LAUNCHER_SERVICE_VERSION =>
        {
            let Some(catalog_application) = applications
                .iter()
                .find(|candidate| candidate.id == application)
            else {
                return application_launcher_unavailable(
                    request,
                    "That SeedDesk app is no longer available. Close and reopen SeedTerm to refresh its application commands.",
                );
            };
            let Some(rectangle) = application_placement(
                state.pointer,
                &sized_outputs(state),
                catalog_application.width,
                catalog_application.height,
            ) else {
                return application_launcher_unavailable(
                    request,
                    format!(
                        "SeedDesk could not place {} because no display is available. Reconnect a display, then try again.",
                        catalog_application.title
                    ),
                );
            };
            desktop_actions([
                launch_application_from_service(
                    &catalog_application.id,
                    rectangle,
                    LaunchSize::Desktop,
                    BTreeMap::new(),
                    request,
                ),
                json_service_reply(
                    request,
                    ApplicationLauncherReply::Launched {
                        version: APPLICATION_LAUNCHER_SERVICE_VERSION,
                        application: catalog_application.id.clone(),
                    },
                ),
            ])
        }
        ApplicationLauncherRequest::LaunchCommand { .. }
        | ApplicationLauncherRequest::Prepare { .. }
        | ApplicationLauncherRequest::List { .. }
        | ApplicationLauncherRequest::Launch { .. } => application_launcher_unavailable(
            request,
            "SeedTerm and the desktop do not agree about application commands. Close and reopen SeedTerm, then try again.",
        ),
    }
}

/// Resolves the default repository app for an unhandled file from app manifests (extension first,
/// then MIME type) without hardcoding app names in the desktop.
/// The broker sees only an ordinary launch of an authenticated catalog entry.
pub(super) fn seeddesk_file_fallback<'a>(
    catalog: &'a [CatalogApplication],
    mime_type: &str,
    path: &[u8],
) -> Option<&'a CatalogApplication> {
    let extension = Path::new(OsStr::from_bytes(path))
        .extension()
        .and_then(|extension| extension.to_str());
    seeddesk_core::desktop_protocol::repository_app_for_file(catalog, mime_type, extension)
}

/// The service Task Manager names the applications it measured with: every
/// catalog entry's identifier and the title its manifest gives it, so a row
/// reads as the person knows the app rather than as its identifier.
pub(super) const APPLICATION_TITLES_SERVICE: &str = "application_titles";

pub(super) fn handle_application_titles_service(
    request: u64,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Call {
        service: String,
        version: u32,
    }
    let asked = decode_service_call::<Call>(body, descriptor, |call| {
        call.service == APPLICATION_TITLES_SERVICE && call.version == 1
    })
    .is_some();
    let reply = if asked {
        let titles = catalog_applications()
            .iter()
            .map(|application| (application.id.clone(), application.title.clone()))
            .collect::<BTreeMap<_, _>>();
        serde_json::json!({ "result": "application_titles", "version": 1, "titles": titles })
    } else {
        serde_json::json!({
            "result": "unavailable",
            "version": 1,
            "reason": "SeedDesk could not answer this request for application names.",
        })
    };
    json_service_reply(request, reply)
}

/// Whether one terminal command is a vector this desktop will pass on: a
/// nonempty program followed by arguments that may be empty, none holding a zero byte,
/// which is what would reach the program cut short at a place nobody chose.
pub(super) fn valid_terminal_command(command: &[Vec<u8>]) -> bool {
    command.len() <= MAX_TERMINAL_COMMAND_ARGUMENTS
        && command.iter().map(Vec::len).sum::<usize>() <= MAX_TERMINAL_COMMAND_BYTES
        && command.iter().all(|argument| !argument.contains(&0))
        && !command.first().is_some_and(Vec::is_empty)
}

pub(super) fn valid_absolute_launch_path(path: &[u8]) -> bool {
    let path = Path::new(OsStr::from_bytes(path));
    !path.as_os_str().is_empty()
        && path.as_os_str().as_bytes().len() <= MAX_LAUNCH_PARAMETER_BYTES
        && !path.as_os_str().as_bytes().contains(&0)
        && path.is_absolute()
}

pub(super) fn valid_open_file_request(call: &OpenFileServiceRequest, descriptor: bool) -> bool {
    call.service == "open_file"
        && call.version == OPEN_FILE_SERVICE_VERSION
        && !descriptor
        && valid_absolute_launch_path(&call.path)
        && call.mime_type.len() <= 255
        && call
            .mime_type
            .split_once('/')
            .is_some_and(|(kind, subtype)| {
                !kind.is_empty()
                    && !subtype.is_empty()
                    && !subtype.contains('/')
                    && call
                        .mime_type
                        .bytes()
                        .all(|byte| byte.is_ascii_graphic() && byte != b';')
            })
}

pub(super) fn handle_open_directory_service_request(
    state: &DesktopState,
    request: u64,
    body: Vec<u8>,
    descriptor: bool,
) -> DesktopAction {
    let Some(call) =
        decode_service_call::<OpenDirectoryServiceRequest>(&body, descriptor, |call| {
            call.service == "open_directory"
                && call.version == OPEN_DIRECTORY_SERVICE_VERSION
                && valid_absolute_launch_path(&call.path)
        })
    else {
        return open_directory_unavailable(
            request,
            "Mutator sent an invalid folder request. Close and reopen Mutator, then try again.",
        );
    };
    open_directory_from_service(state, request, call.path)
}

pub(super) fn open_directory_from_service(
    state: &DesktopState,
    request: u64,
    path: Vec<u8>,
) -> DesktopAction {
    let applications = catalog_applications();
    let Some(application) = applications.iter().find(|application| {
        application.id == FILE_EXPLORER_APPLICATION_ID && application.open_path
    }) else {
        return open_directory_unavailable(
            request,
            "SeedDesk's File Explorer is not available to open this folder. Restore File Explorer, then try again.",
        );
    };
    let parameters = BTreeMap::from([(REPOSITORY_APP_OPEN_PATH_PARAMETER.to_owned(), path)]);
    let spec = repository_program_spec(application);
    if validate_launch_parameters(&spec, &parameters).is_err() {
        return open_directory_unavailable(
            request,
            "The folder path is too long for File Explorer. Choose a folder with a shorter path.",
        );
    }
    let Some(rectangle) = application_placement(
        state.pointer,
        &sized_outputs(state),
        application.width,
        application.height,
    ) else {
        return open_directory_unavailable(
            request,
            "SeedDesk could not place File Explorer because no display is available. Reconnect a display, then try again.",
        );
    };
    desktop_actions([
        launch_application_from_service(
            &application.id,
            rectangle,
            LaunchSize::Desktop,
            parameters,
            request,
        ),
        json_service_reply(
            request,
            OpenDirectoryServiceReply::Opened {
                version: OPEN_DIRECTORY_SERVICE_VERSION,
            },
        ),
    ])
}

pub(super) fn reveal_item_unavailable(request: u64, reason: impl Into<String>) -> DesktopAction {
    json_service_reply(
        request,
        RevealItemServiceReply::Unavailable {
            version: REVEAL_ITEM_SERVICE_VERSION,
            reason: reason.into(),
        },
    )
}

/// Show the file a Mutator transcript link names, selected in its folder in
/// File Explorer, for a file the Mutator cannot show itself. File Explorer
/// reads the folder; nothing here touches the filesystem.
pub(super) fn handle_reveal_item_service_request(
    state: &mut DesktopState,
    request: u64,
    instance: DesktopApplicationInstance,
    body: Vec<u8>,
    descriptor: bool,
) -> DesktopAction {
    let Some(call) = decode_service_call::<RevealItemServiceRequest>(&body, descriptor, |call| {
        call.service == REVEAL_ITEM_SERVICE
            && call.version == REVEAL_ITEM_SERVICE_VERSION
            && valid_absolute_launch_path(&call.path)
    }) else {
        return reveal_item_unavailable(
            request,
            "Mutator sent an invalid request to show a file. Close and reopen Mutator, then try again.",
        );
    };
    match file_manager::reveal_mutator_item(state, request, instance, call.path, call.startup_id) {
        Ok(action) => desktop_actions([
            action,
            json_service_reply(
                request,
                RevealItemServiceReply::Shown {
                    version: REVEAL_ITEM_SERVICE_VERSION,
                },
            ),
        ]),
        Err(reason) => reveal_item_unavailable(request, reason),
    }
}

/// Resolves the user's preferred terminal for `xdg-terminal-exec` from authenticated
/// installed-program or file-opener launches so callers never choose an executable path and the
/// stable broker sees a normal launch.
/// File Explorer bypasses this path and names SeedTerm directly via Open with.
pub(super) fn handle_open_terminal_service_request(
    state: &DesktopState,
    request: u64,
    body: Vec<u8>,
    descriptor: bool,
) -> DesktopAction {
    answer_open_terminal_request(state, request, body, descriptor, false, |need| {
        let preferred = preferred_terminals();
        chosen_terminal(&preferred, need).ok_or_else(|| no_terminal_reason(&preferred))
    })
}

/// Opens SeedTerm (ignoring the third-party `xdg-terminal-exec` preference) for Mutator usage-panel
/// CLI launches under the same folder/argv bounds.
/// Only the Mutator may set the agent launch purpose on SeedTerm.
pub(super) fn handle_mutator_terminal_request(
    state: &DesktopState,
    request: u64,
    body: Vec<u8>,
    descriptor: bool,
) -> DesktopAction {
    answer_open_terminal_request(state, request, body, descriptor, true, |need| {
        seedterm(need)
            .map(|application| ChosenTerminal::App(Box::new(application)))
            .ok_or_else(|| {
                "SeedTerm is not available to open this. Restore SeedTerm, then try again."
                    .to_owned()
            })
    })
}

/// The service an app asks SeedTerm to open with one line typed in.
pub(super) const TERMINAL_DRAFT_SERVICE: &str = "terminal_draft";
const TERMINAL_DRAFT_SERVICE_VERSION: u32 = 1;
/// SeedTerm's own bound on a startup draft.
const MAX_TERMINAL_DRAFT_BYTES: usize = 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TerminalDraftServiceRequest {
    pub(super) service: String,
    pub(super) version: u32,
    /// One editable shell line: no line ending, so nothing in it is submitted.
    pub(super) draft: String,
}

/// Whether `draft` can stand at a shell prompt as one line that runs only
/// when the person presses Enter.
pub(super) fn valid_terminal_draft(draft: &str) -> bool {
    !draft.trim().is_empty()
        && draft.len() <= MAX_TERMINAL_DRAFT_BYTES
        && !draft.chars().any(char::is_control)
}

/// Open SeedTerm with the line the caller sent typed in and not run, and
/// answer whether it opened.
pub(super) fn handle_terminal_draft_request(
    state: &mut DesktopState,
    request: u64,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    const INVALID: &str = "That request to open SeedTerm was invalid. Close and reopen the program that made it, then try again.";
    let Some(call) = decode_service_call::<TerminalDraftServiceRequest>(body, descriptor, |call| {
        call.service == TERMINAL_DRAFT_SERVICE
            && call.version == TERMINAL_DRAFT_SERVICE_VERSION
            && valid_terminal_draft(&call.draft)
    }) else {
        return open_terminal_unavailable(request, INVALID);
    };
    let applications = catalog_applications();
    let Some(seedterm) = applications
        .iter()
        .find(|application| application.id == SEEDTERM_APPLICATION_ID)
    else {
        return open_terminal_unavailable(
            request,
            "SeedTerm is not available to open this. Restore SeedTerm, then try again.",
        );
    };
    let Some(output) = output_under_pointer(state) else {
        return open_terminal_unavailable(
            request,
            "SeedDesk could not place SeedTerm because no display is available. Reconnect a display, then try again.",
        );
    };
    update_generation_state(state, |generation| {
        generation.pending_terminal_draft = Some(call.draft);
    });
    desktop_actions([
        launch_catalog_application(seedterm, output),
        json_service_reply(
            request,
            OpenTerminalServiceReply::Opened {
                version: TERMINAL_DRAFT_SERVICE_VERSION,
            },
        ),
    ])
}

fn answer_open_terminal_request(
    state: &DesktopState,
    request: u64,
    body: Vec<u8>,
    descriptor: bool,
    purpose_allowed: bool,
    choose: impl FnOnce(TerminalNeed) -> Result<ChosenTerminal, String>,
) -> DesktopAction {
    let Some(call) = decode_service_call::<OpenTerminalServiceRequest>(&body, descriptor, |call| {
        call.service == "open_terminal"
            && call.version == OPEN_TERMINAL_SERVICE_VERSION
            && valid_absolute_launch_path(&call.path)
            && valid_terminal_command(&call.command)
            && !call.purpose.as_deref().is_some_and(|purpose| {
                !purpose_allowed || purpose != AGENT_LAUNCH_PURPOSE || call.command.is_empty()
            })
    }) else {
        return open_terminal_unavailable(
            request,
            "That request to open a terminal was invalid. Close and reopen the program that made it, then try again.",
        );
    };
    // Nothing starts behind the lock screen: a program may ask at any time,
    // and the person is not there to see what opened.
    if generation_state(state).locked() {
        return open_terminal_unavailable(
            request,
            "The desktop is locked. Unlock it, then try again.",
        );
    }
    let wants_command = !call.command.is_empty();
    let chosen = match choose(if wants_command {
        TerminalNeed::Command
    } else {
        TerminalNeed::Directory
    }) {
        Ok(chosen) => chosen,
        Err(reason) => return open_terminal_unavailable(request, reason),
    };
    let Some(output) = output_under_pointer(state) else {
        return open_terminal_unavailable(
            request,
            format!(
                "SeedDesk could not place {} because no display is available. Reconnect a display, then try again.",
                chosen.name()
            ),
        );
    };
    let pointer = state.pointer;
    let outputs = sized_outputs(state);
    let source = LaunchActivationSource::DesktopServiceRequest { request };
    let launch = if wants_command {
        run_in_terminal(
            &chosen,
            &call.command,
            &call.path,
            output,
            source,
            call.purpose.as_deref(),
        )
    } else {
        open_terminal_at(
            &chosen,
            &call.path,
            |width, height| application_placement(pointer, &outputs, width, height),
            output,
            source,
            Some(request),
        )
    };
    match launch {
        Ok(launch) => desktop_actions([
            launch,
            json_service_reply(
                request,
                OpenTerminalServiceReply::Opened {
                    version: OPEN_TERMINAL_SERVICE_VERSION,
                },
            ),
        ]),
        Err(reason) => open_terminal_unavailable(request, reason),
    }
}

pub(super) fn handle_open_file_service_request(
    state: &mut DesktopState,
    request: u64,
    body: Vec<u8>,
    descriptor: bool,
) -> DesktopAction {
    let Some(call) = decode_service_call::<OpenFileServiceRequest>(&body, descriptor, |call| {
        valid_open_file_request(call, descriptor)
    }) else {
        return open_file_unavailable(
            request,
            "File Explorer sent an invalid open-file request. Close and reopen File Explorer, then try again.",
        );
    };
    let applications = catalog_applications();
    let Some(application) = seeddesk_file_fallback(&applications, &call.mime_type, &call.path)
    else {
        return open_file_unavailable(
            request,
            "No SeedDesk app can open this kind of file. Choose a default application for this file type, or open the file from an app that supports it.",
        );
    };
    let parameters = BTreeMap::from([(
        REPOSITORY_APP_OPEN_PATH_PARAMETER.to_owned(),
        call.path.clone(),
    )]);
    let spec = repository_program_spec(application);
    if validate_launch_parameters(&spec, &parameters).is_err() {
        return open_file_unavailable(
            request,
            format!(
                "SeedDesk could not pass this file to {}. Move it to a shorter path or open it from the app, then try again.",
                application.title
            ),
        );
    }
    if let Some(delivery) =
        activation::open_in_existing_application(state, &application.id, &call.path)
    {
        return desktop_actions([
            delivery,
            json_service_reply(
                request,
                OpenFileServiceReply::Opened {
                    version: OPEN_FILE_SERVICE_VERSION,
                    application: application.title.clone(),
                },
            ),
        ]);
    }
    let Some(rectangle) = application_placement(
        state.pointer,
        &sized_outputs(state),
        application.width,
        application.height,
    ) else {
        return open_file_unavailable(
            request,
            format!(
                "SeedDesk could not place {} because no display is available. Reconnect a display, then try again.",
                application.title
            ),
        );
    };
    desktop_actions([
        launch_application_from_service(
            &application.id,
            rectangle,
            LaunchSize::Desktop,
            parameters,
            request,
        ),
        json_service_reply(
            request,
            OpenFileServiceReply::Opened {
                version: OPEN_FILE_SERVICE_VERSION,
                application: application.title.clone(),
            },
        ),
    ])
}

/// Answer one request from a caller the broker proved nothing about beyond
/// the launch it descends from: what most tests of a service's own policy
/// need. A service that starts a program, or that unlocks the keyring,
/// refuses such a caller.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn handle_desktop_service_request(
    state: &mut DesktopState,
    request: u64,
    source: DesktopServiceRequestSource,
    application_id: String,
    application_instance: DesktopApplicationInstance,
    origin: DesktopServiceOrigin,
    body: Vec<u8>,
    descriptor: bool,
) -> DesktopAction {
    handle_authenticated_desktop_service_request(
        state,
        request,
        source,
        application_id,
        application_instance,
        origin,
        None,
        body,
        descriptor,
    )
}

/// Checks that the caller is the launch's registered principal (same namespaces, cgroup, and
/// `/proc/<pid>/exe`), not a descendant sandbox like Bubblewrap under Mutator or Flatpak under a
/// desktop entry.
/// For `desktop-entry`, `desktop-entry-dbus`, and `file-opener`, the registered program is the
/// session-bus holder itself, which `xdg-terminal-exec` matches.
pub(super) fn caller_is_registered_program(
    principal: Option<&seeddesk_core::service_principal::DesktopServicePrincipal>,
    application_id: &str,
) -> bool {
    matches!(
        principal,
        Some(seeddesk_core::service_principal::DesktopServicePrincipal::Registered { application_id: registered })
            if registered == application_id
    )
}

pub(super) const UNPROVEN_PROGRAM_START: &str = "SeedDesk starts a program only for the program it started itself, and could not confirm that this request came from it. A program running inside a sandbox cannot start one.";

// Keep every field of the broker-authenticated protocol event visible at this
// one authorization dispatch rather than bundling it into a second, weaker
// request shape inside the generation.
#[allow(clippy::too_many_arguments)]
pub(super) fn handle_authenticated_desktop_service_request(
    state: &mut DesktopState,
    request: u64,
    source: DesktopServiceRequestSource,
    application_id: String,
    application_instance: DesktopApplicationInstance,
    origin: DesktopServiceOrigin,
    principal: Option<&seeddesk_core::service_principal::DesktopServicePrincipal>,
    body: Vec<u8>,
    descriptor: bool,
) -> DesktopAction {
    let service = crate::portal_dbus::desktop_service_relay::requested_service(&body);
    if service.as_deref() == Some("desktop_access") {
        return desktop_access::handle(state, request, source, &application_id, &body, descriptor);
    }
    if service.as_deref() == Some(PICTURE_SAVE_SERVICE) {
        return handle_picture_save_request(
            state,
            request,
            source,
            &application_id,
            &body,
            descriptor,
        );
    }
    if service.as_deref() == Some("notification_source") {
        return handle_notification_source_service(
            state,
            request,
            source,
            &application_id,
            application_instance,
            &origin,
            &body,
            descriptor,
        );
    }
    if service.as_deref() == Some(SCREEN_SHARING_SERVICE) {
        if source != DesktopServiceRequestSource::Application
            || application_id != SETTINGS_APPLICATION_ID
        {
            return refuse_screen_sharing_service(request);
        }
        return handle_screen_sharing_service(state, request, &body, descriptor);
    }
    if service.as_deref() == Some(display_service::SERVICE) {
        if source != DesktopServiceRequestSource::Application
            || application_id != SETTINGS_APPLICATION_ID
        {
            return display_service::refuse(request);
        }
        return display_service::handle(state, request, &body, descriptor);
    }
    if service.as_deref() == Some(power_service::SERVICE) {
        if source != DesktopServiceRequestSource::Application
            || application_id != SETTINGS_APPLICATION_ID
        {
            return power_service::refuse(request);
        }
        return power_service::handle(state, request, &body, descriptor);
    }
    if service.as_deref() == Some("notification_preferences") {
        if source != DesktopServiceRequestSource::Application
            || application_id != SETTINGS_APPLICATION_ID
        {
            return refuse_notification_preferences(request);
        }
        return handle_notification_preferences_service(state, request, &body, descriptor);
    }
    if application_id == seeddesk_core::network_locations_protocol::SERVICE_APPLICATION
        || application_id == seeddesk_core::gvfs_protocol::SERVICE_APPLICATION
    {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct FilesystemRequest {
            service: String,
            operation: seeddesk_core::session_filesystems::Operation,
        }
        if let Ok(call) = serde_json::from_slice::<FilesystemRequest>(&body) {
            if call.service == "session_filesystem"
                && filesystem_service_operation_allowed(
                    &application_id,
                    &call.operation,
                    descriptor,
                )
            {
                return DesktopAction::SessionFilesystem {
                    request,
                    operation: call.operation,
                };
            }
        }
        return DesktopAction::AnswerDesktopServiceRequest {
            request,
            body: br#"{"mounts":[],"error":"The filesystem request was refused."}"#.to_vec(),
        };
    }
    let keyring_service = crate::portal_dbus::desktop_service_relay::requested_service(&body);
    // SeedDesk never prompts for a keyring password, but a keyring bridge from an earlier
    // generation may still request `keyring_unlock` or `keyring_unlock_update`.
    // Answering immediately ends its prompt as user-declined.
    if matches!(
        keyring_service.as_deref(),
        Some("keyring_unlock" | "keyring_unlock_update")
    ) {
        return DesktopAction::AnswerDesktopServiceRequest {
            request,
            body: b"{}".to_vec(),
        };
    }
    if source == DesktopServiceRequestSource::ActiveDesktop {
        if !descriptor && body == TRANSFER_WAKE {
            return DesktopAction::AnswerDesktopServiceRequest {
                request,
                body: b"{}".to_vec(),
            };
        }
        // The screen reader's nudge: `answer` carries out what is waiting
        // once this request is answered.
        if !descriptor && is_reader_relay(&body) {
            return DesktopAction::AnswerDesktopServiceRequest {
                request,
                body: b"{}".to_vec(),
            };
        }
        return handle_polkit_service_request(
            state,
            request,
            application_id,
            application_instance,
            origin,
            body,
            descriptor,
        );
    }
    if service.as_deref() == Some(crate::portal_trash::SERVICE) {
        return handle_trash_service_request(
            state,
            request,
            application_id,
            application_instance,
            origin,
            body,
            descriptor,
        );
    }
    if matches!(
        service.as_deref(),
        Some(
            seeddesk_core::camera_portal::CAMERA_SERVICE
                | seeddesk_core::camera_portal::CAMERA_SETTINGS_SERVICE
        )
    ) {
        return handle_camera_service(
            state,
            request,
            CameraServiceAdmission {
                application_id: &application_id,
                instance: application_instance,
                origin: &origin,
                principal: None,
                authenticated_relay: false,
            },
            &body,
            descriptor,
        );
    }
    if service.as_deref() == Some("locale") {
        return handle_locale_service(state, request, &application_id, &body, descriptor);
    }
    if service.as_deref() == Some("resource_accounting") {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct AccountingRequest {
            service: String,
            version: u32,
        }
        let accepted = decode_service_call::<AccountingRequest>(&body, descriptor, |call| {
            call.service == "resource_accounting" && call.version == 1
        })
        .is_some();
        return desktop_actions([
            if accepted {
                DesktopAction::SampleResourceAccounting
            } else {
                DesktopAction::None
            },
            json_service_reply(
                request,
                serde_json::json!({"version":1,"accepted":accepted}),
            ),
        ]);
    }
    // Any repository app may query which of its sections to show; broker-authenticated identity
    // ensures it only receives a bounded section name for that exact application.
    if service.as_deref() == Some(activation::ACTIVATION_SERVICE) {
        return handle_activation_service_request(
            state,
            request,
            application_id,
            application_instance,
            body,
            descriptor,
        );
    }
    match (application_id.as_str(), service.as_deref()) {
        (id, Some("printing_attention")) if catalogued_application(id) => {
            let answer = crate::printing_attention::registration(
                &generation_state(state).printing_attention,
                request,
                &body,
                descriptor,
            );
            answer.map_or(DesktopAction::None, |body| {
                DesktopAction::AnswerDesktopServiceRequest { request, body }
            })
        }
        (TASK_MANAGER_APPLICATION_ID, Some(APPLICATION_TITLES_SERVICE)) => {
            handle_application_titles_service(request, &body, descriptor)
        }
        (SCREEN_READER_APPLICATION_ID, Some("screen_reader")) => {
            handle_screen_reader_service(state, request, &body, descriptor)
        }
        (
            FILE_EXPLORER_APPLICATION_ID | SETTINGS_APPLICATION_ID | MUTATOR_APPLICATION_ID,
            Some("appearance"),
        ) => handle_appearance_service(state, request, application_instance, &body, descriptor),
        (SETTINGS_APPLICATION_ID, Some(seeddesk_ui::accessibility::service::SERVICE)) => {
            handle_accessibility_service(state, request, &body, descriptor)
        }
        (SETTINGS_APPLICATION_ID, Some(default_applications::SERVICE)) => {
            default_applications::handle_service_request(request, &body, descriptor)
        }
        (_, Some(seeddesk_core::resource_choice::PORTAL_SERVICE)) => {
            opening_services::handle_resource_portal(
                state,
                request,
                application_id,
                application_instance,
                origin,
                &body,
                descriptor,
            )
        }
        (FILE_EXPLORER_APPLICATION_ID, Some(seeddesk_core::resource_choice::CHOICE_SERVICE)) => {
            opening_services::handle_resource_choice(
                state,
                request,
                &application_id,
                application_instance,
                &body,
                descriptor,
            )
        }
        (_, Some(seeddesk_ui::file_manager::SERVICE)) => {
            file_manager::handle_file_manager_service_request(
                state,
                request,
                application_id,
                application_instance,
                origin,
                body,
                descriptor,
            )
        }
        (SETTINGS_APPLICATION_ID, Some("autostart")) => {
            handle_autostart_service(state, request, body, descriptor)
        }
        (FILE_EXPLORER_APPLICATION_ID, Some(FILE_CHOOSER_SERVICE)) => {
            handle_file_chooser_service_request(
                state,
                request,
                application_instance,
                body,
                descriptor,
            )
        }
        (FILE_EXPLORER_APPLICATION_ID, Some("open_file")) => {
            handle_open_file_service_request(state, request, body, descriptor)
        }
        // Handles `xdg-terminal-exec` from desktop-started launches; the desktop resolves the
        // user's chosen terminal.
        // Because the command runs unsandboxed as the user, only the launch's holder may ask, never
        // a child sandbox.
        (
            DESKTOP_ENTRY_APPLICATION_ID
            | DESKTOP_ENTRY_DBUS_APPLICATION_ID
            | FILE_OPENER_APPLICATION_ID,
            Some("open_terminal"),
        ) => {
            if !caller_is_registered_program(principal, &application_id) {
                return open_terminal_unavailable(request, UNPROVEN_PROGRAM_START);
            }
            handle_open_terminal_service_request(state, request, body, descriptor)
        }
        // File Explorer's Open with and file-opener default launches must come from those programs
        // directly.
        // Delegated requests (such as a portal relay for a sandboxed app) are refused.
        (FILE_EXPLORER_APPLICATION_ID | FILE_OPENER_APPLICATION_ID, Some("open_with")) => {
            if origin.delegated.is_some() {
                return open_with_unavailable(request, UNPROVEN_PROGRAM_START);
            }
            handle_open_with_service_request(state, request, body, descriptor)
        }
        (
            MUTATOR_APPLICATION_ID,
            Some(seeddesk_core::desktop_service::APPLICATION_EXECUTABLE_SERVICE),
        ) => handle_application_executable_request(request, &body, descriptor),
        (MUTATOR_APPLICATION_ID, Some("open_directory")) => {
            handle_open_directory_service_request(state, request, body, descriptor)
        }
        (MUTATOR_APPLICATION_ID, Some(REVEAL_ITEM_SERVICE)) => handle_reveal_item_service_request(
            state,
            request,
            application_instance,
            body,
            descriptor,
        ),
        // Mutator's Open in CLI launches SeedTerm unsandboxed as the user.
        // Require `caller_is_registered_program` so an agent sandbox descending from Mutator's
        // launch cannot use it.
        (MUTATOR_APPLICATION_ID, Some("open_terminal")) => {
            if !caller_is_registered_program(principal, &application_id) {
                return open_terminal_unavailable(request, UNPROVEN_PROGRAM_START);
            }
            handle_mutator_terminal_request(state, request, body, descriptor)
        }
        // **Keep history** for a machine Task Manager watches: SeedTerm with
        // the installer typed in, for the person to read and run.
        (TASK_MANAGER_APPLICATION_ID, Some(TERMINAL_DRAFT_SERVICE)) => {
            handle_terminal_draft_request(state, request, &body, descriptor)
        }
        // A link in a conversation, or a provider's sign-in page: opened by
        // the desktop's own file opener, behind the same session services
        // as every program the launcher starts.
        (MUTATOR_APPLICATION_ID, Some(opening_services::OPEN_WEB_ADDRESS_SERVICE)) => {
            opening_services::handle_mutator_web_address_request(state, request, &body, descriptor)
        }
        (MUTATOR_APPLICATION_ID, Some(SAVE_FILE_SERVICE)) => handle_save_file_service_request(
            state,
            request,
            application_instance,
            origin,
            body,
            descriptor,
        ),
        // Every Open and Save as of SeedDesk's own applications. The relay
        // authenticated the launch, and the catalog says it is one of them;
        // every other program asks through the portal.
        (id, Some(FILE_QUESTION_SERVICE)) if catalogued_application(id) => {
            handle_file_question_service_request(
                state,
                request,
                application_id,
                application_instance,
                origin,
                body,
                descriptor,
            )
        }
        // Only unsandboxed programs acting for themselves may list and run desktop actions.
        // Delegated requests (such as portal relays for sandboxed or Flatpak apps) are refused; see
        // `handle_desktop_actions_service`.
        (_, Some(DESKTOP_ACTIONS_SERVICE)) => {
            if origin.delegated.is_some() {
                return super::desktop_actions::refused(
                    request,
                    "A program in a sandbox cannot run the desktop's actions.",
                );
            }
            handle_desktop_actions_service(state, request, &body, descriptor)
        }
        (FILE_EXPLORER_APPLICATION_ID, Some("application_launcher")) => {
            // A browser may ask Notepad to compare a selection, never start
            // arbitrary commands or pass a second option to the viewer.
            let allowed = matches!(serde_json::from_slice::<ApplicationLauncherRequest>(&body),
                Ok(ApplicationLauncherRequest::LaunchCommand { application, arguments, .. })
                if application == "notepad" && matches!(arguments.as_slice(), [pair] if pair.starts_with("--compare-images=")));
            if !allowed || !caller_is_registered_program(principal, &application_id) {
                return application_launcher_unavailable(request, UNPROVEN_PROGRAM_START);
            }
            handle_application_launcher_request(state, request, body, descriptor, true)
        }
        (SEEDTERM_APPLICATION_ID | MUTATOR_APPLICATION_ID, Some("application_launcher")) => {
            let starts_commands = caller_is_registered_program(principal, &application_id);
            handle_application_launcher_request(state, request, body, descriptor, starts_commands)
        }
        (SETTINGS_APPLICATION_ID, Some(crate::global_shortcuts::SERVICE)) => {
            handle_shortcut_management(state, request, origin, body, descriptor)
        }
        (_, Some(crate::global_shortcuts::PORTAL_SERVICE)) => handle_global_shortcuts(
            state,
            request,
            application_id,
            application_instance,
            origin,
            body,
            descriptor,
        ),
        (_, Some(crate::portal_dbus::network::SERVICE)) => {
            let status = crate::system_status::status().network;
            let mut action = DesktopAction::None;
            update_generation_state(state, |generation| {
                action = generation.network_monitor.subscribe(
                    request,
                    &body,
                    descriptor,
                    &(&status).into(),
                );
            });
            action
        }
        (SETTINGS_APPLICATION_ID, Some("tablet_devices")) => {
            handle_tablet_service_request(state, request, body, descriptor)
        }
        (SETTINGS_APPLICATION_ID, Some("onscreen_keyboard")) => {
            handle_onscreen_keyboard_service(state, request, &body, descriptor)
        }
        (SETTINGS_APPLICATION_ID, Some("pointer_devices")) => {
            handle_mouse_service_request(state, request, body, descriptor)
        }
        (SETTINGS_APPLICATION_ID, Some("pointer_buttons")) => {
            subscribe_mouse_buttons(state, request, application_instance, &body, descriptor)
        }
        (SETTINGS_APPLICATION_ID, Some(KEYBOARD_SERVICE)) => {
            handle_keyboard_service_request(state, request, body, descriptor)
        }
        (SETTINGS_APPLICATION_ID, Some(DICTATION_SERVICE)) => {
            handle_dictation_settings(state, request, &body, descriptor)
        }
        (DICTATION_APPLICATION_ID, Some(DICTATION_SERVICE)) => {
            handle_dictation_helper(state, request, application_instance, &body, descriptor)
        }
        (SETTINGS_APPLICATION_ID, Some(SHUTDOWN_SHORTCUT_SERVICE)) => {
            handle_shutdown_shortcut_service_request(state, request, &body, descriptor)
        }
        (SETTINGS_APPLICATION_ID, Some(CLIPBOARD_HISTORY_SERVICE)) => {
            handle_clipboard_history_service_request(state, request, &body, descriptor)
        }
        (SETTINGS_APPLICATION_ID, Some(OWN_FILES_SERVICE)) => {
            handle_own_files_service_request(state, request, &body, descriptor)
        }
        (SETTINGS_APPLICATION_ID, Some(TOUCHPAD_GESTURES_SERVICE)) => {
            handle_touchpad_gestures_service_request(state, request, &body, descriptor)
        }
        (SETTINGS_APPLICATION_ID, Some(WINDOW_RULES_SERVICE)) => {
            handle_window_rules_service_request(state, request, &body, descriptor)
        }
        (SETTINGS_APPLICATION_ID, Some(STARTUP_ARRANGEMENTS_SERVICE)) => {
            handle_startup_arrangements_service(state, request, &body, descriptor)
        }
        // Any program may give and get back the data of its own saved
        // windows: the authenticated launch decides which windows are its own.
        (_, Some(STARTUP_STATE_SERVICE)) => handle_startup_state_service(
            state,
            request,
            &application_id,
            application_instance,
            &origin,
            &body,
            descriptor,
        ),
        _ => handle_portal_service_request(
            state,
            request,
            application_id,
            application_instance,
            origin,
            body,
            descriptor,
        ),
    }
}

/// Acknowledge a restored exact subscription with current public facts.
pub(super) fn network_subscription_restored(
    state: &mut DesktopState,
    request: u64,
) -> DesktopAction {
    let status = crate::system_status::status().network;
    let mut action = DesktopAction::None;
    update_generation_state(state, |generation| {
        action = generation
            .network_monitor
            .restored(request, &(&status).into());
    });
    action
}

/// Relay changes on the existing clock without asking the provider anything.
pub(super) fn poll_network_monitor(state: &mut DesktopState) -> DesktopAction {
    let status = crate::system_status::status().network;
    if !generation_state(state)
        .network_monitor
        .changed(&(&status).into())
    {
        return DesktopAction::None;
    }
    let mut actions = Vec::new();
    update_generation_state(state, |generation| {
        actions = generation.network_monitor.poll(&(&status).into());
    });
    desktop_actions(actions)
}

/// Authorizes filesystem recipes for a broker-identified caller: GVfs's aggregate bridge is
/// writable for network-share saves, and backend release is native (not aggregate unmount).
/// Offered descriptors are rejected because the broker mounts with its own FUSE device.
fn filesystem_service_operation_allowed(
    application_id: &str,
    operation: &seeddesk_core::session_filesystems::Operation,
    descriptor: bool,
) -> bool {
    use seeddesk_core::session_filesystems::{valid_name, Operation};
    if descriptor {
        return false;
    }
    if application_id == seeddesk_core::network_locations_protocol::SERVICE_APPLICATION {
        return true;
    }
    if application_id != seeddesk_core::gvfs_protocol::SERVICE_APPLICATION {
        return false;
    }
    match operation {
        Operation::List => true,
        Operation::Mount {
            name,
            subtype,
            read_only,
        } => valid_name(name) && subtype == "gvfs" && !*read_only,
        Operation::Unmount { name, identity } => valid_name(name) && *identity != 0,
        Operation::ShareUserSocket { .. } => false,
    }
}

/// A requesting application receives only an installed payload selected by
/// this generation. The broker owns the registry inode and connection.
pub(super) fn handle_application_executable_request(
    request: u64,
    body: &[u8],
    descriptor: bool,
) -> DesktopAction {
    use seeddesk_core::desktop_service::{
        ApplicationExecutableReply, ApplicationExecutableRequest, APPLICATION_EXECUTABLE_SERVICE,
        APPLICATION_EXECUTABLE_VERSION,
    };
    let application =
        decode_service_call::<ApplicationExecutableRequest>(body, descriptor, |call| {
            call.service == APPLICATION_EXECUTABLE_SERVICE
                && call.version == APPLICATION_EXECUTABLE_VERSION
        })
        .and_then(|call| {
            catalog_applications()
                .iter()
                .any(|application| application.id == call.application)
                .then_some(call.application)
        });
    match application {
        Some(application) => DesktopAction::ExportApplicationExecutable { request, application },
        None => json_service_reply(
            request,
            ApplicationExecutableReply::Unavailable {
                version: APPLICATION_EXECUTABLE_VERSION,
                reason: "The requested application is not available. Restore it in SeedDesk, then try again.".to_owned(),
            },
        ),
    }
}

pub(super) fn handle_portal_service_request(
    state: &mut DesktopState,
    request: u64,
    application_id: String,
    application_instance: DesktopApplicationInstance,
    origin: DesktopServiceOrigin,
    body: Vec<u8>,
    descriptor: bool,
) -> DesktopAction {
    let Ok(call) = portal::decode_policy_call(&body) else {
        return portal_refusal(request, portal::Refusal::InvalidArgument);
    };
    let generation = generation_state(state);
    if generation.has_portal_work()
        && generation.portal_policy_version != portal::POLICY_WIRE_VERSION
    {
        return portal_refusal(request, portal::Refusal::Transport);
    }
    if let Some(action) = queue_portal_question(
        state,
        request,
        &application_id,
        application_instance,
        &origin,
        &call,
        descriptor,
    ) {
        return action;
    }
    handle_portal_service_request_now(
        state,
        request,
        application_id,
        application_instance,
        origin,
        body,
        descriptor,
    )
}

pub(super) fn handle_portal_service_request_now(
    state: &mut DesktopState,
    request: u64,
    application_id: String,
    application_instance: DesktopApplicationInstance,
    origin: DesktopServiceOrigin,
    body: Vec<u8>,
    descriptor: bool,
) -> DesktopAction {
    let Ok(call) = portal::decode_policy_call(&body) else {
        return portal_refusal(request, portal::Refusal::InvalidArgument);
    };
    let remote_create = matches!(call, portal::PolicyCall::CreateRemoteSession { .. });
    let mut generation = owned_generation_state(state);
    if generation.has_portal_work()
        && generation.portal_policy_version != portal::POLICY_WIRE_VERSION
    {
        return portal_refusal(request, portal::Refusal::Transport);
    }
    generation.portal_policy_version = portal::POLICY_WIRE_VERSION;
    let mut focus_parent = None;
    // A remembered program's valid key approves its prepared picker once this
    // request's state is written, exactly as the person's press would.
    let mut approve_remembered = false;
    let action = match call {
        portal::PolicyCall::RegisterAcceptedPrintJob { destination, id } => {
            if descriptor
                || crate::printing_attention::register(
                    &mut generation.printing_attention,
                    seeddesk_printing::JobIdentity { destination, id },
                )
                .is_err()
            {
                portal_refusal(request, portal::Refusal::InvalidArgument)
            } else {
                portal_reply(request, portal::PolicyReply::Accepted)
            }
        }
        portal::PolicyCall::Wallpaper {
            request_handle,
            parent_window,
            target,
            prepared_path,
        } => {
            if descriptor {
                portal_refusal(request, portal::Refusal::InvalidArgument)
            } else {
                match parent_for_request(
                    state,
                    &application_id,
                    application_instance,
                    &parent_window,
                ) {
                    Err(reason) => portal_refusal(request, reason),
                    Ok(parent) => {
                        let action = portal_wallpaper::begin(
                            state,
                            &mut generation,
                            portal_wallpaper::PortalWallpaper {
                                broker_request: request,
                                request_handle,
                                application_id,
                                application_instance,
                                origin,
                                parent,
                                target,
                                prepared_path,
                                applying: false,
                            },
                        );
                        if action == DesktopAction::None {
                            focus_parent = parent;
                        }
                        action
                    }
                }
            }
        }
        portal::PolicyCall::ChoosePrint {
            request_handle,
            request: print_request,
        } => {
            if descriptor
                || !valid_portal_handle(&request_handle, "request")
                || !valid_print_request(&print_request)
                || portal_request_handle_in_use(&generation, application_instance, &request_handle)
            {
                portal_refusal(request, portal::Refusal::InvalidArgument)
            } else if generation.locked() {
                portal_refusal(request, portal::Refusal::Locked)
            } else if portal_dialog_busy(&generation)
                || generation.portal_print_completions.len() >= portal::MAX_PORTAL_REQUESTS
            {
                portal_refusal(request, portal::Refusal::Limit)
            } else {
                match print_parent_for_request(
                    state,
                    &application_id,
                    application_instance,
                    &print_request.parent_window,
                ) {
                    Ok(parent_window) => {
                        focus_parent =
                            parent_window.filter(|&parent| window_may_hold_focus(state, parent));
                        let page_ranges = print_request.render.human_ranges();
                        let range_cursor = page_ranges.len();
                        generation.portal_print = Some(PrintDialog {
                            identity: SurfaceIdentity::new(),
                            broker_request: request,
                            request_handle,
                            application_id,
                            application_instance,
                            origin,
                            parent_window,
                            request: *print_request,
                            wait_micros: 500_000,
                            keyboard_active: true,
                            focus: 0,
                            scroll: 0,
                            page_ranges,
                            range_cursor,
                            range_anchor: range_cursor,
                            range_revision: 0,
                        });
                        DesktopAction::None
                    }
                    Err(reason) => portal_refusal(request, reason),
                }
            }
        }
        portal::PolicyCall::CompletePrint {
            request_handle,
            parent_window,
        } => {
            if descriptor || !valid_portal_handle(&request_handle, "request") {
                portal_refusal(request, portal::Refusal::InvalidArgument)
            } else if generation.locked() {
                portal_refusal(request, portal::Refusal::Locked)
            } else if let Err(reason) = print_parent_for_request(
                state,
                &application_id,
                application_instance,
                &parent_window,
            ) {
                portal_refusal(request, reason)
            } else if let Some(index) = generation.portal_print_completions.iter().position(|c| {
                c.request_handle == request_handle
                    && c.application_instance == application_instance
                    && c.application_id == application_id
            }) {
                generation.portal_print_completions.remove(index);
                portal_reply(request, portal::PolicyReply::Accepted)
            } else {
                portal_refusal(request, portal::Refusal::InvalidState)
            }
        }
        portal::PolicyCall::FileChooserCapabilities => portal_reply(
            request,
            portal::PolicyReply::FileChooserCapabilities {
                paged_selection: !descriptor,
            },
        ),
        call @ (portal::PolicyCall::ResumeFileChooser { .. }
        | portal::PolicyCall::PullFileSelection { .. }
        | portal::PolicyCall::FailFileSelection { .. }
        | portal::PolicyCall::CompleteFileSelection { .. }) => {
            if descriptor {
                portal_refusal(request, portal::Refusal::InvalidArgument)
            } else {
                selection_policy(
                    &mut generation,
                    request,
                    &application_id,
                    application_instance,
                    call,
                )
            }
        }
        portal::PolicyCall::ChooseFiles { .. } | portal::PolicyCall::ChooseFilesPaged { .. } => {
            let paged = matches!(call, portal::PolicyCall::ChooseFilesPaged { .. });
            let (request_handle, chooser_request) = match call {
                portal::PolicyCall::ChooseFiles {
                    request_handle,
                    request,
                }
                | portal::PolicyCall::ChooseFilesPaged {
                    request_handle,
                    request,
                } => (request_handle, request),
                _ => unreachable!(),
            };
            let valid = !descriptor
                && valid_portal_file_question_handle(&request_handle)
                && valid_policy_file_chooser_request(&chooser_request)
                && !portal_request_handle_in_use(
                    &generation,
                    application_instance,
                    &request_handle,
                );
            if !valid {
                portal_refusal(request, portal::Refusal::InvalidArgument)
            } else if generation.locked() {
                portal_refusal(request, portal::Refusal::Locked)
            } else if portal_dialog_busy(&generation)
                || generation.portal_file_completions.len() >= portal::MAX_PORTAL_REQUESTS
            {
                portal_refusal(request, portal::Refusal::Limit)
            } else {
                match begin_portal_file_chooser(
                    state,
                    FileChooserStart {
                        broker_request: request,
                        request_handle,
                        application_id,
                        application_instance,
                        origin,
                        request: *chooser_request,
                        asker: FileQuestionAsker::Portal,
                        places: Vec::new(),
                    },
                ) {
                    Ok((mut chooser, launch)) => {
                        chooser.paged_selection = paged;
                        chooser.selection_waiter = paged;
                        generation.portal_file_chooser = Some(chooser);
                        launch
                    }
                    Err(reason) => portal_refusal(request, reason),
                }
            }
        }
        portal::PolicyCall::CompleteFileChooser { request_handle } => {
            if descriptor || !valid_portal_handle(&request_handle, "request") {
                portal_refusal(request, portal::Refusal::InvalidArgument)
            } else if let Some(index) =
                generation
                    .portal_file_completions
                    .iter()
                    .position(|completion| {
                        completion.request_handle == request_handle
                            && completion.application_id == application_id
                            && completion.application_instance == application_instance
                    })
            {
                generation.portal_file_completions.remove(index);
                portal_reply(request, portal::PolicyReply::Accepted)
            } else if generation.locked() {
                portal_refusal(request, portal::Refusal::Locked)
            } else {
                portal_refusal(request, portal::Refusal::InvalidState)
            }
        }
        portal::PolicyCall::CreateSession {
            request_handle,
            session_handle,
        }
        | portal::PolicyCall::CreateRemoteSession {
            request_handle,
            session_handle,
        } => {
            if generation.locked() {
                portal_refusal(request, portal::Refusal::Locked)
            } else if descriptor
                || !valid_portal_handle(&request_handle, "request")
                || !valid_portal_handle(&session_handle, "session")
                || portal_request_handle_in_use(&generation, application_instance, &request_handle)
            {
                portal_refusal(request, portal::Refusal::InvalidArgument)
            } else if generation.portal_sessions.iter().any(|session| {
                session.application_instance == application_instance
                    && session.handle == session_handle
            }) {
                portal_refusal(request, portal::Refusal::InvalidState)
            } else {
                generation.portal_sessions.push(PortalSession {
                    additional_approvals: Vec::new(),
                    additional_captures: BTreeSet::new(),
                    remote: remote_create.then_some(RemotePortalSession {
                        devices: None,
                        input: None,
                        connected: false,
                    }),
                    handle: session_handle,
                    application_id,
                    application_instance,
                    selection: None,
                    start_attempted: false,
                    approved: None,
                    capture: None,
                    persistence: None,
                });
                portal_reply(request, portal::PolicyReply::Accepted)
            }
        }
        portal::PolicyCall::SelectDevices {
            request_handle,
            session_handle,
            devices,
            persist_mode,
            restore_token,
        } => {
            if descriptor
                || !valid_portal_handle(&request_handle, "request")
                || !valid_portal_handle(&session_handle, "session")
                || devices == 0
                || devices & !7 != 0
                || devices & 3 == 0
                || persist_mode > 2
            {
                portal_refusal(request, portal::Refusal::Unsupported)
            } else if generation.locked() {
                portal_refusal(request, portal::Refusal::Locked)
            } else if let Some(session) = generation.portal_sessions.iter_mut().find(|s| {
                s.handle == session_handle
                    && s.application_id == application_id
                    && s.application_instance == application_instance
                    && !s.start_attempted
                    && s.remote.as_ref().is_some_and(|r| r.devices.is_none())
            }) {
                // Persistence asked here can only ever be remembered as video:
                // Start decides, and a remembered answer grants no input.
                session.persistence = (persist_mode == portal::PERSIST_UNTIL_REVOKED)
                    .then_some(PortalPersistence { restore_token });
                if let Some(remote) = session.remote.as_mut() {
                    remote.devices = Some(devices & 3);
                }
                portal_reply(request, portal::PolicyReply::Accepted)
            } else {
                portal_refusal(request, portal::Refusal::InvalidState)
            }
        }
        portal::PolicyCall::BeginInput {
            session_handle,
            input,
        } => {
            let required_capture = generation
                .portal_sessions
                .iter()
                .find(|s| {
                    s.handle == session_handle
                        && s.application_id == application_id
                        && s.application_instance == application_instance
                })
                .and_then(|s| s.approved.as_ref().map(|a| a.capture));
            if !descriptor || generation.locked() {
                portal_refusal(request, portal::Refusal::InvalidState)
            } else if let Some(remote) = generation
                .portal_sessions
                .iter_mut()
                .find(|s| {
                    s.handle == session_handle
                        && s.application_id == application_id
                        && s.application_instance == application_instance
                        && s.start_attempted
                })
                .and_then(|s| s.remote.as_mut())
                .filter(|r| r.input == Some(input) && !r.connected)
            {
                remote.connected = true;
                DesktopAction::StartInputStream {
                    input,
                    request,
                    devices: remote.devices.unwrap_or(0),
                    required_capture,
                    body: portal::encode_policy_reply(portal::PolicyReply::Accepted)
                        .expect("bounded portal reply"),
                }
            } else {
                portal_refusal(request, portal::Refusal::InvalidState)
            }
        }
        portal::PolicyCall::SelectSources {
            request_handle,
            session_handle,
            source_types,
            multiple,
            cursor_mode,
            persist_mode,
            restore_token,
        } => {
            let valid_options = !descriptor
                && valid_portal_handle(&request_handle, "request")
                && valid_portal_handle(&session_handle, "session")
                && source_types != 0
                && source_types & !(portal::SOURCE_MONITOR | portal::SOURCE_WINDOW) == 0
                && matches!(cursor_mode, portal::CURSOR_HIDDEN | portal::CURSOR_EMBEDDED)
                && persist_mode <= 2;
            let locked = generation.locked();
            let session = generation.portal_sessions.iter_mut().find(|session| {
                session.handle == session_handle
                    && session.application_id == application_id
                    && session.application_instance == application_instance
            });
            if locked {
                portal_refusal(request, portal::Refusal::Locked)
            } else if !valid_options {
                portal_refusal(request, portal::Refusal::Unsupported)
            } else if let Some(session) =
                session.filter(|session| session.selection.is_none() && !session.start_attempted)
            {
                if multiple && session.remote.is_some() {
                    return portal_refusal(request, portal::Refusal::Unsupported);
                }
                // Transient persistence maps to a fresh selection (for browser compatibility
                // without fabricating stored auth); `PERSIST_UNTIL_REVOKED` is noted only for
                // ScreenCast (decided in Start under Screen sharing policy).
                // RemoteDesktop keeps the persistence recorded in SelectDevices.
                if session.remote.is_none() {
                    session.persistence = (persist_mode == portal::PERSIST_UNTIL_REVOKED)
                        .then_some(PortalPersistence { restore_token });
                }
                session.selection = Some(PortalSelection {
                    multiple,
                    source_types,
                    cursor_mode,
                });
                portal_reply(request, portal::PolicyReply::Accepted)
            } else {
                portal_refusal(request, portal::Refusal::InvalidState)
            }
        }
        portal::PolicyCall::Start {
            request_handle,
            session_handle,
        } => {
            let valid = !descriptor
                && valid_portal_handle(&request_handle, "request")
                && valid_portal_handle(&session_handle, "session")
                && !portal_request_handle_in_use(
                    &generation,
                    application_instance,
                    &request_handle,
                );
            let selection = generation
                .portal_sessions
                .iter()
                .find(|session| {
                    session.handle == session_handle
                        && session.application_id == application_id
                        && session.application_instance == application_instance
                        && !session.start_attempted
                })
                .and_then(|session| {
                    if session.remote.as_ref().is_some_and(|r| r.devices.is_none()) {
                        return None;
                    }
                    session.selection.or_else(|| {
                        session.remote.as_ref().map(|_| PortalSelection {
                            multiple: false,
                            source_types: 0,
                            cursor_mode: portal::CURSOR_HIDDEN,
                        })
                    })
                });
            if !valid {
                portal_refusal(request, portal::Refusal::InvalidArgument)
            } else if generation.locked() {
                portal_refusal(request, portal::Refusal::Locked)
            } else if portal_dialog_busy(&generation)
                || generation.portal_pending.len() >= portal::MAX_PORTAL_REQUESTS
            {
                portal_refusal(request, portal::Refusal::Limit)
            } else if let Some(selection) = selection {
                let persistence = generation
                    .portal_sessions
                    .iter_mut()
                    .find(|session| {
                        session.handle == session_handle
                            && session.application_instance == application_instance
                    })
                    .and_then(|session| {
                        session.start_attempted = true;
                        session.persistence.clone()
                    });
                let remote = generation.portal_sessions.iter().any(|s| {
                    s.handle == session_handle
                        && s.application_instance == application_instance
                        && s.remote.is_some()
                });
                let (remember, restored) =
                    remembered_start(state, &origin, selection, persistence.as_ref(), remote);
                let mut chosen =
                    restored
                        .iter()
                        .flatten()
                        .map(|display| PortalSourceChoice::Monitor {
                            display: display.clone(),
                        });
                let selected = chosen.next();
                let additional_selected = chosen.collect();
                approve_remembered = restored.is_some();
                generation.portal_picker = Some(PortalPicker {
                    additional_selected,
                    broker_request: request,
                    request_handle,
                    application_id,
                    application_instance,
                    origin: Some(origin),
                    purpose: if remote {
                        PortalPickerPurpose::RemoteDesktop { session_handle }
                    } else {
                        PortalPickerPurpose::ScreenCast { session_handle }
                    },
                    allowed_types: selection.source_types,
                    cursor_mode: selection.cursor_mode,
                    first_source: 0,
                    selected,
                    remember,
                });
                DesktopAction::None
            } else {
                portal_refusal(request, portal::Refusal::InvalidState)
            }
        }
        portal::PolicyCall::BeginStream {
            session_handle,
            capture,
        } => {
            let approved = generation.portal_sessions.iter().find_map(|session| {
                (session.handle == session_handle
                    && session.application_id == application_id
                    && session.application_instance == application_instance
                    && !session.running_captures().any(|id| id == capture))
                .then(|| session.approvals().find(|approval| approval.capture == capture).cloned())
                .flatten()
            }).filter(|_| !generation.portal_pending.iter().any(|pending| {
                matches!(pending.kind, PortalPendingKind::BeginStream { capture: id, .. } if id == capture)
            }));
            if !descriptor {
                portal_refusal(request, portal::Refusal::InvalidArgument)
            } else if generation.portal_pending.len() >= portal::MAX_PORTAL_REQUESTS {
                portal_refusal(request, portal::Refusal::Limit)
            } else if let Some(approval) = approved {
                generation.portal_pending.push(PortalPending {
                    broker_request: request,
                    request_handle: String::new(),
                    application_id,
                    application_instance,
                    kind: PortalPendingKind::BeginStream {
                        session_handle,
                        capture,
                    },
                });
                DesktopAction::StartCaptureStream {
                    capture,
                    source: approval.source,
                    destination: DesktopCaptureDestination::ServiceDescriptor { request },
                    cursor_mode: approval.cursor_mode,
                    scale_percent: approval.scale_percent,
                    frames_per_second: portal::PORTAL_FRAME_RATE,
                }
            } else {
                portal_refusal(request, portal::Refusal::InvalidState)
            }
        }
        portal::PolicyCall::PickColor {
            request_handle,
            parent_window,
        } => begin_color_question(
            state,
            &mut generation,
            ColorCaller {
                request,
                application_id,
                application_instance,
                origin,
            },
            request_handle,
            parent_window,
            descriptor,
        ),
        portal::PolicyCall::WriteColor {
            request_handle,
            capture,
        } => write_color(
            state,
            &mut generation,
            request,
            application_instance,
            &request_handle,
            capture,
            descriptor,
        ),
        portal::PolicyCall::CompletePickColor {
            request_handle,
            capture,
        } => complete_color(
            state,
            &mut generation,
            request,
            application_instance,
            &request_handle,
            capture,
            descriptor,
        ),
        portal::PolicyCall::Screenshot {
            request_handle,
            interactive: _,
            target,
        } => {
            let allowed_types = match target {
                0 => portal::SOURCE_MONITOR | portal::SOURCE_WINDOW,
                portal::SOURCE_MONITOR => portal::SOURCE_MONITOR,
                portal::SOURCE_WINDOW => portal::SOURCE_WINDOW,
                _ => 0,
            };
            if descriptor
                || !valid_portal_handle(&request_handle, "request")
                || portal_request_handle_in_use(&generation, application_instance, &request_handle)
                || allowed_types == 0
            {
                portal_refusal(request, portal::Refusal::Unsupported)
            } else if generation.locked() {
                portal_refusal(request, portal::Refusal::Locked)
            } else if portal_dialog_busy(&generation)
                || generation.portal_screenshots.len() >= portal::MAX_PORTAL_REQUESTS
            {
                portal_refusal(request, portal::Refusal::Limit)
            } else {
                generation.portal_picker = Some(PortalPicker {
                    remember: Default::default(),
                    additional_selected: Vec::new(),
                    broker_request: request,
                    request_handle,
                    application_id,
                    application_instance,
                    origin: Some(origin),
                    purpose: PortalPickerPurpose::Screenshot,
                    allowed_types,
                    cursor_mode: portal::CURSOR_HIDDEN,
                    first_source: 0,
                    selected: None,
                });
                DesktopAction::None
            }
        }
        portal::PolicyCall::WriteScreenshot {
            request_handle,
            capture,
        } => {
            let approval = generation
                .portal_screenshots
                .iter()
                .find(|approval| {
                    approval.request_handle == request_handle
                        && approval.application_id == application_id
                        && approval.application_instance == application_instance
                        && approval.approval.capture == capture
                })
                .cloned();
            if !descriptor {
                portal_refusal(request, portal::Refusal::InvalidArgument)
            } else if generation.portal_pending.len() >= portal::MAX_PORTAL_REQUESTS {
                portal_refusal(request, portal::Refusal::Limit)
            } else if let Some(approval) = approval {
                generation.portal_pending.push(PortalPending {
                    broker_request: request,
                    request_handle,
                    application_id,
                    application_instance,
                    kind: PortalPendingKind::WriteScreenshot { capture },
                });
                DesktopAction::CaptureImage {
                    capture,
                    source: approval.approval.source,
                    request,
                    format: ClipboardImageFormat::Png,
                    cursor_mode: DesktopCaptureCursorMode::Hidden,
                    scale_percent: approval.approval.scale_percent,
                }
            } else {
                portal_refusal(request, portal::Refusal::InvalidState)
            }
        }
        portal::PolicyCall::CancelRequest { request_handle } => {
            // Scope withdrawal by `application_instance` and `request_handle` only, deliberately
            // never by application name.
            // When a sender exits, the broker loses its ancestry and reports a generic name, so
            // checking the name would strand vanished callers' pickers.
            let mut actions = Vec::new();
            generation.portal_questions.retain(|q| {
                if q.application_instance != application_instance
                    || q.request_handle() != request_handle
                {
                    return true;
                }
                actions.push(q.refuse(portal::Refusal::Cancelled));
                false
            });
            if generation.portal_wallpaper.as_ref().is_some_and(|p| {
                p.request_handle == request_handle && p.application_instance == application_instance
            }) {
                let pending = generation
                    .portal_wallpaper
                    .take()
                    .expect("the exact wallpaper request matched");
                portal_wallpaper::cancel(pending.broker_request);
                actions.push(portal_refusal(
                    pending.broker_request,
                    portal::Refusal::Cancelled,
                ));
            }
            let mut captures = BTreeSet::new();
            if generation
                .portal_color
                .as_ref()
                .is_some_and(|color| color.owns(application_instance, &request_handle))
            {
                actions.extend(retire_color(&mut generation, portal::Refusal::Cancelled));
            }
            if generation.portal_picker.as_ref().is_some_and(|picker| {
                picker.request_handle == request_handle
                    && picker.application_instance == application_instance
            }) {
                let picker = generation.portal_picker.take().expect("picker matched");
                actions.push(portal_refusal(
                    picker.broker_request,
                    portal::Refusal::Cancelled,
                ));
            }
            if generation
                .portal_file_chooser
                .as_ref()
                .is_some_and(|chooser| {
                    chooser.request_handle == request_handle
                        && chooser.application_instance == application_instance
                })
            {
                let chooser = generation
                    .portal_file_chooser
                    .take()
                    .expect("file chooser matched");
                let window = chooser.window;
                actions.push(retire_file_question(chooser, portal::Refusal::Cancelled));
                // Close the chooser window when cancelling a question.
                // Otherwise a vanished caller leaves an orphaned file dialog on the desktop.
                actions.extend(close_the_question_window(state, &mut generation, window));
            }
            if generation.portal_print.as_ref().is_some_and(|p| {
                p.request_handle == request_handle && p.application_instance == application_instance
            }) {
                let p = generation.portal_print.take().unwrap();
                actions.push(portal_refusal(p.broker_request, portal::Refusal::Cancelled));
            }
            generation.portal_print_completions.retain(|p| {
                p.request_handle != request_handle || p.application_instance != application_instance
            });
            generation.portal_file_completions.retain(|completion| {
                completion.request_handle != request_handle
                    || completion.application_instance != application_instance
            });
            generation.portal_pending.retain(|pending| {
                if pending.request_handle != request_handle
                    || pending.application_instance != application_instance
                {
                    return true;
                }
                if let PortalPendingKind::WriteScreenshot { capture } = pending.kind {
                    captures.insert(capture);
                }
                actions.push(portal_refusal(
                    pending.broker_request,
                    portal::Refusal::Cancelled,
                ));
                false
            });
            generation.portal_screenshots.retain(|approval| {
                approval.request_handle != request_handle
                    || approval.application_instance != application_instance
            });
            actions.push(stop_portal_captures(&mut generation, captures));
            actions.push(portal_reply(request, portal::PolicyReply::Accepted));
            desktop_actions(actions)
        }
        portal::PolicyCall::CloseSession { session_handle } => {
            let mut actions = Vec::new();
            generation.portal_questions.retain(|q| {
                if q.application_instance != application_instance
                    || q.application_id != application_id
                    || q.session() != Some(session_handle.as_str())
                {
                    return true;
                }
                actions.push(q.refuse(portal::Refusal::Cancelled));
                false
            });
            if let Some(index) = generation.portal_sessions.iter().position(|session| {
                session.handle == session_handle
                    && session.application_id == application_id
                    && session.application_instance == application_instance
            }) {
                let session = generation.portal_sessions.remove(index);
                if let Some(input) = session.remote.as_ref().and_then(|r| r.input) {
                    actions.push(DesktopAction::StopInputStreams {
                        inputs: vec![input],
                    });
                }
                let pending = generation
                    .portal_pending
                    .iter()
                    .enumerate()
                    .filter_map(|(index, pending)| {
                        matches!(
                            &pending.kind,
                            PortalPendingKind::BeginStream {
                                session_handle: pending_session,
                                ..
                            } if *pending_session == session_handle
                                && pending.application_id == application_id
                                && pending.application_instance == application_instance
                        )
                        .then_some(index)
                    })
                    .collect::<Vec<_>>();
                for index in pending.into_iter().rev() {
                    let pending = generation.portal_pending.remove(index);
                    actions.push(portal_refusal(
                        pending.broker_request,
                        portal::Refusal::Cancelled,
                    ));
                }
                actions.push(stop_portal_captures(
                    &mut generation,
                    session.capture_ids().collect(),
                ));
                if generation.portal_picker.as_ref().is_some_and(|picker| {
                    matches!(&picker.purpose, PortalPickerPurpose::ScreenCast { session_handle: handle } | PortalPickerPurpose::RemoteDesktop { session_handle: handle } if *handle == session_handle)
                        && picker.application_id == application_id
                        && picker.application_instance == application_instance
                }) {
                    let picker = generation.portal_picker.take().expect("picker matched");
                    actions.push(portal_refusal(
                        picker.broker_request,
                        portal::Refusal::Cancelled,
                    ));
                }
            }
            actions.push(portal_reply(request, portal::PolicyReply::Accepted));
            desktop_actions(actions)
        }
        portal::PolicyCall::CloseApplication => {
            if descriptor {
                portal_refusal(request, portal::Refusal::InvalidArgument)
            } else {
                let mut actions = remove_portal_application(
                    &mut generation,
                    &application_id,
                    application_instance,
                );
                actions.push(portal_reply(request, portal::PolicyReply::Accepted));
                desktop_actions(actions)
            }
        }
    };
    write_generation_state(state, generation);
    if let Some(parent) = focus_parent {
        restore_window(state, parent);
        settle_window_attention(state);
    }
    if approve_remembered {
        return desktop_actions([action, approve_portal_picker(state)]);
    }
    action
}

fn remembered_start(
    state: &DesktopState,
    origin: &DesktopServiceOrigin,
    selection: PortalSelection,
    persistence: Option<&PortalPersistence>,
    remote: bool,
) -> (Option<String>, Option<Vec<String>>) {
    // A RemoteDesktop session is remembered as video only, so it needs a
    // display to share; it never shares several at once.
    let remember = rememberable_program(state, origin, persistence)
        .filter(|_| !remote || selection.source_types & portal::SOURCE_MONITOR != 0);
    let restored = remember
        .as_deref()
        .and_then(|program| {
            restorable_displays(
                state,
                program,
                persistence.and_then(|persistence| persistence.restore_token.as_deref()),
            )
        })
        .filter(|displays| {
            selection.source_types & portal::SOURCE_MONITOR != 0
                && !displays.is_empty()
                && ((selection.multiple && !remote) || displays.len() == 1)
        });
    (remember, restored)
}

pub(super) fn start_shares_remembered(
    state: &DesktopState,
    generation: &GenerationState,
    application_id: &str,
    application_instance: DesktopApplicationInstance,
    origin: &DesktopServiceOrigin,
    session_handle: &str,
) -> bool {
    generation
        .portal_sessions
        .iter()
        .find(|session| {
            session.handle == session_handle
                && session.application_id == application_id
                && session.application_instance == application_instance
                && !session.start_attempted
        })
        .is_some_and(|session| {
            session.selection.is_some_and(|selection| {
                remembered_start(
                    state,
                    origin,
                    selection,
                    session.persistence.as_ref(),
                    session.remote.is_some(),
                )
                .1
                .is_some()
            })
        })
}

fn portal_picker_allows_multiple_in(generation: &GenerationState, picker: &PortalPicker) -> bool {
    let PortalPickerPurpose::ScreenCast { session_handle } = &picker.purpose else {
        return false;
    };
    generation.portal_sessions.iter().any(|session| {
        session.handle == *session_handle
            && session.application_id == picker.application_id
            && session.application_instance == picker.application_instance
            && session.remote.is_none()
            && session
                .selection
                .is_some_and(|selection| selection.multiple)
    })
}

pub(super) fn portal_picker_allows_multiple(state: &DesktopState, picker: &PortalPicker) -> bool {
    portal_picker_allows_multiple_in(&generation_state(state), picker)
}

/// Change selection only. Approval is a separate, explicit action. Removing
/// the primary selection promotes the next retained choice without reordering
/// the rest, so pagination never changes the source set.
pub(super) fn toggle_portal_source(state: &mut DesktopState, choice: &PortalSourceChoice) {
    let Some(picker) = generation_state(state).portal_picker.clone() else {
        return;
    };
    let allowed = portal_source_choices(state, &picker)
        .iter()
        .any(|(candidate, _)| candidate == choice);
    let chosen =
        picker.selected.as_ref() == Some(choice) || picker.additional_selected.contains(choice);
    let multiple = portal_picker_allows_multiple(state, &picker);
    if generation_state(state).locked() || (!allowed && !(multiple && chosen)) {
        return;
    }
    update_generation_state(state, |generation| {
        let Some(picker) = generation.portal_picker.as_mut() else {
            return;
        };
        if !multiple {
            picker.selected = Some(choice.clone());
            picker.additional_selected.clear();
        } else if picker.selected.as_ref() == Some(choice) {
            picker.selected = if picker.additional_selected.is_empty() {
                None
            } else {
                Some(picker.additional_selected.remove(0))
            };
        } else if let Some(index) = picker
            .additional_selected
            .iter()
            .position(|old| old == choice)
        {
            picker.additional_selected.remove(index);
        } else if picker.selected.is_none() {
            picker.selected = Some(choice.clone());
        } else {
            picker.additional_selected.push(choice.clone());
        }
    });
}

pub(super) fn approve_portal_picker(state: &mut DesktopState) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    let Some(picker) = generation.portal_picker.take() else {
        return DesktopAction::None;
    };
    if generation.locked() {
        write_generation_state(state, generation);
        return portal_refusal(picker.broker_request, portal::Refusal::Locked);
    }
    let remember = picker.remember.clone().filter(|_| {
        matches!(
            picker.purpose,
            PortalPickerPurpose::ScreenCast { .. } | PortalPickerPurpose::RemoteDesktop { .. }
        )
    });
    let remote_handle = match &picker.purpose {
        PortalPickerPurpose::RemoteDesktop { session_handle } => Some(session_handle.clone()),
        _ => None,
    };
    if remote_handle.is_some()
        && picker.allowed_types != 0
        && picker
            .selected
            .as_ref()
            .is_none_or(|c| portal_source(state, c).is_none())
    {
        generation.portal_picker = Some(picker);
        write_generation_state(state, generation);
        return DesktopAction::None;
    }
    // A remembered RemoteDesktop answer shares its display and grants no
    // input: control always needs a fresh Allow control.
    let remote_input = if let Some(handle) = remote_handle.as_ref().filter(|_| remember.is_none()) {
        let Some(input) = next_portal_capture(state, &mut generation) else {
            return portal_refusal(picker.broker_request, portal::Refusal::Limit);
        };
        let Some(remote) = generation
            .portal_sessions
            .iter_mut()
            .find(|s| {
                s.handle == *handle
                    && s.application_instance == picker.application_instance
                    && s.application_id == picker.application_id
                    && s.start_attempted
            })
            .and_then(|s| s.remote.as_mut())
            .filter(|r| r.devices.is_some() && r.input.is_none())
        else {
            return portal_refusal(picker.broker_request, portal::Refusal::InvalidState);
        };
        remote.input = Some(input);
        if picker.allowed_types == 0 {
            let reply = portal::PolicyReply::RemoteApproved {
                input,
                devices: remote.devices.unwrap(),
                capture: None,
            };
            write_generation_state(state, generation);
            return portal_reply(picker.broker_request, reply);
        }
        Some(input)
    } else {
        None
    };
    let choices = picker
        .selected
        .iter()
        .chain(&picker.additional_selected)
        .collect::<Vec<_>>();
    if choices.is_empty() {
        generation.portal_picker = Some(picker);
        write_generation_state(state, generation);
        return DesktopAction::None;
    }
    let multiple = portal_picker_allows_multiple_in(&generation, &picker);
    if (!multiple && choices.len() != 1)
        || choices
            .iter()
            .enumerate()
            .any(|(index, choice)| choices[..index].contains(choice))
    {
        write_generation_state(state, generation);
        return portal_refusal(picker.broker_request, portal::Refusal::InvalidState);
    }
    let cursor_mode = if picker.cursor_mode == portal::CURSOR_EMBEDDED {
        DesktopCaptureCursorMode::Embedded
    } else {
        DesktopCaptureCursorMode::Hidden
    };
    let mut approvals = Vec::with_capacity(choices.len());
    for choice in choices {
        let source_type = match choice {
            PortalSourceChoice::Monitor { .. } => portal::SOURCE_MONITOR,
            PortalSourceChoice::Window { .. } => portal::SOURCE_WINDOW,
        };
        let Some((source, scale_percent)) =
            portal_source(state, choice).filter(|_| picker.allowed_types & source_type != 0)
        else {
            write_generation_state(state, generation);
            return portal_refusal(picker.broker_request, portal::Refusal::SourceGone);
        };
        let Some(capture) = next_portal_capture(state, &mut generation) else {
            write_generation_state(state, generation);
            return portal_refusal(picker.broker_request, portal::Refusal::Limit);
        };
        approvals.push(PortalApproval {
            capture,
            source,
            cursor_mode,
            scale_percent,
        });
    }
    let first = approvals
        .first()
        .expect("a nonempty chosen source set")
        .clone();
    // Only whole displays are remembered; a window cannot be found again.
    let remembered_displays = approvals
        .iter()
        .map(|approval| match &approval.source {
            DesktopCaptureSource::Monitor { display, .. } => Some(display.clone()),
            _ => None,
        })
        .collect::<Option<Vec<_>>>();
    // A remembered RemoteDesktop answer is one display's video and nothing
    // else; until exactly one display is chosen the question stays open.
    if remote_handle.is_some()
        && remember.is_some()
        && remembered_displays
            .as_ref()
            .is_none_or(|displays| displays.len() != 1)
    {
        generation.portal_picker = Some(picker);
        write_generation_state(state, generation);
        return DesktopAction::None;
    }
    let reply = match picker.purpose {
        PortalPickerPurpose::ScreenCast { session_handle }
        | PortalPickerPurpose::RemoteDesktop { session_handle } => {
            let Some(session) = generation.portal_sessions.iter_mut().find(|session| {
                session.handle == session_handle
                    && session.application_id == picker.application_id
                    && session.application_instance == picker.application_instance
                    && session.start_attempted
                    && session.approved.is_none()
            }) else {
                write_generation_state(state, generation);
                return portal_refusal(picker.broker_request, portal::Refusal::InvalidState);
            };
            session.approved = Some(first.clone());
            session.additional_approvals = approvals.iter().skip(1).cloned().collect();
            if approvals.len() == 1 {
                portal::PolicyReply::CaptureApproved {
                    capture: first.capture,
                    source: first.source,
                    cursor_mode,
                    scale_percent: first.scale_percent,
                    frames_per_second: portal::PORTAL_FRAME_RATE,
                }
            } else {
                portal::PolicyReply::CapturesApproved {
                    streams: approvals
                        .into_iter()
                        .map(|approval| portal::CaptureApproval {
                            capture: approval.capture,
                            source: approval.source,
                            cursor_mode: approval.cursor_mode,
                            scale_percent: approval.scale_percent,
                            frames_per_second: portal::PORTAL_FRAME_RATE,
                        })
                        .collect(),
                }
            }
        }
        PortalPickerPurpose::Screenshot => {
            generation
                .portal_screenshots
                .push(PortalScreenshotApproval {
                    request_handle: picker.request_handle,
                    application_id: picker.application_id,
                    application_instance: picker.application_instance,
                    approval: first.clone(),
                });
            portal::PolicyReply::ScreenshotApproved {
                capture: first.capture,
                source: first.source,
                cursor_mode,
                scale_percent: first.scale_percent,
            }
        }
    };
    let reply = if let Some(input) = remote_input {
        portal::PolicyReply::RemoteApproved {
            input,
            devices: generation
                .portal_sessions
                .iter()
                .find(|s| Some(&s.handle) == remote_handle.as_ref())
                .and_then(|s| s.remote.as_ref())
                .and_then(|r| r.devices)
                .unwrap_or(0),
            capture: Some(Box::new(reply)),
        }
    } else {
        reply
    };
    write_generation_state(state, generation);
    if let (Some(program), Some(displays)) = (remember, remembered_displays) {
        if let Some(restore_token) = remember_screen_share(state, &program, displays) {
            return desktop_actions([
                portal_reply(
                    picker.broker_request,
                    portal::PolicyReply::Remembered {
                        restore_token,
                        approval: Box::new(reply),
                    },
                ),
                DesktopAction::SavePersistentState { request: None },
            ]);
        }
        // Without a remembered key a RemoteDesktop session would hold video
        // the person agreed to only as a remembered share.
        if remote_handle.is_some() {
            return portal_refusal(picker.broker_request, portal::Refusal::Limit);
        }
    }
    portal_reply(picker.broker_request, reply)
}

pub(super) fn cancel_portal_picker(state: &mut DesktopState) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    let Some(picker) = generation.portal_picker.take() else {
        return DesktopAction::None;
    };
    write_generation_state(state, generation);
    portal_refusal(picker.broker_request, portal::Refusal::Cancelled)
}

pub(super) const PORTAL_PANEL_MAX_WIDTH: i32 = 620;
pub(super) const PORTAL_PANEL_MAX_HEIGHT: i32 = 600;
pub(super) const PORTAL_PANEL_INSET: i32 = 12;
pub(super) const PORTAL_PANEL_PADDING: i32 = 14;
/// Room above the source cards for the title, the consent question, the two
/// lines naming the program that asked, and the paging line.
pub(super) const PORTAL_PICKER_HEADER: i32 = 106;
/// How many lines the program that asked is given. Two lines hold every path
/// a real installation produces; the broker has already bounded the string, so
/// this decides only how much of it is read without a cut mark.
pub(super) const PORTAL_ORIGIN_LINES: usize = 2;
pub(super) const PORTAL_PICKER_FOOTER: i32 = 42;
pub(super) const PORTAL_PICKER_CARD_HEIGHT: i32 = 62;
pub(super) const PORTAL_PICKER_GAP: i32 = 7;
pub(super) const PORTAL_PICKER_PREVIEW_WIDTH: i32 = 92;
pub(super) const PORTAL_PICKER_BUTTON_HEIGHT: i32 = 30;
pub(super) const PORTAL_INDICATOR_HEIGHT: i32 = 28;
pub(super) const PORTAL_INDICATOR_GAP: i32 = 3;
pub(super) const PORTAL_INDICATOR_MAX_WIDTH: i32 = 420;
pub(super) const PORTAL_INDICATOR_STOP_WIDTH: i32 = 58;
pub(super) fn portal_veil_rgba() -> [u8; 4] {
    shell_rgba(|palette| palette.portal_veil)
}
pub(super) fn portal_selected_rgba() -> [u8; 4] {
    shell_rgba(|palette| palette.portal_selected)
}
pub(super) fn portal_indicator_rgba() -> [u8; 4] {
    shell_rgba(|palette| palette.status.sharing)
}

pub(super) fn portal_source_choices(
    state: &DesktopState,
    picker: &PortalPicker,
) -> Vec<(PortalSourceChoice, String)> {
    let mut choices = Vec::new();
    if picker.allowed_types & portal::SOURCE_MONITOR != 0 {
        choices.extend(
            state
                .displays
                .iter()
                .zip(&state.outputs)
                .enumerate()
                .filter(|(_, (display, _))| display.mirror_of.is_none())
                .map(|(index, (display, _))| {
                    (
                        PortalSourceChoice::Monitor {
                            display: display.name.clone(),
                        },
                        format!("Screen {}", index + 1),
                    )
                }),
        );
    }
    if picker.allowed_types & portal::SOURCE_WINDOW != 0 {
        choices.extend(
            state
                .windows
                .iter()
                .filter(|window| {
                    window.parent.is_none() && window.mapped && window.presentation.shown
                })
                .enumerate()
                .map(|(index, window)| {
                    (
                        PortalSourceChoice::Window { window: window.id },
                        format!("Window {}", index + 1),
                    )
                }),
        );
    }
    // A vanished selected source must remain reachable so the person can
    // remove it without discarding the rest of the explicit selection.
    if portal_picker_allows_multiple(state, picker) {
        for choice in picker.selected.iter().chain(&picker.additional_selected) {
            if !choices.iter().any(|(candidate, _)| candidate == choice) {
                let label = match choice {
                    PortalSourceChoice::Monitor { display } => format!("Screen {display}"),
                    PortalSourceChoice::Window { .. } => "Chosen window".to_owned(),
                };
                choices.push((choice.clone(), label));
            }
        }
    }
    choices
}

/// Formats the consent prompt's caller identity from `origin.delegated` only (never the relay
/// socket holder, which is the desktop's own helper, nor a guess when unknown).
/// Includes the PID alongside the executable path to distinguish multiple instances of the same
/// program.
pub(super) fn portal_origin_line(origin: &DesktopServiceOrigin) -> String {
    match origin.delegated.as_ref() {
        Some(asking) => ui_format(
            "Asked for by {program} (process {process}).",
            &[
                ("program", &asking.program),
                ("process", &asking.pid.to_string()),
            ],
        ),
        None => match origin.bus_application_id.as_deref() {
            Some(application) => ui_format(
                "SeedDesk cannot tell which program asked; it came from {application}.",
                &[("application", application)],
            ),
            None => ui_static("SeedDesk cannot tell which program asked.").to_owned(),
        },
    }
}

pub(super) fn portal_origin_lines(origin: &DesktopServiceOrigin, width: i32) -> Vec<String> {
    wrapped_text(
        detail_font(),
        &portal_origin_line(origin),
        width,
        PORTAL_ORIGIN_LINES,
    )
}

// A process-local snapshot keeps only the visible cards. Layout and widget
// inspection read it; synchronization happens at request/composition edges.
#[derive(Clone)]
struct HeldPortalCards {
    request: u64,
    first: usize,
    bounds: Rect,
    layout: PortalPickerLayout,
}
impl HeldPortalCards {
    fn matches(&self, state: &DesktopState, picker: &PortalPicker) -> bool {
        self.request == picker.broker_request
            && self.first == picker.first_source
            && state.outputs.get(self.layout.output) == Some(&self.bounds)
    }
}
thread_local! { static PORTAL_CARDS: RefCell<Option<HeldPortalCards>> = const { RefCell::new(None) }; }

pub(super) fn reset_portal_cards() {
    PORTAL_CARDS.with(|cards| *cards.borrow_mut() = None);
}

pub(super) fn synchronize_portal_cards(state: &DesktopState) {
    let generation = generation_state(state);
    let Some(picker) = generation.portal_picker.as_ref() else {
        reset_portal_cards();
        return;
    };
    let held = PORTAL_CARDS.with(|cards| {
        cards.borrow().as_ref().is_some_and(|cards| {
            cards.matches(state, picker)
                && (cards.layout.panel.contains(state.pointer)
                    || !generation.portal_pointer_buttons.is_empty())
        })
    });
    if held {
        return;
    }
    let next = portal_picker_live_layout(state, picker).map(|layout| HeldPortalCards {
        request: picker.broker_request,
        first: picker.first_source,
        bounds: state.outputs[layout.output],
        layout,
    });
    PORTAL_CARDS.with(|cards| *cards.borrow_mut() = next);
}

pub(super) fn portal_picker_layout(
    state: &DesktopState,
    picker: &PortalPicker,
) -> Option<PortalPickerLayout> {
    let mut layout = PORTAL_CARDS
        .with(|cards| {
            cards
                .borrow()
                .as_ref()
                .filter(|cards| cards.matches(state, picker))
                .map(|cards| cards.layout.clone())
        })
        .or_else(|| portal_picker_live_layout(state, picker))?;
    for card in &mut layout.cards {
        card.available = portal_source(state, &card.choice).is_some();
        if !card.available {
            card.label.push_str(" (unavailable)");
        }
    }
    Some(layout)
}

fn portal_picker_live_layout(
    state: &DesktopState,
    picker: &PortalPicker,
) -> Option<PortalPickerLayout> {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let output = state
        .outputs
        .iter()
        .position(|output| output.contains(state.pointer))
        .unwrap_or(0);
    let bounds = *state.outputs.get(output)?;
    let inset = PORTAL_PANEL_INSET.min((bounds.width.min(bounds.height) / 8).max(2));
    let panel = Rect {
        width: (bounds.width - 2 * inset).clamp(1, PORTAL_PANEL_MAX_WIDTH),
        height: (bounds.height - 2 * inset).clamp(1, PORTAL_PANEL_MAX_HEIGHT),
        x: 0,
        y: 0,
    };
    let panel = Rect {
        x: bounds.x + (bounds.width - panel.width) / 2,
        y: bounds.y + (bounds.height - panel.height) / 2,
        ..panel
    };
    let padding = PORTAL_PANEL_PADDING.min((panel.width / 10).max(2));
    let footer = PORTAL_PICKER_FOOTER.min((panel.height / 4).max(PORTAL_PICKER_BUTTON_HEIGHT));
    let header = PORTAL_PICKER_HEADER.min((panel.height / 3).max(body_font().line_height * 2));
    let rows_height = (panel.height - header - footer - 2 * padding).max(0);
    let row_step = PORTAL_PICKER_CARD_HEIGHT + PORTAL_PICKER_GAP;
    let shown = usize::try_from((rows_height + PORTAL_PICKER_GAP) / row_step)
        .unwrap_or(0)
        .max(1);
    let choices = portal_source_choices(state, picker);
    let page_size = shown.min(8);
    let first_source = picker
        .first_source
        .min(choices.len().saturating_sub(page_size));
    let source_count = choices.len();
    let cards = choices
        .into_iter()
        .skip(first_source)
        .take(page_size)
        .enumerate()
        .map(|(index, (choice, label))| {
            let rectangle = Rect {
                x: panel.x + padding,
                y: panel.y
                    + header
                    + i32::try_from(index).expect("bounded portal source count fits i32")
                        * row_step,
                width: (panel.width - 2 * padding).max(1),
                height: PORTAL_PICKER_CARD_HEIGHT.min(rows_height.max(1)),
            };
            let preview = Rect {
                x: rectangle.x + PORTAL_PICKER_GAP,
                y: rectangle.y + PORTAL_PICKER_GAP,
                width: PORTAL_PICKER_PREVIEW_WIDTH.min((rectangle.width / 3).max(1)),
                height: (rectangle.height - 2 * PORTAL_PICKER_GAP).max(1),
            };
            PortalPickerCard {
                rectangle,
                preview,
                choice,
                label,
                available: true,
            }
        })
        .collect();
    let buttons_y = panel.bottom() - padding - PORTAL_PICKER_BUTTON_HEIGHT;
    let button_gap = PORTAL_PICKER_GAP;
    let button_width = ((panel.width - 2 * padding - button_gap) / 2).max(1);
    let cancel = Rect {
        x: panel.x + padding,
        y: buttons_y,
        width: button_width,
        height: PORTAL_PICKER_BUTTON_HEIGHT.min(footer.max(1)),
    };
    let confirm = Rect {
        x: cancel.right() + button_gap,
        ..cancel
    };
    Some(PortalPickerLayout {
        output,
        panel,
        cards,
        first_source,
        source_count,
        cancel,
        confirm,
    })
}

pub(super) fn step_portal_picker(state: &mut DesktopState, toward_later: bool) {
    let Some(picker) = generation_state(state).portal_picker.clone() else {
        return;
    };
    let Some(layout) = portal_picker_layout(state, &picker) else {
        return;
    };
    let page_size = layout.cards.len().max(1);
    let last_page = layout.source_count.saturating_sub(page_size);
    let first_source = if toward_later {
        layout.first_source.saturating_add(page_size).min(last_page)
    } else {
        layout.first_source.saturating_sub(page_size)
    };
    update_generation_state(state, |generation| {
        if let Some(picker) = generation.portal_picker.as_mut() {
            picker.first_source = first_source;
        }
    });
}

/// Presentation identity only: the current session and broker capture remain
/// the authority. These records never carry a resource across a reload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PortalIndicatorShare {
    handle: String,
    application: String,
    instance: DesktopApplicationInstance,
    approval: Option<PortalApproval>,
    additional_approvals: Vec<PortalApproval>,
    input: Option<u64>,
    /// A program copying the screen through the standard screen-copy
    /// protocols rather than the portal: the broker's [`ScreenCopier`]
    /// identity. Such a share has no portal session or approval.
    copier: Option<u64>,
}

/// Current domain facts for one semantic Stop target. The retained share
/// identity is rechecked at dispatch, including its owner and approved source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PortalShareTarget {
    pub(super) capture: u64,
    pub(super) application: String,
    pub(super) kind: String,
    pub(super) sources: Vec<DesktopCaptureSource>,
    share: PortalIndicatorShare,
}

pub(super) fn portal_share_targets(state: &DesktopState) -> Vec<PortalShareTarget> {
    if generation_state(state).locked() {
        return Vec::new();
    }
    portal_live_shares(state)
        .into_iter()
        .filter_map(|share| {
            let capture = share
                .input
                .or_else(|| share.approval.as_ref().map(|approval| approval.capture))
                .or(share.copier)?;
            Some(PortalShareTarget {
                capture,
                application: share.application.clone(),
                kind: portal_share_kind(&share),
                sources: share
                    .approval
                    .iter()
                    .chain(&share.additional_approvals)
                    .map(|approval| approval.source.clone())
                    .collect(),
                share,
            })
        })
        .collect()
}

pub(super) fn stop_portal_share_target(
    state: &mut DesktopState,
    target: &PortalShareTarget,
) -> DesktopAction {
    if generation_state(state).locked() || !portal_share_running(state, &target.share) {
        return DesktopAction::None;
    }
    if let Some(copier) = target.share.copier {
        forget_startup_screen_copy(state, copier);
        DesktopAction::StopScreenCopy { copier }
    } else if let Some(input) = target.share.input {
        desktop_actions([
            portal_input_ended(state, input),
            DesktopAction::StopInputStreams {
                inputs: vec![input],
            },
        ])
    } else if target
        .share
        .approval
        .as_ref()
        .is_some_and(|approval| approval.capture == target.capture)
    {
        stop_portal_capture(state, target.capture)
    } else {
        DesktopAction::None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PortalIndicatorOutput {
    name: Option<String>,
    bounds: Rect,
    /// The display less the bar showing on it, whose corner the rows stand
    /// in.
    area: Rect,
}

impl PortalIndicatorOutput {
    pub(super) fn index(&self, state: &DesktopState) -> Option<usize> {
        state
            .outputs
            .iter()
            .enumerate()
            .find_map(|(index, bounds)| {
                (*bounds == self.bounds
                    && state.displays.get(index).map(|display| &display.name) == self.name.as_ref())
                .then_some(index)
            })
    }
}

#[derive(Default)]
struct PortalIndicators {
    shown: Vec<PortalIndicatorRow>,
    observed: Option<(Vec<PortalIndicatorShare>, Vec<PortalIndicatorOutput>)>,
    held:
        seeddesk_ui::stable_list::StableList<Vec<PortalIndicatorRow>, (u32, PortalIndicatorShare)>,
    buttons: BTreeSet<u32>,
}

thread_local! {
    static PORTAL_INDICATORS: RefCell<PortalIndicators> = RefCell::new(PortalIndicators::default());
}

pub(super) fn reset_portal_indicators() {
    PORTAL_INDICATORS.with(|indicators| *indicators.borrow_mut() = PortalIndicators::default());
}

fn portal_share_running(state: &DesktopState, share: &PortalIndicatorShare) -> bool {
    if let Some(copier) = share.copier {
        return state
            .desktop_tools
            .copiers
            .iter()
            .any(|held| held.id == copier && held.owner.instance == share.instance);
    }
    let g = generation_state(state);
    let Some(session) = g.portal_sessions.iter().find(|s| {
        s.handle == share.handle
            && s.application_id == share.application
            && s.application_instance == share.instance
    }) else {
        return false;
    };
    if session.approved != share.approval
        || session.additional_approvals != share.additional_approvals
    {
        return false;
    }
    let active = session.running_captures().collect::<Vec<_>>();
    let sources_running = active.iter().all(|id| {
        session.approvals().any(|approval| {
            approval.capture == *id
                && state.captures.iter().any(|capture| {
                    portal_running_capture_matches(capture, approval, share.instance)
                })
        })
    });
    if let Some(input) = share.input {
        return sources_running
            && session
                .remote
                .as_ref()
                .is_some_and(|remote| remote.input == Some(input) && remote.connected);
    }
    share.approval.is_some() && !active.is_empty() && sources_running
}

pub(super) fn portal_live_shares(state: &DesktopState) -> Vec<PortalIndicatorShare> {
    generation_state(state)
        .portal_sessions
        .iter()
        .filter_map(|session| {
            let share = PortalIndicatorShare {
                handle: session.handle.clone(),
                application: session.application_id.clone(),
                instance: session.application_instance,
                approval: session.approved.clone(),
                additional_approvals: session.additional_approvals.clone(),
                input: session
                    .remote
                    .as_ref()
                    .filter(|r| r.connected)
                    .and_then(|r| r.input),
                copier: None,
            };
            portal_share_running(state, &share).then_some(share)
        })
        .chain(
            state
                .desktop_tools
                .copiers
                .iter()
                .map(|copier| PortalIndicatorShare {
                    handle: String::new(),
                    application: desktop_tool_owner_name(state, &copier.owner),
                    instance: copier.owner.instance,
                    approval: None,
                    additional_approvals: Vec::new(),
                    input: None,
                    copier: Some(copier.id),
                }),
        )
        .collect()
}

fn portal_share_kind(share: &PortalIndicatorShare) -> String {
    if share.copier.is_some() {
        return "copies of the screen".to_owned();
    }
    if share.input.is_some() {
        return "desktop keyboard/mouse control".to_owned();
    }
    if !share.additional_approvals.is_empty() {
        return format!("Sharing {} sources", 1 + share.additional_approvals.len());
    }
    match share.approval.as_ref().map(|approval| &approval.source) {
        Some(DesktopCaptureSource::Window { .. }) => "Window (1 source)",
        _ => "Screen (1 source)",
    }
    .to_owned()
}

fn portal_indicator_outputs(state: &DesktopState) -> Vec<PortalIndicatorOutput> {
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let shell = shell_outputs(state);
    state
        .outputs
        .iter()
        .copied()
        .enumerate()
        .map(|(index, bounds)| PortalIndicatorOutput {
            name: state
                .displays
                .get(index)
                .map(|display| display.name.clone()),
            bounds,
            area: shell.get(index).copied().map_or(bounds, clear_of_shown_bar),
        })
        .collect()
}

fn portal_live_indicator_rows(
    shares: &[PortalIndicatorShare],
    outputs: &[PortalIndicatorOutput],
) -> Vec<PortalIndicatorRow> {
    let mut rows = Vec::new();
    for output in outputs {
        for (index, share) in shares.iter().enumerate() {
            let width = (output.area.width - 8).clamp(1, PORTAL_INDICATOR_MAX_WIDTH);
            let rectangle = Rect {
                x: output.area.right() - width - 4,
                y: output.area.bottom()
                    - (i32::try_from(index).expect("bounded portal session count fits i32") + 1)
                        * (PORTAL_INDICATOR_HEIGHT + PORTAL_INDICATOR_GAP),
                width,
                height: PORTAL_INDICATOR_HEIGHT,
            };
            if rectangle.y < output.area.y {
                break;
            }
            let stop = Rect {
                x: rectangle.right() - PORTAL_INDICATOR_STOP_WIDTH.min(rectangle.width),
                width: PORTAL_INDICATOR_STOP_WIDTH.min(rectangle.width),
                ..rectangle
            };
            rows.push(PortalIndicatorRow {
                rectangle,
                stop,
                capture: share
                    .input
                    .or_else(|| share.approval.as_ref().map(|a| a.capture))
                    .or(share.copier)
                    .unwrap_or(0),
                label: format!(
                    "{} is receiving {}",
                    share.application,
                    portal_share_kind(share)
                ),
                share: share.clone(),
                output: output.clone(),
                available: true,
            });
        }
    }
    rows
}

fn portal_stack_contains(rows: &[PortalIndicatorRow], pointer: Point) -> bool {
    rows.iter().any(|row| {
        let top = rows
            .iter()
            .filter(|other| other.output == row.output)
            .map(|other| other.rectangle.y)
            .min()
            .unwrap_or(row.rectangle.y);
        Rect {
            y: top,
            height: row.output.area.bottom() - top,
            ..row.rectangle
        }
        .contains(pointer)
    })
}

pub(super) fn portal_indicators_active() -> bool {
    PORTAL_INDICATORS.with(|indicators| {
        let indicators = indicators.borrow();
        !indicators.shown.is_empty() || indicators.held.pending().is_some()
    })
}

fn portal_sign_row(state: &DesktopState, mut row: PortalIndicatorRow) -> PortalIndicatorRow {
    row.available = portal_share_running(state, &row.share);
    row.label = if !row.available {
        ui_static("Screen sharing ended")
    } else if row.share.input.is_some() {
        ui_static("Remote control in use")
    } else {
        ui_static("Screen sharing in use")
    }
    .to_owned();
    let _trusted = seeddesk_ui::appearance::TrustedSurface::enter();
    let right = row.rectangle.right();
    let fitted = text_width(detail_font(), &row.label) + 26;
    let width = fitted
        .min(PORTAL_INDICATOR_MAX_WIDTH)
        .min((row.output.area.width - 8).max(1));
    row.rectangle = Rect {
        x: right - width,
        width,
        ..row.rectangle
    };
    row.stop = Rect {
        x: row.rectangle.right(),
        width: 0,
        ..row.rectangle
    };
    row
}

pub(super) fn synchronize_portal_indicators(state: &DesktopState) {
    let generation = generation_state(state);
    if generation.locked() {
        reset_portal_indicators();
        return;
    }
    let signs = signs_only(state, &generation);
    let outputs = portal_indicator_outputs(state);
    let shares = portal_live_shares(state);
    PORTAL_INDICATORS.with(|indicators| {
        let indicators = &mut *indicators.borrow_mut();
        // A connector or geometry change revokes only that output. Held rows
        // from other outputs stay put; a removed region is never transplanted.
        indicators.shown.retain(|row| outputs.contains(&row.output));
        let over = if signs {
            let drawn: Vec<_> = indicators
                .shown
                .iter()
                .cloned()
                .map(|row| portal_sign_row(state, row))
                .collect();
            portal_stack_contains(&drawn, state.pointer)
        } else {
            portal_stack_contains(&indicators.shown, state.pointer)
        };
        if let Some(ready) = indicators.held.pointer(over) {
            indicators.shown = ready;
        }
        if indicators
            .observed
            .as_ref()
            .is_none_or(|(old_shares, old_outputs)| {
                old_shares != &shares || old_outputs != &outputs
            })
        {
            let rows = portal_live_indicator_rows(&shares, &outputs);
            if let Some(ready) = indicators.held.offer(rows) {
                indicators.shown = ready;
            }
            indicators.observed = Some((shares, outputs.clone()));
        }
        // A pending observation may predate output removal; never publish its
        // stale regions even when releasing protection in this same event.
        indicators.shown.retain(|row| outputs.contains(&row.output));
    });
}

pub(super) fn portal_indicator_rows(state: &DesktopState) -> Vec<PortalIndicatorRow> {
    let generation = generation_state(state);
    if generation.locked() {
        return Vec::new();
    }
    let signs = signs_only(state, &generation);
    PORTAL_INDICATORS.with(|indicators| {
        indicators
            .borrow()
            .shown
            .iter()
            .cloned()
            .map(|mut row| {
                if signs {
                    portal_sign_row(state, row)
                } else {
                    row.available = portal_share_running(state, &row.share);
                    if !row.available {
                        row.label = format!("{}: sharing ended", row.share.application);
                    }
                    row
                }
            })
            .collect()
    })
}

pub(super) fn portal_indicator_claims(state: &DesktopState, pointer: Point) -> bool {
    if signs_only(state, &generation_state(state)) {
        return false;
    }
    portal_stack_contains(&portal_indicator_rows(state), pointer)
}

fn release_portal_indicator_button(state: &DesktopState, button: u32) {
    PORTAL_INDICATORS.with(|indicators| {
        let indicators = &mut *indicators.borrow_mut();
        if indicators.buttons.remove(&button) && indicators.buttons.is_empty() {
            indicators.held.release();
        }
    });
    synchronize_portal_indicators(state);
}

pub(super) fn handle_portal_pointer_button(
    state: &mut DesktopState,
    button: u32,
    button_state: DesktopPointerButtonState,
) -> Option<DesktopAction> {
    synchronize_portal_cards(state);
    if button_state == DesktopPointerButtonState::Released {
        let mut generation = owned_generation_state(state);
        if generation.portal_pointer_buttons.remove(&button) {
            write_generation_state(state, generation);
            // A press held off a settling file dialog window belongs to no
            // picker, card or indicator.
            if question_window_release(button) {
                return Some(DesktopAction::None);
            }
            release_portal_indicator_button(state, button);
            return Some(portal_wallpaper::card_released(state, button));
        }
    }
    if question_shield_pointer(state, button, button_state) {
        return Some(DesktopAction::None);
    }
    if let Some(action) = portal_wallpaper::pointer_button(state, button, button_state) {
        return Some(action);
    }
    if generation_state(state).portal_print.is_some()
        && matches!(
            InteractionRoute::of(state).pointer(),
            InteractionOwner::Print | InteractionOwner::Shell
        )
    {
        return print_button(state, button, button_state);
    }
    if let Some(picker) = generation_state(state).portal_picker.clone() {
        if button != PRIMARY_POINTER_BUTTON || button_state != DesktopPointerButtonState::Pressed {
            return Some(DesktopAction::None);
        }
        update_generation_state(state, |generation| {
            if generation.portal_pointer_buttons.len() < 16
                || generation.portal_pointer_buttons.contains(&button)
            {
                generation.portal_pointer_buttons.insert(button);
            }
        });
        let Some(layout) = portal_picker_layout(state, &picker) else {
            return Some(cancel_portal_picker(state));
        };
        if layout.cancel.contains(state.pointer) {
            return Some(cancel_portal_picker(state));
        }
        if layout.confirm.contains(state.pointer) {
            return Some(if portal_picker_confirm_armed(state, &picker) {
                approve_portal_picker(state)
            } else {
                DesktopAction::None
            });
        }
        if let Some(card) = layout.cards.iter().find(|card| {
            card.rectangle.contains(state.pointer)
                && (card.available
                    || (portal_picker_allows_multiple(state, &picker)
                        && (picker.selected.as_ref() == Some(&card.choice)
                            || picker.additional_selected.contains(&card.choice))))
        }) {
            let choice = card.choice.clone();
            toggle_portal_source(state, &choice);
        }
        return Some(DesktopAction::None);
    }
    if camera_consent_shown(state) {
        return Some(camera_consent_pointer_button(state, button, button_state));
    }
    if background_consent_shown(state) {
        return Some(background_consent_pointer_button(
            state,
            button,
            button_state,
        ));
    }
    if launcher_consent_shown(state) {
        return Some(launcher_consent_pointer(state, button, button_state));
    }

    if signs_only(state, &generation_state(state)) {
        return None;
    }
    let rows = portal_indicator_rows(state);
    if !portal_stack_contains(&rows, state.pointer) {
        return None;
    }
    let row = rows
        .into_iter()
        .find(|row| row.rectangle.contains(state.pointer));
    if button_state == DesktopPointerButtonState::Pressed {
        if generation_state(state).portal_pointer_buttons.len() >= 16
            && !generation_state(state)
                .portal_pointer_buttons
                .contains(&button)
        {
            return Some(DesktopAction::None);
        }
        update_generation_state(state, |generation| {
            if generation.portal_pointer_buttons.len() < 16 {
                generation.portal_pointer_buttons.insert(button);
            }
        });
        if let Some(row) = row.as_ref() {
            PORTAL_INDICATORS.with(|indicators| {
                let indicators = &mut *indicators.borrow_mut();
                indicators.buttons.insert(button);
                indicators.held.press((button, row.share.clone()));
            });
        } else {
            // Gaps belong to the stack too. Capture any displayed identity
            // solely to protect the geometry; the gap offers no Stop action.
            PORTAL_INDICATORS.with(|indicators| {
                let indicators = &mut *indicators.borrow_mut();
                if let Some(share) = indicators.shown.first().map(|row| row.share.clone()) {
                    indicators.buttons.insert(button);
                    indicators.held.press((button, share));
                }
            });
        }
    }
    if button == PRIMARY_POINTER_BUTTON && button_state == DesktopPointerButtonState::Pressed {
        if let Some(row) = row.filter(|row| {
            row.available
                && row.stop.contains(state.pointer)
                && portal_share_running(state, &row.share)
        }) {
            return Some(if let Some(copier) = row.share.copier {
                forget_startup_screen_copy(state, copier);
                DesktopAction::StopScreenCopy { copier }
            } else if let Some(input) = row.share.input {
                desktop_actions([
                    portal_input_ended(state, input),
                    DesktopAction::StopInputStreams {
                        inputs: vec![input],
                    },
                ])
            } else {
                stop_portal_capture(state, row.capture)
            });
        }
    }
    Some(DesktopAction::None)
}

pub(super) fn portal_capture_started(state: &mut DesktopState, capture: u64) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    let Some(index) = generation.portal_pending.iter().position(|pending| {
        matches!(pending.kind, PortalPendingKind::BeginStream { capture: pending_capture, .. } if pending_capture == capture)
    }) else {
        return DesktopAction::None;
    };
    let pending = generation.portal_pending.remove(index);
    let Some((width, height)) = state
        .captures
        .iter()
        .find(|running| running.capture == capture)
        .map(|running| (running.width, running.height))
    else {
        let (captures, mut actions) =
            retire_portal_capture_group(&mut generation, capture, portal::Refusal::Transport);
        actions.push(stop_portal_captures(&mut generation, captures));
        actions.push(portal_refusal(
            pending.broker_request,
            portal::Refusal::Transport,
        ));
        write_generation_state(state, generation);
        return desktop_actions(actions);
    };
    let PortalPendingKind::BeginStream { session_handle, .. } = pending.kind else {
        unreachable!("the matched pending call is a stream start")
    };
    let Some(session) = generation.portal_sessions.iter_mut().find(|session| {
        session.handle == session_handle
            && session.application_id == pending.application_id
            && session.application_instance == pending.application_instance
    }) else {
        let stop = stop_portal_captures(&mut generation, BTreeSet::from([capture]));
        write_generation_state(state, generation);
        return desktop_actions([
            portal_refusal(pending.broker_request, portal::Refusal::InvalidState),
            stop,
        ]);
    };
    let matches = session.approvals().any(|approval| {
        approval.capture == capture
            && state.captures.iter().any(|running| {
                portal_running_capture_matches(running, approval, session.application_instance)
            })
    });
    if !matches {
        let (captures, mut actions) =
            retire_portal_capture_group(&mut generation, capture, portal::Refusal::Transport);
        actions.push(portal_refusal(
            pending.broker_request,
            portal::Refusal::Transport,
        ));
        actions.push(stop_portal_captures(&mut generation, captures));
        write_generation_state(state, generation);
        return desktop_actions(actions);
    }
    if session
        .approved
        .as_ref()
        .is_some_and(|approval| approval.capture == capture)
    {
        session.capture = Some(capture);
    } else {
        session.additional_captures.insert(capture);
    }
    write_generation_state(state, generation);
    portal_reply(
        pending.broker_request,
        portal::PolicyReply::StreamStarted { width, height },
    )
}

pub(super) fn portal_image_captured(
    state: &mut DesktopState,
    capture: u64,
    width: u32,
    height: u32,
    outcome: DesktopCaptureOutcome,
) -> DesktopAction {
    if let Some(action) = color_image_captured(state, capture, width, height, outcome) {
        return action;
    }
    if let Some(action) = picture_image_captured(state, capture, outcome) {
        return action;
    }
    let mut generation = owned_generation_state(state);
    let Some(index) = generation.portal_pending.iter().position(|pending| {
        matches!(pending.kind, PortalPendingKind::WriteScreenshot { capture: pending_capture } if pending_capture == capture)
    }) else {
        return DesktopAction::None;
    };
    let pending = generation.portal_pending.remove(index);
    generation
        .portal_screenshots
        .retain(|approval| approval.approval.capture != capture);
    write_generation_state(state, generation);
    if matches!(outcome, DesktopCaptureOutcome::Completed) {
        crate::cue::play_event(crate::cue::Event::Screenshot);
        for output in &state.outputs {
            react_to(Happening::Screenshot, Some(*output));
        }
        portal_reply(
            pending.broker_request,
            portal::PolicyReply::ScreenshotWritten { width, height },
        )
    } else {
        portal_refusal(pending.broker_request, portal::Refusal::Transport)
    }
}

/// Retire the exact public session containing this approved stream. A session
/// is one source set: losing one source finishes the group, while unrelated
/// sessions, even from the same application, retain their authority.
fn retire_portal_capture_group(
    generation: &mut GenerationState,
    capture: u64,
    reason: portal::Refusal,
) -> (BTreeSet<u64>, Vec<DesktopAction>) {
    let mut captures = BTreeSet::new();
    let mut actions = Vec::new();
    let mut owners = Vec::new();
    generation.portal_sessions.retain(|session| {
        if !session.has_capture(capture) {
            return true;
        }
        owners.push((
            session.handle.clone(),
            session.application_id.clone(),
            session.application_instance,
        ));
        captures.extend(session.capture_ids());
        if let Some(input) = session.remote.as_ref().and_then(|remote| remote.input) {
            actions.push(DesktopAction::StopInputStreams {
                inputs: vec![input],
            });
        }
        false
    });
    generation.portal_pending.retain(|pending| {
        let PortalPendingKind::BeginStream {
            session_handle,
            capture: id,
        } = &pending.kind
        else {
            return true;
        };
        if *id != capture
            && !owners.iter().any(|(handle, application, instance)| {
                handle == session_handle
                    && application == &pending.application_id
                    && *instance == pending.application_instance
            })
        {
            return true;
        }
        captures.insert(*id);
        actions.push(portal_refusal(pending.broker_request, reason));
        false
    });
    (captures, actions)
}

pub(super) fn portal_capture_ended(state: &mut DesktopState, capture: u64) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    generation.stopping_portal_captures.remove(&capture);
    let (mut captures, mut actions) =
        retire_portal_capture_group(&mut generation, capture, portal::Refusal::Transport);
    captures.remove(&capture); // This broker stream has already ended.
    actions.push(stop_portal_captures(&mut generation, captures));
    write_generation_state(state, generation);
    desktop_actions(actions)
}

pub(super) fn portal_service_request_closed(
    state: &mut DesktopState,
    request: u64,
) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    generation.network_monitor.closed(request);
    generation
        .portal_questions
        .retain(|q| q.broker_request != request);
    if generation
        .portal_wallpaper
        .as_ref()
        .is_some_and(|pending| pending.broker_request == request)
    {
        generation.portal_wallpaper = None;
        portal_wallpaper::cancel(request);
    }
    generation.portal_trash.closed(request);
    let mut captures = BTreeSet::new();
    let closed_picker = generation
        .portal_picker
        .as_ref()
        .is_some_and(|picker| picker.broker_request == request)
        .then(|| generation.portal_picker.take())
        .flatten();
    if let Some(PortalPicker {
        purpose:
            PortalPickerPurpose::ScreenCast { session_handle }
            | PortalPickerPurpose::RemoteDesktop { session_handle },
        application_id,
        application_instance,
        ..
    }) = closed_picker
    {
        generation.portal_sessions.retain(|session| {
            session.handle != session_handle
                || session.application_id != application_id
                || session.application_instance != application_instance
        });
    }
    let withdrawn_question = generation
        .portal_file_chooser
        .as_ref()
        .is_some_and(|chooser| {
            chooser.broker_request == request
                || chooser.acquiring == Some(request)
                || chooser.confirming == Some(request)
        })
        .then(|| generation.portal_file_chooser.take())
        .flatten();
    let mut retired = Vec::new();
    if generation.portal_color.as_ref().is_some_and(|color| {
        color.broker_request == request
            && matches!(
                color.phase,
                ColorPhase::Question | ColorPhase::Selecting | ColorPhase::Writing
            )
    }) {
        retired.extend(retire_color(&mut generation, portal::Refusal::Cancelled));
    }
    let window = withdrawn_question.and_then(|chooser| {
        let window = chooser.window;
        retired.push(retire_file_question(chooser, portal::Refusal::Cancelled));
        window
    });
    retired.extend(close_the_question_window(state, &mut generation, window));
    let withdrawn_question = retired;
    if generation
        .portal_print
        .as_ref()
        .is_some_and(|p| p.broker_request == request)
    {
        generation.portal_print = None;
    }
    let mut closed_sessions = Vec::new();
    let mut closed_inputs = Vec::new();
    generation.portal_pending.retain(|pending| {
        if pending.broker_request != request {
            return true;
        }
        if let PortalPendingKind::BeginStream {
            capture,
            ref session_handle,
        } = pending.kind
        {
            captures.insert(capture);
            closed_sessions.push((
                session_handle.clone(),
                pending.application_id.clone(),
                pending.application_instance,
            ));
        } else if let PortalPendingKind::WriteScreenshot { capture } = pending.kind {
            captures.insert(capture);
        }
        false
    });
    generation.portal_sessions.retain(|session| {
        let removed = closed_sessions
            .iter()
            .any(|(handle, application, instance)| {
                session.handle == *handle
                    && session.application_id == *application
                    && session.application_instance == *instance
            });
        if removed {
            captures.extend(session.capture_ids());
            if let Some(input) = session.remote.as_ref().and_then(|remote| remote.input) {
                closed_inputs.push(input);
            }
        }
        !removed
    });
    let mut sibling_answers = Vec::new();
    generation.portal_pending.retain(|pending| {
        let PortalPendingKind::BeginStream {
            session_handle,
            capture,
        } = &pending.kind
        else {
            return true;
        };
        if !closed_sessions
            .iter()
            .any(|(handle, application, instance)| {
                handle == session_handle
                    && application == &pending.application_id
                    && *instance == pending.application_instance
            })
        {
            return true;
        }
        captures.insert(*capture);
        sibling_answers.push(portal_refusal(
            pending.broker_request,
            portal::Refusal::Transport,
        ));
        false
    });
    generation
        .portal_screenshots
        .retain(|approval| !captures.contains(&approval.approval.capture));
    let mut actions = withdrawn_question;
    actions.extend(sibling_answers);
    if !closed_inputs.is_empty() {
        actions.push(DesktopAction::StopInputStreams {
            inputs: closed_inputs,
        });
    }
    actions.push(stop_portal_captures(&mut generation, captures));
    write_generation_state(state, generation);
    desktop_actions(actions)
}

pub(super) fn stop_portal_capture(state: &mut DesktopState, capture: u64) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    let (captures, mut actions) =
        retire_portal_capture_group(&mut generation, capture, portal::Refusal::Cancelled);
    actions.push(stop_portal_captures(&mut generation, captures));
    write_generation_state(state, generation);
    desktop_actions(actions)
}

pub(super) fn stop_portal_application(
    state: &mut DesktopState,
    application_id: &str,
    application_instance: DesktopApplicationInstance,
) -> DesktopAction {
    let mut generation = owned_generation_state(state);
    // Which window was putting the standing question, before the removal below
    // possibly takes it: a question retired because the program that asked has
    // gone leaves that window with nothing to answer.
    let question_window = generation
        .portal_file_chooser
        .as_ref()
        .and_then(|chooser| chooser.window);
    let mut actions =
        remove_portal_application(&mut generation, application_id, application_instance);
    let retired = generation.portal_file_chooser.is_none();
    // The window that has just ended is not one to wait for.
    let question_window = question_window.filter(|window| {
        application_id != FILE_EXPLORER_APPLICATION_ID || *window != application_instance
    });
    if retired {
        actions.extend(close_the_question_window(
            state,
            &mut generation,
            question_window,
        ));
    }
    write_generation_state(state, generation);
    desktop_actions(actions)
}

pub(super) fn remove_portal_application(
    generation: &mut GenerationState,
    application_id: &str,
    application_instance: DesktopApplicationInstance,
) -> Vec<DesktopAction> {
    let mut actions = revoke_trash_work(generation, Some((application_id, application_instance)));
    let mut captures = BTreeSet::new();
    let owns = |owner: &str, instance: DesktopApplicationInstance| {
        owner == application_id && instance == application_instance
    };
    generation.portal_questions.retain(|q| {
        if !owns(&q.application_id, q.application_instance) {
            return true;
        }
        actions.push(q.refuse(portal::Refusal::Cancelled));
        false
    });
    if generation
        .portal_wallpaper
        .as_ref()
        .is_some_and(|p| owns(&p.application_id, p.application_instance))
    {
        let pending = generation
            .portal_wallpaper
            .take()
            .expect("the exact wallpaper owner matched");
        portal_wallpaper::cancel(pending.broker_request);
        actions.push(portal_refusal(
            pending.broker_request,
            portal::Refusal::Cancelled,
        ));
    }
    if generation
        .portal_color
        .as_ref()
        .is_some_and(|color| owns(&color.application_id, color.application_instance))
    {
        actions.extend(retire_color(generation, portal::Refusal::Cancelled));
    }
    if generation
        .portal_picker
        .as_ref()
        .is_some_and(|picker| owns(&picker.application_id, picker.application_instance))
    {
        let picker = generation.portal_picker.take().expect("picker matched");
        actions.push(portal_refusal(
            picker.broker_request,
            portal::Refusal::Cancelled,
        ));
    }
    if generation
        .portal_print
        .as_ref()
        .is_some_and(|p| owns(&p.application_id, p.application_instance))
    {
        let p = generation.portal_print.take().unwrap();
        actions.push(portal_refusal(p.broker_request, portal::Refusal::Cancelled));
    }
    generation
        .portal_print_completions
        .retain(|p| !owns(&p.application_id, p.application_instance));
    generation
        .portal_file_completions
        .retain(|completion| !owns(&completion.application_id, completion.application_instance));
    if generation
        .portal_file_chooser
        .as_ref()
        .is_some_and(|chooser| owns(&chooser.application_id, chooser.application_instance))
    {
        let chooser = generation
            .portal_file_chooser
            .take()
            .expect("file chooser matched");
        actions.push(retire_file_question(chooser, portal::Refusal::Cancelled));
    }
    // The window putting the question is a launch of its own, and one that
    // ends without answering leaves a program waiting on nothing.
    actions.extend(portal_file_chooser_window_exited(
        generation,
        application_id,
        application_instance,
    ));
    forget_withdrawn_question_window(generation, application_id, application_instance);
    generation.portal_pending.retain(|pending| {
        if !owns(&pending.application_id, pending.application_instance) {
            return true;
        }
        let capture = match pending.kind {
            PortalPendingKind::BeginStream { capture, .. }
            | PortalPendingKind::WriteScreenshot { capture } => capture,
        };
        captures.insert(capture);
        actions.push(portal_refusal(
            pending.broker_request,
            portal::Refusal::Cancelled,
        ));
        false
    });
    generation.portal_sessions.retain(|session| {
        if !owns(&session.application_id, session.application_instance) {
            return true;
        }
        captures.extend(session.capture_ids());
        if let Some(input) = session.remote.as_ref().and_then(|r| r.input) {
            actions.push(DesktopAction::StopInputStreams {
                inputs: vec![input],
            });
        }
        false
    });
    generation.portal_screenshots.retain(|screenshot| {
        let keep = !owns(&screenshot.application_id, screenshot.application_instance);
        if !keep {
            captures.insert(screenshot.approval.capture);
        }
        keep
    });
    actions.push(stop_portal_captures(generation, captures));
    actions
}

pub(super) fn stop_all_portal_work(
    state: &mut DesktopState,
    reason: portal::Refusal,
) -> DesktopAction {
    reset_portal_indicators();
    let resources = opening_services::advance_resources(state, 0, true);
    let mut generation = owned_generation_state(state);
    let mut actions = retire_color(&mut generation, reason);
    actions.push(resources);
    actions.extend(
        generation
            .portal_questions
            .drain(..)
            .map(|q| q.refuse(reason)),
    );
    actions.extend(revoke_trash_work(&mut generation, None));
    let mut captures = BTreeSet::new();
    if let Some(pending) = generation.portal_wallpaper.take() {
        portal_wallpaper::cancel(pending.broker_request);
        actions.push(portal_refusal(pending.broker_request, reason));
    }
    if let Some(picker) = generation.portal_picker.take() {
        actions.push(portal_refusal(picker.broker_request, reason));
    }
    if let Some(chooser) = generation.portal_file_chooser.take() {
        let window = chooser.window;
        actions.push(retire_file_question(chooser, reason));
        actions.extend(close_the_question_window(state, &mut generation, window));
    }
    if let Some(p) = generation.portal_print.take() {
        actions.push(portal_refusal(p.broker_request, reason));
    }
    generation.portal_print_completions.clear();
    generation.portal_file_completions.clear();
    for pending in generation.portal_pending.drain(..) {
        captures.insert(match pending.kind {
            PortalPendingKind::BeginStream { capture, .. }
            | PortalPendingKind::WriteScreenshot { capture } => capture,
        });
        actions.push(portal_refusal(pending.broker_request, reason));
    }
    for capture in generation
        .portal_sessions
        .iter()
        .flat_map(PortalSession::capture_ids)
    {
        captures.insert(capture);
    }
    for screenshot in &generation.portal_screenshots {
        captures.insert(screenshot.approval.capture);
    }
    actions.push(DesktopAction::StopInputStreams {
        inputs: generation
            .portal_sessions
            .iter()
            .filter_map(|s| s.remote.as_ref().and_then(|r| r.input))
            .collect(),
    });
    generation.portal_sessions.clear();
    generation.portal_screenshots.clear();
    actions.push(stop_portal_captures(&mut generation, captures));
    write_generation_state(state, generation);
    desktop_actions(actions)
}

pub(super) fn persistent_state(state: &DesktopState) -> Rc<PersistentState> {
    state.persistent_state.shared()
}

pub(super) fn owned_persistent_state(state: &DesktopState) -> PersistentState {
    PersistentState::clone(&persistent_state(state))
}

pub(super) fn validate_private_state(state: &DesktopState) -> Result<()> {
    validate_private_state_inner(state, false)
}

pub(super) fn validate_private_state_for_live_update(state: &DesktopState) -> Result<()> {
    validate_private_state_inner(state, true)
}

pub(super) fn validate_saved_settings(persistent: &PersistentState) -> Result<()> {
    if !persistent.camera.validate() {
        bail!("Camera preferences exceed their bounds")
    }
    validate_mouse_preferences(&persistent.mouse_devices)?;
    validate_tablet_preferences(&persistent.tablet_devices)?;
    if let Some(repeat) = persistent.key_repeat {
        key_repeat_schedule(repeat).context("the chosen key repeat")?;
    }
    validate_mouse_identity_history(persistent)?;
    if !valid_window_rules(&persistent.window_rules) {
        bail!("window rules exceed their bounds or are malformed");
    }
    if !valid_startup_arrangements(&persistent.startup_arrangements) {
        bail!("startup arrangements exceed their bounds or are malformed");
    }
    if !valid_choice_repositories(persistent) {
        bail!("repository choice names exceed their bounds or are malformed");
    }
    if persistent.deleted_warnings.len() > warnings::MAX_WARNINGS
        || persistent
            .deleted_warnings
            .iter()
            .any(|identity| !identity.is_valid())
    {
        bail!("deleted warning identities exceed their bounds or are malformed");
    }
    persistent.background_portal.validate()?;
    if !valid_saved_shortcut_assignments(&persistent.application_shortcuts) {
        bail!("invalid saved application shortcuts");
    }
    persistent.display_color.validate()?;
    validate_saved_desktop_shortcuts(persistent)?;
    validate_saved_autostart(persistent)?;
    validate_saved_own_files(persistent)?;
    Ok(())
}

fn validate_private_state_inner(
    state: &DesktopState,
    await_capture_completions: bool,
) -> Result<()> {
    // A JSON value that could not be taken in where it arrived is refused
    // before any policy validator reads the typed state.
    state.persistent_state.admitted()?;
    if !state.persistent_state.is_null() {
        validate_saved_settings(&persistent_state(state))?;
    }
    state.generation_state.admitted()?;
    validate_background(state)?;
    validate_application_shortcuts(state)?;
    validate_display_color_state(state)?;
    validate_desktop_shortcuts(state)?;
    if !state.generation_state.is_null() {
        let generation = generation_state(state);
        generation.media_recall.validate()?;
        if generation.launches.entry_ids.len() > super::launch_placeholders::MAX_LAUNCH_ENTRIES
            || generation.launches.entry_ids.iter().any(|(context, id)| {
                *context == 0 || !super::launch_placeholders::launch_entry_id_fits(id)
            })
        {
            bail!("remembered launch entries exceed their bounds or are malformed");
        }
        if !generation.network_monitor.valid() {
            bail!("network monitor subscriptions exceed their bounds or contain invalid facts");
        }
        if !generation.camera.validate(&persistent_state(state).camera)
            || !validate_camera_leases(state, await_capture_completions)
        {
            bail!("Camera authority does not match its permissions or retained service sockets");
        }
        validate_portal_state(state, &generation, await_capture_completions)?;
        validate_color_state(state, &generation, await_capture_completions)?;
        generation.resource_open.validate()?;
        validate_own_files_transfers(&generation.own_files_transfers)?;
        generation.email_compose.validate()?;
        if generation.portal_withdrawn_question_windows.len() > MAX_WITHDRAWN_QUESTION_WINDOWS {
            bail!("withdrawn file question windows exceed their bound");
        }
        validate_polkit_state(&generation)?;
        if !generation.notifications.valid() {
            bail!("notification state exceeds its bounds or has inconsistent identities");
        }
        validate_notification_policy(&generation)?;
        portal_notifications::validate(&generation)?;
        portal_notification_service::validate(&generation)?;
        dynamic_launcher_service::validate(&generation)?;
        validate_shutdown_state(&generation)?;
        validate_chip_close_state(&generation)?;
        validate_snip_state(state, &generation)?;
        validate_recording_state(state, &generation)?;
        validate_application_crash_state(&generation)?;
        validate_appearance_crash_state(&generation)?;
        validate_virtual_desktops(&generation)?;
        validate_tab_groups(&generation)?;
        validate_slot_dividers(&generation)?;
        validate_tiling(&generation)?;
        validate_ui_inventory_state(&generation)?;
        validate_application_activation(&generation)?;
        validate_status_feedback(&generation)?;
        validate_dictation(&generation)?;
        validate_charge_policy(&generation.power)?;
        if let Some(choice) = &generation.lock_keyboard {
            if generation.lock.is_none() {
                bail!("a recovery keyboard is retained without the lock screen");
            }
            validated_keyboard_choice(&choice.layout, &choice.variant, &choice.options)
                .map_err(anyhow::Error::msg)?;
        }
        if generation.lock.is_some_and(|lock| {
            lock.keyboard_settle_micros > SWITCH_USER_SETTLE_MICROS
                || lock.keyboard_selected > MAX_KEYBOARD_LAYOUTS * 2
        }) {
            bail!("lock keyboard controls exceed their bounds");
        }
        // Do not reject stale window IDs in `attention_windows` here: the broker can close windows
        // between generation requests and migration prunes them.
        // Enforce only the `MAX_ATTENTION_WINDOWS` bound.
        if generation.attention_windows.len() > MAX_ATTENTION_WINDOWS {
            bail!("window focus policy state exceeds its bound");
        }
        validate_foreground(&generation)?;
        validate_window_recovery(&generation)?;
        validate_autoscroll(&generation)?;
    }
    validate_autostart(&generation_state(state), &persistent_state(state))?;
    Ok(())
}

pub(super) fn validate_snip_state(
    state: &DesktopState,
    generation: &GenerationState,
) -> Result<()> {
    if let Some(save) = generation.picture_save.as_ref() {
        validate_picture_save(save)?;
    }
    let saving = generation
        .picture_save
        .as_ref()
        .and_then(PictureSave::held_frame);
    let Some(snip) = generation.snip.as_ref() else {
        let coloring = generation
            .portal_color
            .as_ref()
            .and_then(PortalColorRequest::held_frame);
        if (coloring.is_some() && saving.is_some())
            || state.appearance.held_desktop_frame != coloring.or(saving)
        {
            bail!("a held desktop frame is retained without its selecting tool");
        }
        return Ok(());
    };
    if saving.is_some() {
        bail!("the snipping tool is open while a picture still holds the frame");
    }
    if snip.frame == 0
        || snip.output >= snip.outputs.len()
        || snip.outputs.is_empty()
        || state.appearance.held_desktop_frame
            != Some(HeldDesktopFrame {
                frame: snip.frame,
                presented: snip.kind == SnipKind::Picture,
            })
    {
        bail!("the snipping tool is detached from its held desktop frame or display layout");
    }
    if snip.outputs.iter().any(|output| {
        output.width <= 0
            || output.height <= 0
            || output.x.checked_add(output.width).is_none()
            || output.y.checked_add(output.height).is_none()
    }) || desktop_bounds(&snip.outputs).is_none()
    {
        bail!("the snipping tool carries an invalid frozen display rectangle");
    }
    let mut windows = BTreeSet::new();
    for window in &snip.windows {
        if window.window == 0
            || !windows.insert(window.window)
            || [window.hit_rectangle, window.capture_rectangle]
                .iter()
                .any(|rectangle| {
                    rectangle.width <= 0
                        || rectangle.height <= 0
                        || rectangle.x.checked_add(rectangle.width).is_none()
                        || rectangle.y.checked_add(rectangle.height).is_none()
                })
            || !snip
                .outputs
                .iter()
                .any(|output| overlaps(*output, window.capture_rectangle))
            || !window.hit_rectangle.contains(Point {
                x: f64::from(window.capture_rectangle.x),
                y: f64::from(window.capture_rectangle.y),
            })
            || !window.hit_rectangle.contains(Point {
                x: f64::from(window.capture_rectangle.right() - 1),
                y: f64::from(window.capture_rectangle.bottom() - 1),
            })
        {
            bail!("the snipping tool carries an invalid frozen window target");
        }
    }
    if snip
        .focused_window
        .is_some_and(|focused| !windows.contains(&focused))
    {
        bail!("the snipping tool's frozen focus is not one of its window targets");
    }
    if let Some(drag) = snip.drag {
        if snip.mode != SnipMode::Region
            || drag.button == 0
            || !drag.origin.x.is_finite()
            || !drag.origin.y.is_finite()
        {
            bail!("the snipping tool carries an invalid frozen-region drag");
        }
    }
    Ok(())
}

pub(super) fn portal_running_capture_matches(
    running: &seeddesk_core::desktop_protocol::DesktopCapture,
    approval: &PortalApproval,
    application_instance: DesktopApplicationInstance,
) -> bool {
    let (width, height) = capture_device_size(approval.source.region(), approval.scale_percent);
    running.capture == approval.capture
        && running.source == approval.source.identity()
        && running.cursor_mode == approval.cursor_mode
        && running.scale_percent == approval.scale_percent
        && running.frames_per_second == portal::PORTAL_FRAME_RATE
        && u32::try_from(width).ok() == Some(running.width)
        && u32::try_from(height).ok() == Some(running.height)
        && running.application_instance == Some(application_instance)
}

pub(super) fn validate_portal_state(
    state: &DesktopState,
    generation: &GenerationState,
    await_capture_completions: bool,
) -> Result<()> {
    if !generation.portal_trash.valid() {
        bail!("generation Trash worker accounting has invalid bounds or identities");
    }
    if !generation.camera.validate(&persistent_state(state).camera) {
        bail!("Camera state is invalid")
    }
    if generation.portal_pointer_buttons.len() > 16
        || generation.portal_pointer_buttons.contains(&0)
    {
        bail!("generation portal state carries invalid held pointer buttons");
    }
    if generation.has_portal_work()
        && generation.portal_policy_version != portal::POLICY_WIRE_VERSION
    {
        bail!(
            "generation portal state uses policy version {}, not {}",
            generation.portal_policy_version,
            portal::POLICY_WIRE_VERSION
        );
    }
    if generation.portal_pending.len() > portal::MAX_PORTAL_REQUESTS
        || generation.portal_screenshots.len() > portal::MAX_PORTAL_REQUESTS
    {
        bail!("generation portal state exceeds its session or request bound");
    }
    let valid_application = |application: &str| {
        !application.is_empty()
            && application.len() <= 256
            && !application.chars().any(char::is_control)
    };
    let valid_instance = |instance: DesktopApplicationInstance| match instance {
        DesktopApplicationInstance::Launch { serial } => serial != 0,
        DesktopApplicationInstance::Process { pid, .. } => pid != 0,
    };
    let valid_approval = |approval: &PortalApproval| {
        approval.capture != 0
            && matches!(
                approval.cursor_mode,
                DesktopCaptureCursorMode::Hidden | DesktopCaptureCursorMode::Embedded
            )
            && validate_capture_stream(approval.source.region(), approval.scale_percent, 1).is_ok()
    };
    let mut handles = BTreeSet::new();
    let mut captures = BTreeSet::new();
    for session in &generation.portal_sessions {
        if !valid_portal_handle(&session.handle, "session")
            || !valid_application(&session.application_id)
            || !valid_instance(session.application_instance)
            || !handles.insert((session.application_instance, session.handle.as_str()))
        {
            bail!("generation portal state carries an invalid or duplicate session");
        }
        if let Some(remote) = session.remote.as_ref() {
            if remote.devices.is_some_and(|d| d == 0 || d & !3 != 0)
                || remote.input == Some(0)
                || (remote.input.is_some()
                    && (!session.start_attempted || remote.devices.is_none()))
                || (remote.connected && remote.input.is_none())
            {
                bail!("invalid remote input authority");
            }
        }
        if let Some(selection) = session.selection {
            if selection.source_types == 0
                || selection.source_types & !(portal::SOURCE_MONITOR | portal::SOURCE_WINDOW) != 0
                || !matches!(
                    selection.cursor_mode,
                    portal::CURSOR_HIDDEN | portal::CURSOR_EMBEDDED
                )
            {
                bail!("generation portal state carries an unsupported source selection");
            }
        }
        if session.start_attempted
            && session.selection.is_none()
            && session.remote.as_ref().is_none_or(|r| r.devices.is_none())
        {
            bail!("generation portal state starts a session before selecting sources");
        }
        if !session.additional_approvals.is_empty()
            && (session.approved.is_none()
                || session.remote.is_some()
                || !session
                    .selection
                    .is_some_and(|selection| selection.multiple))
        {
            bail!("additional portal approvals require a multiple-source session");
        }
        let mut sources = BTreeSet::new();
        for approval in session.approvals() {
            let (source_type, display, window) = match &approval.source {
                DesktopCaptureSource::Monitor { display, .. } => {
                    (portal::SOURCE_MONITOR, display.as_str(), 0)
                }
                DesktopCaptureSource::Window { window, .. } => (portal::SOURCE_WINDOW, "", *window),
                DesktopCaptureSource::DesktopRegion { .. } => (0, "", 0),
            };
            if !session.start_attempted
                || !valid_approval(approval)
                || !captures.insert(approval.capture)
                || !sources.insert((source_type, display, window))
                || (source_type == portal::SOURCE_MONITOR && display.is_empty())
                || (source_type == portal::SOURCE_WINDOW && window == 0)
                || !session.selection.is_some_and(|selection| {
                    selection.source_types & source_type != 0
                        && (selection.cursor_mode == portal::CURSOR_EMBEDDED)
                            == (approval.cursor_mode == DesktopCaptureCursorMode::Embedded)
                })
            {
                bail!("generation portal state carries an invalid capture approval");
            }
        }
        if session.capture.is_some_and(|capture| {
            session
                .approved
                .as_ref()
                .is_none_or(|approval| approval.capture != capture)
        }) || session.additional_captures.iter().any(|capture| {
            !session
                .additional_approvals
                .iter()
                .any(|approval| approval.capture == *capture)
        }) {
            bail!("generation portal state runs a capture without its exact approval");
        }
        for capture in session.running_captures() {
            let running = state
                .captures
                .iter()
                .find(|running| running.capture == capture);
            let matches_running = running.is_some_and(|running| {
                session.approvals().any(|approval| {
                    portal_running_capture_matches(running, approval, session.application_instance)
                })
            });
            // An omitted live record may have its completion queued behind
            // this request. A present record must match every approved fact.
            let completion_pending = running.is_none() && await_capture_completions;
            if !matches_running && !completion_pending {
                bail!("generation portal state names a capture the broker is not running");
            }
        }
    }
    validate_waiting_questions(state, generation)?;
    let mut requests = generation
        .portal_questions
        .iter()
        .map(|q| (q.application_instance, q.request_handle()))
        .collect::<BTreeSet<_>>();
    if let Some(pending) = generation.portal_wallpaper.as_ref() {
        if !portal_wallpaper::valid(pending)
            || !valid_instance(pending.application_instance)
            || generation.locked()
            || !requests.insert((
                pending.application_instance,
                pending.request_handle.as_str(),
            ))
        {
            bail!("generation portal state carries an invalid wallpaper request");
        }
    }
    if let Some(color) = generation.portal_color.as_ref() {
        if !valid_application(&color.application_id)
            || !valid_instance(color.application_instance)
            || !requests.insert((color.application_instance, color.request_handle.as_str()))
            || (color.capture != 0 && !captures.insert(color.capture))
        {
            bail!("invalid or duplicate color request identity");
        }
    }
    if let Some(picker) = generation.portal_picker.as_ref() {
        let selected = picker
            .selected
            .iter()
            .chain(&picker.additional_selected)
            .collect::<Vec<_>>();
        if (!picker.additional_selected.is_empty()
            && (picker.selected.is_none() || !portal_picker_allows_multiple_in(generation, picker)))
            || selected
                .iter()
                .enumerate()
                .any(|(index, choice)| selected[..index].contains(choice))
        {
            bail!("portal picker carries an invalid source set");
        }
        if !valid_portal_handle(&picker.request_handle, "request")
            || !valid_application(&picker.application_id)
            || !valid_instance(picker.application_instance)
            || (picker.allowed_types == 0
                && !matches!(picker.purpose, PortalPickerPurpose::RemoteDesktop { .. }))
            || picker.allowed_types & !(portal::SOURCE_MONITOR | portal::SOURCE_WINDOW) != 0
            || !matches!(
                picker.cursor_mode,
                portal::CURSOR_HIDDEN | portal::CURSOR_EMBEDDED
            )
            || !picker
                .origin
                .as_ref()
                .is_none_or(DesktopServiceOrigin::is_bounded)
            || !requests.insert((picker.application_instance, picker.request_handle.as_str()))
        {
            bail!("generation portal state carries an invalid consent picker");
        }
        if let PortalPickerPurpose::ScreenCast { session_handle }
        | PortalPickerPurpose::RemoteDesktop { session_handle } = &picker.purpose
        {
            if !generation.portal_sessions.iter().any(|session| {
                session.handle == *session_handle
                    && session.application_id == picker.application_id
                    && session.application_instance == picker.application_instance
                    && session.start_attempted
            }) {
                bail!("generation portal picker is detached from its ScreenCast session");
            }
        }
    }
    if let Some(p) = &generation.portal_print {
        if generation.portal_picker.is_some()
            || generation.portal_file_chooser.is_some()
            || p.broker_request == 0
            || p.wait_micros > 500_000
            || !(0..=286).contains(&p.scroll)
            || p.focus > 8
            || p.range_cursor > p.page_ranges.len()
            || p.range_anchor > p.page_ranges.len()
            || !p
                .page_ranges
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, ',' | '-' | ' '))
            || !valid_portal_handle(&p.request_handle, "request")
            || !valid_application(&p.application_id)
            || !valid_instance(p.application_instance)
            || !p.origin.is_bounded()
            || !valid_print_request(&p.request)
            || !requests.insert((p.application_instance, p.request_handle.as_str()))
            || p.parent_window.is_some_and(|parent| {
                state.windows.iter().any(|w| {
                    w.id == parent
                        && (w.application_id.as_deref() != Some(&p.application_id)
                            || w.application_instance != Some(p.application_instance))
                })
            })
        {
            bail!("generation portal state carries an invalid print dialog");
        }
    }
    if generation.portal_print_completions.len() > portal::MAX_PORTAL_REQUESTS {
        bail!("too many prepared print requests");
    }
    for p in &generation.portal_print_completions {
        if p.remaining_micros == 0
            || p.remaining_micros > 120_000_000
            || !valid_portal_handle(&p.request_handle, "request")
            || !valid_application(&p.application_id)
            || !valid_instance(p.application_instance)
            || !requests.insert((p.application_instance, p.request_handle.as_str()))
        {
            bail!("invalid prepared print request");
        }
    }
    if let Some(chooser) = generation.portal_file_chooser.as_ref() {
        // Portal callers supply an exported parent handle, whereas SeedDesk's own applications
        // (`FileQuestionAsker::Application`) export none and are parented directly to their
        // launch's window.
        let parent_unnamed = chooser.request.parent_window.is_empty()
            && chooser.asker != FileQuestionAsker::Application;
        let valid_parent = match (chooser.parent_window, parent_unnamed) {
            // A named handle that nothing exports leaves the request without a
            // parent, which is what an unparented chooser is: no window is
            // claimed, so there is nothing here to fabricate.
            (None, _) => true,
            // Check only that `parent` does not belong to another app or instance rather than
            // requiring it to still exist.
            // Canonical windows can close between events, and requiring existence would fail state
            // migration instead of retiring the chooser.
            (Some(parent), false) => !state.windows.iter().any(|window| {
                window.id == parent
                    && (window.application_id.as_deref() != Some(chooser.application_id.as_str())
                        || window.application_instance != Some(chooser.application_instance))
            }),
            (Some(_), true) => false,
        };
        // The ticket is the whole of the request's authority, so a state
        // carrying one that could never have been minted here is refused
        // rather than migrated.
        let valid_ticket = valid_file_chooser_ticket(&chooser.ticket);
        // Enforce strict asker/handle pairing so portal callers cannot be answered in Mutator's
        // form or vice versa.
        // Includes legacy Mutator folder-question state handed over across a reload.
        let valid_asker = match chooser.asker {
            FileQuestionAsker::DisplayColor => {
                chooser.request_handle == COLOR_PROFILE_QUESTION_HANDLE
                    && chooser.application_id == SETTINGS_APPLICATION_ID
                    && chooser.request.kind
                        == portal::FileChooserKind::OpenFile {
                            multiple: false,
                            directory: false,
                        }
            }
            FileQuestionAsker::Portal => valid_portal_file_question_handle(&chooser.request_handle),
            // An application's question is only ever put by an application,
            // under its own handle, and never writes a set of named files.
            FileQuestionAsker::Application => {
                chooser.request_handle == APPLICATION_QUESTION_HANDLE
                    && chooser.application_id != MUTATOR_APPLICATION_ID
                    && !matches!(
                        chooser.request.kind,
                        portal::FileChooserKind::SaveFiles { .. }
                    )
            }
            FileQuestionAsker::Mutator => {
                chooser.application_id == MUTATOR_APPLICATION_ID
                    && match chooser.request_handle.as_str() {
                        MUTATOR_SAVE_QUESTION_HANDLE => {
                            chooser.request.kind == portal::FileChooserKind::SaveFile
                        }
                        EARLIER_MUTATOR_FOLDER_QUESTION_HANDLE => {
                            chooser.request.kind
                                == portal::FileChooserKind::OpenFile {
                                    multiple: false,
                                    directory: true,
                                }
                        }
                        _ => false,
                    }
            }
        };
        if (chooser.broker_request == 0 && chooser.asker != FileQuestionAsker::DisplayColor)
            || !valid_asker
            || !chooser.places.is_empty() && chooser.asker != FileQuestionAsker::Application
            || !valid_file_question_places(&chooser.places)
            || !valid_place_sources(&chooser.place_sources, chooser.places.len())
            || !valid_selection_receipt_state(chooser)
            || !valid_pick_check(chooser)
            || (!chooser.place_sources.is_empty()
                && (chooser.asker != FileQuestionAsker::Application
                    || !bounded_text(&chooser.place_source_key, false)))
            || !valid_portal_handle(&chooser.request_handle, "request")
            || !valid_application(&chooser.application_id)
            || !valid_instance(chooser.application_instance)
            || !chooser.origin.is_bounded()
            || !valid_policy_file_chooser_request(&chooser.request)
            || !valid_parent
            || !valid_ticket
            || path_from_bytes(&chooser.directory).is_none()
            || chooser.window.is_some_and(|window| !valid_instance(window))
            // The wait is only ever about a window arriving, so a claimed
            // question carries none and an unclaimed one carries no more than
            // this desktop ever gives out.
            || chooser.claim_wait_micros > FILE_CHOOSER_CLAIM_MICROS
            || chooser.window.is_some() && chooser.claim_wait_micros != 0
            || !requests.insert((
                chooser.application_instance,
                chooser.request_handle.as_str(),
            ))
        {
            bail!("generation portal state carries an invalid file chooser");
        }
    }
    if generation.portal_file_completions.len() > portal::MAX_PORTAL_REQUESTS {
        bail!("generation portal state carries too many file completions");
    }
    for completion in &generation.portal_file_completions {
        if !valid_portal_handle(&completion.request_handle, "request")
            || !valid_application(&completion.application_id)
            || !valid_instance(completion.application_instance)
            || !requests.insert((
                completion.application_instance,
                completion.request_handle.as_str(),
            ))
        {
            bail!("generation portal state carries an invalid file completion");
        }
    }
    if generation.portal_file_selection_receipts.len() > MAX_ACCEPTED_FILE_SELECTION_RECEIPTS {
        bail!("generation portal state carries too many accepted file selection receipts");
    }
    let mut accepted_selections = BTreeSet::new();
    for receipt in &generation.portal_file_selection_receipts {
        if !valid_file_chooser_ticket(&receipt.ticket)
            || !valid_instance(receipt.window)
            || !valid_file_selection_transfer_id(&receipt.transfer)
            || !accepted_selections.insert((
                receipt.window,
                receipt.ticket.as_str(),
                receipt.transfer.as_str(),
            ))
        {
            bail!("generation portal state carries an invalid accepted file selection receipt");
        }
    }
    for screenshot in &generation.portal_screenshots {
        if !valid_portal_handle(&screenshot.request_handle, "request")
            || !valid_application(&screenshot.application_id)
            || !valid_instance(screenshot.application_instance)
            || !valid_approval(&screenshot.approval)
            || !requests.insert((
                screenshot.application_instance,
                screenshot.request_handle.as_str(),
            ))
            || !captures.insert(screenshot.approval.capture)
        {
            bail!("generation portal state carries an invalid screenshot approval");
        }
    }
    let mut broker_requests = BTreeSet::new();
    if let Some(pending) = generation.portal_wallpaper.as_ref() {
        broker_requests.insert(pending.broker_request);
    }
    if let Some(p) = &generation.portal_print {
        broker_requests.insert(p.broker_request);
    }
    if let Some(chooser) = generation.portal_file_chooser.as_ref() {
        broker_requests.insert(chooser.broker_request);
        if let Some(producer) = chooser.acquiring {
            broker_requests.insert(producer);
        }
        if let Some(consumer) = chooser.confirming {
            broker_requests.insert(consumer);
        }
    }
    let mut pending_screenshot_requests = BTreeSet::new();
    for pending in &generation.portal_pending {
        if pending.broker_request == 0
            || !valid_application(&pending.application_id)
            || !valid_instance(pending.application_instance)
            || !broker_requests.insert(pending.broker_request)
        {
            bail!("generation portal state carries an invalid pending service call");
        }
        match &pending.kind {
            PortalPendingKind::BeginStream {
                session_handle,
                capture,
            } => {
                let approved = generation.portal_sessions.iter().find_map(|session| {
                    (session.handle == *session_handle
                        && session.application_id == pending.application_id
                        && session.application_instance == pending.application_instance)
                        .then(|| {
                            session
                                .approvals()
                                .find(|approval| approval.capture == *capture)
                        })
                        .flatten()
                });
                let running = state
                    .captures
                    .iter()
                    .find(|running| running.capture == *capture);
                let running_matches = match (approved, running) {
                    (Some(approval), Some(running)) => portal_running_capture_matches(
                        running,
                        approval,
                        pending.application_instance,
                    ),
                    // A pending record with no canonical running stream yet is valid on the initial
                    // response that also emits `StartCaptureStream`.
                    // All later states hit the branch above once the running record exists.
                    (Some(_), None) => true,
                    _ => false,
                };
                if !pending.request_handle.is_empty() || !running_matches {
                    bail!("pending portal stream is detached from its approval");
                }
            }
            PortalPendingKind::WriteScreenshot { capture } => {
                let owner = (
                    pending.application_instance,
                    pending.request_handle.as_str(),
                );
                if !valid_portal_handle(&pending.request_handle, "request")
                    // Binds each screenshot write to an existing approval via `requests`, while
                    // `pending_screenshot_requests` rejects two live writes trying to consume the
                    // same approval.
                    || !requests.contains(&owner)
                    || !pending_screenshot_requests.insert(owner)
                    || !generation.portal_screenshots.iter().any(|approval| {
                        approval.request_handle == pending.request_handle
                            && approval.application_id == pending.application_id
                            && approval.application_instance == pending.application_instance
                            && approval.approval.capture == *capture
                    })
                {
                    bail!("pending portal screenshot is detached from its approval");
                }
            }
        }
    }
    Ok(())
}

/// Validates a chip's "Close all" queue: enforces `MAX_CHIP_CLOSE_WINDOWS` and uniqueness so a
/// single press cannot repeatedly ask a client to close the same window.
pub(super) fn validate_chip_close_state(generation: &GenerationState) -> Result<()> {
    if generation.closing.len() > MAX_CHIP_CLOSE_WINDOWS {
        bail!("a chip's queued window closes exceed their bound");
    }
    let mut queued = BTreeSet::new();
    for window in &generation.closing {
        if *window == 0 || !queued.insert(*window) {
            bail!("a chip's queued window close is zero or duplicated");
        }
    }
    Ok(())
}

pub(super) fn validate_shutdown_state(generation: &GenerationState) -> Result<()> {
    if generation.cancel_restored_shutdown == Some(0) {
        bail!("a restored shutdown cancellation has a zero transaction");
    }
    let Some(shutdown) = generation.shutdown.as_ref() else {
        return Ok(());
    };
    // Locking ends every session end begun before the curtain, so one that
    // stands with the lock was begun in front of it by Super+Escape, and the
    // lock, not the shutdown, keeps the window to give the keyboard back to.
    if generation.locked()
        && matches!(
            shutdown,
            ShutdownState::Confirmation(ShutdownConfirmation {
                restore_focus: Some(_),
                ..
            })
        )
    {
        bail!("a shutdown question in front of the lock screen would give a window the keyboard");
    }
    let owner = match shutdown {
        ShutdownState::Confirmation(confirmation) => confirmation.owner,
        ShutdownState::Running(transaction) => transaction.owner,
    };
    if owner.pid == 0 || owner.start_ticks == 0 {
        bail!("a shutdown surface has no generation process identity");
    }
    let ShutdownState::Running(transaction) = shutdown else {
        return Ok(());
    };
    if transaction.transaction == 0
        || transaction.grace_remaining_micros > SHUTDOWN_GRACE_MICROS
        || transaction.asked_windows.len() > MAX_SHUTDOWN_TRACKED_WINDOWS
        || transaction.end_sent && !transaction.query_sent
    {
        bail!("a polite shutdown transaction exceeds its bounds or has invalid phase state");
    }
    let mut pending_windows = BTreeSet::new();
    let mut pending_captures = BTreeSet::new();
    let mut query = 0;
    let mut end = 0;
    for operation in &transaction.pending {
        match operation {
            ShutdownOperation::CloseWindow { window }
                if *window == 0
                    || transaction.asked_windows.contains(window)
                    || !pending_windows.insert(*window) =>
            {
                bail!("a shutdown window close is zero, duplicated, or already sent");
            }
            ShutdownOperation::StopCapture { capture }
                if transaction.asked_captures.contains(capture)
                    || !pending_captures.insert(*capture) =>
            {
                bail!("a shutdown capture stop is duplicated or already sent");
            }
            ShutdownOperation::QueryParticipants => query += 1,
            ShutdownOperation::EndParticipants => end += 1,
            ShutdownOperation::CloseWindow { .. } | ShutdownOperation::StopCapture { .. } => {}
        }
    }
    if query > 1
        || end > 1
        || transaction.asked_windows.len() + pending_windows.len() > MAX_SHUTDOWN_TRACKED_WINDOWS
        || query == 1 && transaction.query_sent
        || end == 1 && (!transaction.query_sent || transaction.end_sent)
    {
        bail!("a shutdown transaction queues an inconsistent end-session phase");
    }
    Ok(())
}

/// Validates migrated recording state beyond serde shape before any launch: paths must stay inside
/// the two recording boundaries, opaque audio IDs must stay bounded, and fixed stream facts must
/// agree with any present broker report.
pub(super) fn validate_recording_state(
    state: &DesktopState,
    generation: &GenerationState,
) -> Result<()> {
    if let Some(recording) = generation.recording.as_ref() {
        if !valid_draft_path(&recording.path) {
            bail!("running recording names an invalid private draft");
        }
        validate_capture_stream(
            recording.source.initial_region(),
            recording.scale_percent,
            recording.frames_per_second,
        )
        .context("running recording has invalid stream bounds")?;
        if recording.frames_per_second != recording.quality.frames_per_second() {
            bail!("running recording rate disagrees with its quality");
        }
        let (width, height) =
            capture_device_size(recording.source.initial_region(), recording.scale_percent);
        let width = u32::try_from(width).context("running recording width is not positive")?;
        let height = u32::try_from(height).context("running recording height is not positive")?;
        if recording.width != width || recording.height != height {
            bail!("running recording shape disagrees with its source and scale");
        }
        if recording
            .region
            .is_some_and(|region| region != recording.source.initial_region())
        {
            bail!("running recording outline disagrees with its source");
        }
        for source in [&recording.microphone, &recording.system] {
            if source
                .as_ref()
                .is_some_and(|name| name.is_empty() || name.len() > sound::MAX_CAPTURE_SOURCE_BYTES)
            {
                bail!("running recording has an invalid audio source identifier");
            }
        }
        if let Some(capture) = state
            .captures
            .iter()
            .find(|capture| capture.capture == recording.capture)
        {
            if capture.source != recording.source.identity()
                || capture.scale_percent != recording.scale_percent
                || capture.width != recording.width
                || capture.height != recording.height
                || capture.frames_per_second != recording.frames_per_second
            {
                bail!("running recording disagrees with its broker-owned stream");
            }
        }
    }
    let mut jobs = BTreeSet::new();
    let mut drafts = BTreeSet::new();
    for save in &generation.recording_save {
        if !jobs.insert(save.job)
            || !drafts.insert(save.draft.as_str())
            || generation.dependency_scan_job == Some(save.job)
            || generation
                .pending_application_crash_reports
                .iter()
                .any(|pending| pending.job == save.job)
        {
            bail!("recording saves repeat a draft or collide with a pending job");
        }
        if !valid_draft_path(&save.draft) {
            bail!("recording save state names a draft outside the private directory");
        }
        if !save.destination.as_ref().map_or_else(
            || valid_saved_recording_path(&save.saved),
            |destination| {
                destination.is_valid()
                    && destination.contains_saved_path(Path::new(&save.saved))
                    && Path::new(&save.saved)
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(valid_recording_filename)
            },
        ) {
            bail!("recording save state names an invalid destination");
        }
    }
    Ok(())
}

pub(super) fn recording_draft_directory() -> Option<PathBuf> {
    let mut directory = session_home()?.to_path_buf();
    for component in RECORDING_DRAFT_COMPONENTS {
        directory.push(component);
    }
    Some(directory)
}

pub(super) fn valid_draft_path(path: &str) -> bool {
    let path = Path::new(path);
    let Some(directory) = recording_draft_directory() else {
        return false;
    };
    let Some(name) = path.file_name().map(OsStr::as_bytes) else {
        return false;
    };
    path.parent() == Some(directory.as_path())
        && !name.is_empty()
        && name.len() <= MAX_RECORDING_FILENAME_BYTES
        && name.starts_with(b".draft-")
        && name.ends_with(RECORDING_FILE_SUFFIX.as_bytes())
}

pub(super) fn valid_saved_recording_path(path: &str) -> bool {
    let path = Path::new(path);
    let Some(directory) = session_home().map(|home| home.join(RECORDING_DIRECTORY_NAME)) else {
        return false;
    };
    path.parent() == Some(directory.as_path())
        && path
            .file_name()
            .and_then(OsStr::to_str)
            .is_some_and(valid_recording_filename)
}

/// Whether durable settings stay within the protocol's bound once encoded.
/// An explicit save asks before it replaces them, since a save is what can
/// grow them.
pub(super) fn persistent_state_fits(persistent: &PersistentState) -> bool {
    serde_json::to_vec(&encode_private(persistent)).is_ok_and(|bytes| {
        bytes.len() <= seeddesk_core::desktop_protocol::MAX_PERSISTENT_STATE_BYTES
    })
}

/// Mutates durable settings; the broker persists any settings carried in an answer immediately,
/// while unknown fields from other desktop generations survive in `PersistentState`.
/// No-op updates from per-request settling passes are skipped (matching `update_generation_state`)
/// so unchanged settings are not re-emitted.
pub(super) fn update_persistent_state(
    state: &mut DesktopState,
    update: impl FnOnce(&mut PersistentState),
) {
    let held = persistent_state(state);
    let mut persistent = PersistentState::clone(&held);
    update(&mut persistent);
    if !state.persistent_state.is_null() && persistent == *held {
        return;
    }
    write_persistent_state(state, persistent);
}

// Retire the owning portal session when the broker closes its grant.
pub(super) fn portal_input_ended(state: &mut DesktopState, input: u64) -> DesktopAction {
    let mut g = owned_generation_state(state);
    let captures = g
        .portal_sessions
        .iter()
        .filter(|s| s.remote.as_ref().and_then(|r| r.input) == Some(input))
        .flat_map(PortalSession::capture_ids)
        .collect();
    g.portal_sessions
        .retain(|s| s.remote.as_ref().and_then(|r| r.input) != Some(input));
    let action = stop_portal_captures(&mut g, captures);
    write_generation_state(state, g);
    action
}

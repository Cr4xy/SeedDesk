use super::*;

#[cfg(test)]
#[test]
fn service_relay_launcher_accepts_the_actual_per_launch_locale_declaration() {
    let manifest = generation_manifest(desktop_policy());
    seeddesk_core::desktop_protocol::validate_service_relay_launchers(&manifest).unwrap();
    assert!(!manifest.service_relay_launcher_artifacts.is_empty());
    let locales: BTreeMap<_, _> = locale_environment().collect();
    assert_eq!(
        locales.len(),
        seeddesk_core::desktop_protocol::SERVICE_RELAY_LAUNCHER_DATA_ENVIRONMENT.len()
    );
    for &(name, parameter) in
        seeddesk_core::desktop_protocol::SERVICE_RELAY_LAUNCHER_DATA_ENVIRONMENT
    {
        assert_eq!(
            locales.get(name),
            Some(&ApplicationValue::OptionalLaunchParameter {
                name: parameter.into(),
                prefix: String::new(),
                suffix: String::new(),
            })
        );
    }
    for application in manifest.applications.iter().filter(|application| {
        seeddesk_core::desktop_protocol::is_service_relay_launcher(&manifest, application)
    }) {
        for (name, value) in &locales {
            assert_eq!(
                application.environment.get(name),
                Some(value),
                "{}: {name}",
                application.id
            );
        }
    }
}

#[cfg(test)]
#[test]
fn repository_apps_receive_the_attention_subscription_capability() {
    assert_eq!(
        repository_application_environment().get(seeddesk_core::mutator_events::CAPABILITY_ENV),
        Some(&ApplicationValue::Literal {
            text: "1".to_owned()
        })
    );
}

pub(super) fn desktop_policy() -> DesktopPolicy {
    let mut policy = DesktopPolicy {
        keyboard: KeyboardPolicy {
            repeat: DESKTOP_KEY_REPEAT_POLICY,
            ..host_keyboard::keyboard()
        },
        x_window_manager_name: Some(X_WINDOW_MANAGER_NAME.to_owned()),
        ..DesktopPolicy::default()
    };
    // Default session pointer policy uses libinput's Flat profile at 0.0 speed (libinput device
    // defaults would pick adaptive). Per-device PointerSettings::acceleration in Settings overrides
    // this without affecting other devices.
    policy.pointer = PointerPolicy::Configured {
        profile: PointerAccelerationProfile::Flat,
        speed: 0.0,
    };
    policy.clipboard_conversions = vec![picture_to_text_conversion()];
    policy.clipboard_history = super::clipboard_history::default_clipboard_history_policy();
    policy.transfer_mediations = vec![seeddesk_core::desktop_protocol::TransferMediationRule {
        mime_type: crate::portal_documents::file_transfer::MIME_TYPE.into(),
        input_max_bytes: 4096,
        output_max_bytes: 4096,
    }];
    policy
}

/// Use a dedicated MIME type instead of plain text so image-capable receivers still prefer the
/// original picture.
pub(super) fn picture_to_text_conversion() -> ClipboardConversion {
    ClipboardConversion {
        source_mime_types: PICTURE_CLIPBOARD_MIME_TYPES
            .iter()
            .map(|mime_type| (*mime_type).to_owned())
            .collect(),
        target_mime_types: vec![PICTURE_TEXT_MIME_TYPE.to_owned()],
        application_id: TEXT_FROM_PICTURE_APPLICATION_ID.to_owned(),
        // The program is told nothing about the picture: what it is handed is
        // the bytes, and it reads its own format out of them.
        parameters: BTreeMap::new(),
        timeout_millis: TEXT_FROM_PICTURE_TIMEOUT_MILLIS,
        max_output_bytes: TEXT_FROM_PICTURE_MAX_BYTES,
    }
}

fn app_literal(text: &str) -> ApplicationValue {
    ApplicationValue::Literal {
        text: text.to_owned(),
    }
}

fn app_param(name: &str) -> ApplicationValue {
    ApplicationValue::LaunchParameter {
        name: name.to_owned(),
        prefix: String::new(),
        suffix: String::new(),
    }
}

fn app_optional_param(name: &str, prefix: &str) -> ApplicationValue {
    ApplicationValue::OptionalLaunchParameter {
        name: name.to_owned(),
        prefix: prefix.to_owned(),
        suffix: String::new(),
    }
}

fn session_bus_holder_application(
    id: &str,
    arguments: Vec<ApplicationValue>,
    display_server: ApplicationDisplayServer,
    background: Option<Vec<ApplicationValue>>,
) -> ApplicationSpec {
    ApplicationSpec {
        launcher: None,
        id: id.to_owned(),
        source: ApplicationSource::Bundled {
            artifact: SESSION_BUS_HOLDER_ARTIFACT.to_owned(),
        },
        arguments,
        working_directory: ApplicationWorkingDirectory::SessionHome,
        environment: program_environment([]),
        display_server,
        background,
    }
}

fn session_bus_service_application(id: &str, argument: &str) -> ApplicationSpec {
    session_bus_holder_application(
        id,
        vec![app_literal(argument)],
        ApplicationDisplayServer::Wayland,
        Some(vec![app_literal(argument)]),
    )
}

fn session_bus_payload_application(id: &str, argument: &str, parameter: &str) -> ApplicationSpec {
    session_bus_holder_application(
        id,
        session_bus_arguments(None)
            .into_iter()
            .chain([
                app_literal(PROCESS_SELF_EXECUTABLE),
                app_literal(argument),
                app_param(parameter),
            ])
            .chain(crate::dbus_activation_payload::launch_arguments())
            .collect(),
        ApplicationDisplayServer::XWayland,
        None,
    )
}

pub(super) fn recording_helper_application(
    id: &str,
    operation: &str,
    parameters: &[&str],
) -> ApplicationSpec {
    ApplicationSpec {
        launcher: None,
        id: id.to_owned(),
        source: ApplicationSource::Bundled {
            artifact: RECORDER_ARTIFACT.to_owned(),
        },
        arguments: std::iter::once(app_literal(operation))
            .chain(parameters.iter().map(|name| app_param(name)))
            .collect(),
        working_directory: ApplicationWorkingDirectory::SessionHome,
        environment: program_environment([]),
        // Recorder and media jobs draw no surface. Wayland remains in their
        // environment only because every registered application receives the
        // same bounded launch surroundings; no X server is created.
        display_server: ApplicationDisplayServer::Wayland,
        background: None,
    }
}

/// Helper that creates and names Print picture files in Pictures; draws nothing and needs no bus,
/// running as a session-bus holder mode so the broker tracks it under the requesting launch.
pub(super) fn picture_saver_application() -> ApplicationSpec {
    session_bus_holder_application(
        PICTURE_SAVER_APPLICATION_ID,
        vec![
            app_literal(PICTURE_SAVER_ARGUMENT),
            app_param(PICTURE_NAME_PARAMETER),
        ],
        ApplicationDisplayServer::Wayland,
        None,
    )
}

pub(super) fn generation_manifest(policy: DesktopPolicy) -> GenerationManifest {
    // A failed layout check leaves controller launches unavailable. It must
    // never supply a controller from another session layout or abort the shell.
    let controller = seeddesk_core::locations::RuntimeLocations::from_session()
        .map(|layout| {
            layout
                .resolve(TRUSTED_CONTROLLER_PATH)
                .to_string_lossy()
                .into_owned()
        })
        .unwrap_or_else(|error| {
            eprintln!("SeedDesk controller is unavailable: {error:#}");
            String::new()
        });
    generation_manifest_with_controller(policy, controller)
}

pub(super) fn generation_manifest_with_controller(
    policy: DesktopPolicy,
    controller: String,
) -> GenerationManifest {
    GenerationManifest {
        contract_key: seeddesk_desktop_contract::current(),
        repository_application_launcher: Some(repository_application_launcher()),
        service_relay_launcher_artifacts: vec![SESSION_BUS_HOLDER_ARTIFACT.to_owned()],
        api_version: DESKTOP_API_VERSION,
        recovery_arguments: Some(vec![APPEARANCE_RECOVERY_ARGUMENT.to_owned()]),
        state_schema: DESKTOP_STATE_SCHEMA,
        build_id: build_id().to_owned(),
        policy,
        input_interest: InputInterest {
            pointer_motion: true,
            pointer_buttons: true,
            pointer_axis: true,
            wall_clock: true,
            frame_statistics: true,
        },
        repository_application_environment: repository_application_environment(),
        applications: vec![
            autostart_application(),
            input_method_application(),
            screen_reader_application(),
            session_bus_service_application(
                seeddesk_core::network_locations_protocol::SERVICE_APPLICATION,
                seeddesk_core::network_locations_protocol::SERVICE_ARGUMENT,
            ),
            // One owner holds USB backends and their read-only projection for
            // the session, independently of any Explorer window or generation.
            session_bus_service_application(
                seeddesk_core::gvfs_protocol::SERVICE_APPLICATION,
                seeddesk_core::gvfs_protocol::SERVICE_ARGUMENT,
            ),
            // Removable media discovery, mounting, and removal stay in one session-wide broker-held
            // background service rather than per-window, so disks arriving while Explorer is closed
            // are seen and desktop reloads do not look like insertions.
            session_bus_service_application(
                seeddesk_core::removable_devices_protocol::SERVICE_APPLICATION,
                seeddesk_core::removable_devices_protocol::SERVICE_ARGUMENT,
            ),
            recording_helper_application(
                RECORDER_APPLICATION_ID,
                "record",
                &[
                    RECORDER_FRAME_WIDTH_PARAMETER,
                    RECORDER_FRAME_HEIGHT_PARAMETER,
                    RECORDER_FRAME_RATE_PARAMETER,
                    RECORDER_QUALITY_PARAMETER,
                    RECORDER_MICROPHONE_PARAMETER,
                    RECORDER_SYSTEM_PARAMETER,
                    RECORDER_OUTPUT_PARAMETER,
                    RECORDER_CONSENT_STARTED_PARAMETER,
                ],
            ),
            recording_helper_application(
                SAVER_APPLICATION_ID,
                "save",
                &[
                    MEDIA_INPUT_PARAMETER,
                    MEDIA_DESTINATION_PARAMETER,
                    MEDIA_FILENAME_PARAMETER,
                ],
            ),
            picture_saver_application(),
            ApplicationSpec {
                launcher: None,
                id: MUTATOR_APPLICATION_ID.to_owned(),
                source: ApplicationSource::Bundled {
                    artifact: MUTATOR_APPLICATION_ID.to_owned(),
                },
                // Crash/recovery argument slots are omitted by ordinary window launches and filled
                // only when the broker starts a bounded non-windowed helper to prepare a dormant
                // Mutator chat.
                arguments: vec![
                    app_optional_param(
                        MUTATOR_APPLICATION_CRASH_PARAMETER,
                        MUTATOR_APPLICATION_CRASH_ARGUMENT_PREFIX,
                    ),
                    app_optional_param(
                        MUTATOR_APPEARANCE_CRASH_PARAMETER,
                        seeddesk_ui::appearance::investigation::ARGUMENT_PREFIX,
                    ),
                    app_optional_param(
                        DEPENDENCY_UPDATES_PARAMETER,
                        DEPENDENCY_UPDATES_ARGUMENT_PREFIX,
                    ),
                    app_optional_param(
                        RUST_TOOLCHAIN_UPGRADE_PARAMETER,
                        RUST_TOOLCHAIN_UPGRADE_ARGUMENT_PREFIX,
                    ),
                ],
                working_directory: ApplicationWorkingDirectory::ProjectRoot,
                environment: program_environment([
                    (
                        "PATH".to_owned(),
                        ApplicationValue::SessionHome {
                            prefix: String::new(),
                            suffix: MUTATOR_PATH_ENV_SUFFIX.to_owned(),
                        },
                    ),
                    (
                        "SEEDDESK_PROJECT_ROOT".to_owned(),
                        ApplicationValue::ProjectRoot {
                            prefix: String::new(),
                            suffix: String::new(),
                        },
                    ),
                    (
                        "SEEDDESK_FONT_PATH".to_owned(),
                        ApplicationValue::Literal {
                            text: MUTATOR_FONT_PATH.to_string_lossy().into_owned(),
                        },
                    ),
                    (
                        TRUSTED_CONTROLLER_ENV.to_owned(),
                        ApplicationValue::Literal {
                            text: controller.clone(),
                        },
                    ),
                ]),
                display_server: ApplicationDisplayServer::Wayland,
                background: None,
            },
            // Resolves files through the host MIME table (never a duplicate desktop table): invokes
            // D-Bus Open directly for D-Bus-activatable handlers to preserve the launch token in
            // platform data, and delegates others to xdg-open.
            session_bus_holder_application(
                FILE_OPENER_APPLICATION_ID,
                session_bus_arguments(None)
                    .into_iter()
                    .chain([
                        app_literal(PROCESS_SELF_EXECUTABLE),
                        app_literal(OPEN_RESOURCE_ARGUMENT),
                        app_param(OPEN_PATH_PARAMETER),
                    ])
                    .collect(),
                ApplicationDisplayServer::XWayland,
                None,
            ),
            // Generic launcher for installed Start-menu programs: assigns an isolated session bus
            // (D-Bus-activatable entries search existing private buses first for single-instance)
            // and its own X server for X11 apps; records program exit status instead of reporting
            // it as a SeedDesk crash.
            session_bus_holder_application(
                DESKTOP_ENTRY_APPLICATION_ID,
                installed_program_holder_arguments()
                    .into_iter()
                    .chain([
                        app_literal(SHELL_PATH),
                        app_literal("-c"),
                        app_param(DESKTOP_ENTRY_COMMAND_PARAMETER),
                    ])
                    .collect(),
                ApplicationDisplayServer::XWayland,
                None,
            ),
            // D-Bus-activatable entries start an isolated bus and invoke the standard application
            // interface (or ActivateAction via the optional second slot) through an internal mode
            // of the holder's own bundled executable.
            session_bus_holder_application(
                DESKTOP_ENTRY_DBUS_APPLICATION_ID,
                session_bus_arguments(None)
                    .into_iter()
                    .chain([
                        app_literal(PROCESS_SELF_EXECUTABLE),
                        app_literal(DBUS_ACTIVATE_ARGUMENT),
                        app_param(DESKTOP_ENTRY_DBUS_NAME_PARAMETER),
                        app_optional_param(DESKTOP_ENTRY_DBUS_ACTION_PARAMETER, ""),
                        // A file chosen for the program travels as the URI
                        // the standard `Open` call takes, told apart from
                        // an action by its prefix.
                        app_optional_param(
                            DESKTOP_ENTRY_DBUS_OPEN_PARAMETER,
                            DESKTOP_ENTRY_DBUS_OPEN_PREFIX,
                        ),
                    ])
                    .collect(),
                ApplicationDisplayServer::XWayland,
                None,
            ),
            // A user-triggered application call can carry an arbitrary bounded
            // typed target. This route always starts a fresh private bus; the
            // generation separately approves the current installed service.
            session_bus_payload_application(
                DESKTOP_ENTRY_DBUS_PAYLOAD_APPLICATION_ID,
                DBUS_ACTIVATE_PAYLOAD_ARGUMENT,
                DESKTOP_ENTRY_DBUS_NAME_PARAMETER,
            ),
            // 7 locale params + 8 chunks + this identity slot stay within the 16-parameter limit.
            session_bus_payload_application(
                DESKTOP_ENTRY_DBUS_OPEN_APPLICATION_ID,
                crate::application_open::ARGUMENT,
                crate::application_open::PARAMETER,
            ),
            // Literal native argv shares the bounded payload slots. The holder
            // pins and executes the declared protected image without a shell.
            session_bus_payload_application(
                DESKTOP_ENTRY_NATIVE_PAYLOAD_APPLICATION_ID,
                crate::native_application_payload::ARGUMENT,
                NATIVE_IDENTITY_PARAMETER,
            ),
            // User-owned singleton started on demand by Mutator over a private runtime socket;
            // declaring it in the generation bundle gives every preview the same build-identified
            // manager without teaching the broker the Mutator workflow.
            ApplicationSpec {
                launcher: None,
                id: MERGE_MANAGER_APPLICATION_ID.to_owned(),
                source: ApplicationSource::Bundled {
                    artifact: MERGE_MANAGER_APPLICATION_ID.to_owned(),
                },
                arguments: Vec::new(),
                working_directory: ApplicationWorkingDirectory::ProjectRoot,
                environment: program_environment([(
                    TRUSTED_CONTROLLER_ENV.to_owned(),
                    ApplicationValue::Literal {
                        text: controller.clone(),
                    },
                )]),
                display_server: ApplicationDisplayServer::Wayland,
                background: None,
            },
        ],
    }
}

/// Do not set GTK_THEME here; it suppresses libadwaita's stylesheet (GTK reads the Settings
/// portal/XSETTINGS).
pub(super) fn program_environment(
    program: impl IntoIterator<Item = (String, ApplicationValue)>,
) -> BTreeMap<String, ApplicationValue> {
    appearance::ENVIRONMENT
        .iter()
        .map(|(name, value)| {
            (
                (*name).to_owned(),
                ApplicationValue::Literal {
                    text: (*value).to_owned(),
                },
            )
        })
        // Prevent GVfs from spawning USB monitors on every app's private bus; the shared GVfs
        // helper clears this before loading the module.
        .chain(std::iter::once((
            "GVFS_REMOTE_VOLUME_MONITOR_IGNORE".to_owned(),
            ApplicationValue::Literal {
                text: "1".to_owned(),
            },
        )))
        // Use the same standard export roots as the generation's catalog.
        // The broker expands the declared session home; neither this clean
        // worker nor a launch imports another desktop's XDG environment.
        .chain(std::iter::once((
            "XDG_DATA_DIRS".to_owned(),
            ApplicationValue::SessionHome {
                prefix: String::new(),
                suffix: program::data_directory_suffix(),
            },
        )))
        // The search path the catalog resolved each entry's program along, so
        // a program found for Start, such as a snap in /snap/bin, is also
        // found by what a launched terminal or opener runs.
        .chain(std::iter::once((
            "PATH".to_owned(),
            ApplicationValue::SessionHome {
                prefix: String::new(),
                suffix: program::program_search_path_suffix(),
            },
        )))
        .chain(locale_environment())
        .chain(ssh_agent_environment())
        .chain(cooperation::environment())
        .chain(
            ["XDG_CONFIG_HOME", "XDG_CONFIG_DIRS"]
                .into_iter()
                .filter_map(|name| {
                    std::env::var(name)
                        .ok()
                        .map(|text| (name.to_owned(), ApplicationValue::Literal { text }))
                }),
        )
        .chain(program)
        .collect()
}

/// Broker-owned catalog spec for this generation: callers validate launch parameters against it and
/// the broker repeats the same composition for the active registry, avoiding per-app recipes for
/// the desktop environment.
pub(super) fn repository_program_spec(application: &RepositoryApplication) -> ApplicationSpec {
    seeddesk_core::desktop_protocol::repository_application_spec_with_launcher(
        application,
        &repository_application_environment(),
        Some(&repository_application_launcher()),
    )
}

/// The holder options for a program installed on this machine rather than
/// built by SeedDesk: the launch's own holder options, marked so the holder
/// treats an exit status the program chose as the program's decision.
fn installed_program_holder_arguments() -> Vec<ApplicationValue> {
    let mut arguments = cooperation::launch_arguments(None);
    arguments.insert(
        arguments.len() - 1,
        ApplicationValue::Literal {
            text: crate::session_bus_contract::INSTALLED_PROGRAM_ARGUMENT.to_owned(),
        },
    );
    arguments
}

#[cfg(test)]
#[test]
fn only_installed_programs_have_their_own_exit_status_recorded_instead_of_reported() {
    let manifest = generation_manifest_with_controller(desktop_policy(), String::new());
    let marked = |arguments: &[ApplicationValue]| {
        let separator = arguments
            .iter()
            .position(
                |argument| matches!(argument, ApplicationValue::Literal { text } if text == "--"),
            )
            .expect("every holder launch separates its options from its program");
        arguments[..separator].iter().any(|argument| {
            matches!(
                argument,
                ApplicationValue::Literal { text }
                    if text == crate::session_bus_contract::INSTALLED_PROGRAM_ARGUMENT
            )
        })
    };
    let installed = manifest
        .applications
        .iter()
        .find(|application| application.id == DESKTOP_ENTRY_APPLICATION_ID)
        .expect("installed programs have a launcher");
    assert!(
        marked(&installed.arguments),
        "an installed program's own exit status would be reported as a SeedDesk crash"
    );
    // SeedDesk's own helpers and every repository app keep reporting theirs.
    for application in manifest
        .applications
        .iter()
        .filter(|application| application.id != DESKTOP_ENTRY_APPLICATION_ID)
        .filter(|application| {
            application.arguments.iter().any(
                |argument| matches!(argument, ApplicationValue::Literal { text } if text == "--"),
            )
        })
    {
        assert!(
            !marked(&application.arguments),
            "{} is SeedDesk's own",
            application.id
        );
    }
    let repository = manifest
        .repository_application_launcher
        .expect("repository apps start through the holder");
    assert!(!repository
        .arguments
        .iter()
        .any(|argument| argument == crate::session_bus_contract::INSTALLED_PROGRAM_ARGUMENT));
}

/// The accepted holder starts before repository application code. Its prefix
/// is generation-owned literal data; the broker appends the retained target
/// executable and the target's own arguments without interpreting either.
pub(super) fn repository_application_launcher(
) -> seeddesk_core::desktop_protocol::ApplicationLauncher {
    seeddesk_core::desktop_protocol::ApplicationLauncher {
        source: ApplicationSource::Bundled {
            artifact: SESSION_BUS_HOLDER_ARTIFACT.to_owned(),
        },
        arguments: session_bus_literal_arguments(None),
    }
}

#[cfg(test)]
#[test]
fn repository_launcher_keeps_target_identity_and_literal_holder_prefix() {
    let mut application = super::tests::catalog_app("launcher-fixture", 800, 600);
    application.open_path = true;
    application.command_argv = true;
    application.background = true;
    let mut spec = repository_program_spec(&application);
    let launcher = spec
        .launcher
        .take()
        .expect("repository apps use the accepted holder");
    assert_eq!(
        spec.source,
        ApplicationSource::Bundled {
            artifact: application.artifact.clone()
        }
    );
    assert_eq!(
        spec,
        seeddesk_core::desktop_protocol::repository_application_spec_with_launcher(
            &application,
            &repository_application_environment(),
            None,
        )
    );
    let manifest = generation_manifest_with_controller(desktop_policy(), String::new());
    assert_eq!(
        manifest.repository_application_launcher,
        Some(launcher.clone())
    );
    assert_eq!(
        launcher.source,
        ApplicationSource::Bundled {
            artifact: SESSION_BUS_HOLDER_ARTIFACT.to_owned()
        }
    );
    assert_eq!(launcher.arguments, session_bus_literal_arguments(None));
    assert_eq!(launcher.arguments.last().map(String::as_str), Some("--"));
    assert_eq!(
        manifest.service_relay_launcher_artifacts,
        [SESSION_BUS_HOLDER_ARTIFACT.to_owned()]
    );
    assert!(manifest
        .applications
        .iter()
        .filter(|app| app.source == launcher.source)
        .all(|app| app.launcher.is_none()));
}

/// Launch env for every repository app: ordinary program env plus an optional generic
/// request-ticket slot (absent on Start-menu launches; visible only to the target launch) so new
/// request types need no new env vars or catalog edits.
pub(super) fn repository_application_environment() -> BTreeMap<String, ApplicationValue> {
    program_environment([
        (
            DESKTOP_REQUEST_ENV.to_owned(),
            app_optional_param(DESKTOP_REQUEST_PARAMETER, ""),
        ),
        (
            LAUNCH_PURPOSE_ENV.to_owned(),
            app_optional_param(LAUNCH_PURPOSE_PARAMETER, ""),
        ),
        (
            seeddesk_core::mutator_events::CAPABILITY_ENV.to_owned(),
            app_literal("1"),
        ),
    ])
}

/// Initial appearance for migrated state (shell background plus pointer cursor sampled at current
/// display scale and speed-derived size); refresh_scene updates it on cursor, output scale, or size
/// changes.
pub(super) fn desktop_appearance(
    state: &DesktopState,
) -> seeddesk_core::desktop_protocol::DesktopAppearance {
    let gpu_scene = seeddesk_core::desktop_protocol::GpuScene {
        retained_scene: state.appearance.gpu_scene.retained_scene.clone(),
        capture_retained_scene: state.appearance.gpu_scene.capture_retained_scene.clone(),
        theme_hint: state.appearance.gpu_scene.theme_hint.clone(),
        ..seeddesk_core::desktop_protocol::GpuScene::default()
    };
    seeddesk_core::desktop_protocol::DesktopAppearance {
        gpu_scene,
        held_desktop_frame: state.appearance.held_desktop_frame,
        unmagnified: state.appearance.unmagnified.clone(),
        output_colors: color_output_declarations(state),
        x_settings: desktop_x_settings(state),
        x_resources: appearance_x_resources(),
        cursor: cursor_spans(
            OutputGrid::under(state, state.pointer),
            cursor_growth(state),
            state.pointer_cursor,
        ),
        cursor_presentation: if state.pointer_cursor == PointerCursor::ClientSurface {
            CursorPresentation::ClientSurface
        } else {
            CursorPresentation::Generation
        },
        ..seeddesk_core::desktop_protocol::DesktopAppearance::default()
    }
}

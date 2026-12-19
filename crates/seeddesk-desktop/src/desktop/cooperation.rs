//! This generation's exact native command routes and runtime rendezvous.
use super::*;
use seeddesk_core::application_cooperation::{
    CallbackMethod, CooperationRegistry, FdPolicy, NativeInterface, NativeMethod, NativeRoute,
    NativeSignal, ReturnedObject, ReverseCallback, RuntimeEndpoint, COOPERATION_REGISTRY_VERSION,
    DISABLED_ENVIRONMENT, REGISTRY_ENVIRONMENT,
};
use std::io::Write;

pub(super) const DISABLED_PARAMETER: &str = "cooperation";
const DISABLED_ENVIRONMENT_PARAMETER: &str = "cooperation_disabled";

/// Identical declarations keep the same launch data across worker recovery.
/// A changed declaration gets its own immutable file, leaving every running
/// holder's original declaration intact.
pub(super) fn registry_path(root: &Path) -> PathBuf {
    static NAME: OnceLock<String> = OnceLock::new();
    root.join(NAME.get_or_init(|| {
        let identity = registry()
            .content_identity()
            .expect("the generation declares valid cooperation data");
        format!("cooperation-{identity}.json")
    }))
}

pub(super) fn publish(root: &Path) -> Result<()> {
    publish_at(&registry_path(root), &registry())
}

fn publish_at(path: &Path, registry: &CooperationRegistry) -> Result<()> {
    registry.validate()?;
    anyhow::ensure!(
        path.is_absolute(),
        "cooperation declaration path must be absolute"
    );
    let bytes = serde_json::to_vec(registry)?;
    let parent = path
        .parent()
        .context("cooperation declaration needs a directory")?;
    fs::create_dir_all(parent)?;
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    staged.write_all(&bytes)?;
    staged
        .as_file()
        .set_permissions(fs::Permissions::from_mode(0o400))?;
    match staged.persist_noclobber(path) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
            anyhow::ensure!(
                fs::symlink_metadata(path)?.is_file() && fs::read(path)? == bytes,
                "cooperation declaration already names different data"
            );
            Ok(())
        }
        Err(error) => Err(error.error).context("publish the cooperation declaration"),
    }
}

pub(super) fn environment() -> Vec<(String, ApplicationValue)> {
    let mut values = vec![(
        DISABLED_ENVIRONMENT.to_owned(),
        ApplicationValue::OptionalLaunchParameter {
            name: DISABLED_ENVIRONMENT_PARAMETER.to_owned(),
            prefix: String::new(),
            suffix: String::new(),
        },
    )];
    // Hello must describe the same immutable data that bound initialization
    // prepares, independently of readiness or the mutable catalog pointer.
    // SAFETY: getuid reads only this process's account identity.
    let root = session_runtime_root(unsafe { libc::getuid() });
    values.push((
        REGISTRY_ENVIRONMENT.to_owned(),
        ApplicationValue::Literal {
            text: registry_path(&root).to_string_lossy().into_owned(),
        },
    ));
    values
}

/// The optional flag is a holder argument, before its separator. Program argv
/// remains opaque; no profile or nonunique option is inferred or rewritten.
pub(super) fn launch_arguments(successful_exit: Option<i32>) -> Vec<ApplicationValue> {
    let mut arguments = session_bus_arguments(successful_exit);
    arguments.insert(
        arguments.len() - 1,
        ApplicationValue::OptionalLaunchParameter {
            name: DISABLED_PARAMETER.to_owned(),
            prefix: String::new(),
            suffix: String::new(),
        },
    );
    arguments
}

pub(super) fn disable(parameters: &mut BTreeMap<String, Vec<u8>>) {
    disable_environment(parameters);
    parameters.insert(
        DISABLED_PARAMETER.to_owned(),
        crate::session_bus_contract::COOPERATION_DISABLED_ARGUMENT
            .as_bytes()
            .to_vec(),
    );
}

fn disable_environment(parameters: &mut BTreeMap<String, Vec<u8>>) {
    parameters.insert(DISABLED_ENVIRONMENT_PARAMETER.to_owned(), b"1".to_vec());
}

/// Carry Separate through either an installed terminal's holder or a
/// repository terminal's inherited environment. Recheck the composed spec,
/// including the new optional values, before returning the launch.
pub(super) fn disable_launch(mut action: DesktopAction) -> DesktopAction {
    if let DesktopAction::LaunchApplication {
        application_id,
        parameters,
        ..
    } = &mut action
    {
        let spec = application_spec(application_id).or_else(|| {
            catalog_applications()
                .iter()
                .find(|app| app.id == *application_id)
                .map(repository_program_spec)
        });
        let Some(spec) = spec else {
            return DesktopAction::None;
        };
        disable_environment(parameters);
        if spec.arguments.iter().any(|arg| matches!(arg, ApplicationValue::OptionalLaunchParameter { name, .. } if name == DISABLED_PARAMETER)) {
            disable(parameters);
        }
        if validate_launch_parameters(&spec, parameters).is_err() {
            return DesktopAction::None;
        }
    }
    action
}

fn method(member: &str, input: &str, output: &str) -> NativeMethod {
    NativeMethod {
        member: member.to_owned(),
        input_signature: input.to_owned(),
        output_signature: output.to_owned(),
        fd_policy: FdPolicy::None,
        reverse_callback: None,
        returned_object: None,
    }
}

fn interfaces() -> Vec<NativeInterface> {
    // Protocol evidence: GLib 2.84.4 gio/gapplicationimpl-dbus.c, interface
    // declarations and g_application_impl_command_line (optional stdin and
    // exact Print/PrintError callback); gio/gactiongroupexporter.c's Actions
    // declaration. These are method contracts, not a grant of Properties,
    // arbitrary objects, signals or other services.
    // https://github.com/GNOME/glib/blob/2.84.4/gio/gapplicationimpl-dbus.c
    // https://github.com/GNOME/glib/blob/2.84.4/gio/gactiongroupexporter.c
    let mut command_line = method("CommandLine", "oaaya{sv}", "i");
    command_line.fd_policy = FdPolicy::Stdin;
    command_line.reverse_callback = Some(ReverseCallback {
        argument_index: 0,
        object_path: "/org/gtk/Application/CommandLine".to_owned(),
        interface: "org.gtk.private.CommandLine".to_owned(),
        methods: ["Print", "PrintError"]
            .into_iter()
            .map(|member| CallbackMethod {
                member: member.to_owned(),
                input_signature: "s".to_owned(),
                output_signature: String::new(),
            })
            .collect(),
    });
    vec![
        NativeInterface {
            name: "org.freedesktop.Application".to_owned(),
            methods: vec![
                method("Activate", "a{sv}", ""),
                method("Open", "asa{sv}", ""),
                method("ActivateAction", "sava{sv}", ""),
            ],
        },
        NativeInterface {
            name: "org.gtk.Application".to_owned(),
            methods: vec![
                method("Activate", "a{sv}", ""),
                method("Open", "assa{sv}", ""),
                command_line,
            ],
        },
        NativeInterface {
            name: "org.gtk.Actions".to_owned(),
            methods: vec![
                method("List", "", "as"),
                method("Describe", "s", "(bgav)"),
                method("DescribeAll", "", "a{s(bgav)}"),
                method("Activate", "sava{sv}", ""),
                method("SetState", "sva{sv}", ""),
            ],
        },
    ]
}

/// Fcitx5 5.1.7 `InputMethod1`/`InputContext1` contract (`QT_IM_MODULE=fcitx`); excludes
/// controller and IBus imitation.
///
/// Protocol evidence: Fcitx5 5.1.7 `src/frontend/dbusfrontend/dbusfrontend.cpp`
/// (`InputMethod1`, `InputContext1`), and introspection of a running 5.1.7.
/// https://github.com/fcitx/fcitx5/blob/5.1.7/src/frontend/dbusfrontend/dbusfrontend.cpp
pub(super) fn input_method_route() -> NativeRoute {
    const CONTEXT: &str = "org.fcitx.Fcitx.InputContext1";
    let mut create = method("CreateInputContext", "a(ss)", "oay");
    create.returned_object = Some(ReturnedObject {
        argument_index: 0,
        path_prefix: "/org/freedesktop/portal/inputcontext".to_owned(),
        interfaces: vec![NativeInterface {
            name: CONTEXT.to_owned(),
            methods: vec![
                method("DestroyIC", "", ""),
                method("FocusIn", "", ""),
                method("FocusOut", "", ""),
                method("Reset", "", ""),
                method("SetCapability", "t", ""),
                method("SetSupportedCapability", "t", ""),
                method("SetCursorRect", "iiii", ""),
                method("SetCursorRectV2", "iiiid", ""),
                method("SetSurroundingText", "suu", ""),
                method("SetSurroundingTextPosition", "uu", ""),
                method("ProcessKeyEvent", "uuubu", "b"),
                method("ProcessKeyEventBatch", "uuubu", "a(uv)b"),
                method("SelectCandidate", "i", ""),
                method("NextPage", "", ""),
                method("PrevPage", "", ""),
                method("InvokeAction", "ui", ""),
                method("ShowVirtualKeyboard", "", ""),
                method("HideVirtualKeyboard", "", ""),
                method("IsVirtualKeyboardVisible", "", "b"),
            ],
        }],
        signals: [
            ("CommitString", "s"),
            ("CurrentIM", "sss"),
            ("DeleteSurroundingText", "iu"),
            ("ForwardKey", "uub"),
            ("NotifyFocusOut", ""),
            ("UpdateClientSideUI", "a(si)ia(si)a(si)a(ss)iibb"),
            ("UpdateFormattedPreedit", "a(si)i"),
            ("VirtualKeyboardVisibilityChanged", "b"),
        ]
        .into_iter()
        .map(|(member, signature)| NativeSignal {
            interface: CONTEXT.to_owned(),
            member: member.to_owned(),
            signature: signature.to_owned(),
        })
        .collect(),
        destructor: Some("DestroyIC".to_owned()),
    });
    NativeRoute {
        service: "org.fcitx.Fcitx5".to_owned(),
        object_path: "/org/freedesktop/portal/inputmethod".to_owned(),
        profile_key: "org.fcitx.Fcitx5".to_owned(),
        interfaces: vec![NativeInterface {
            name: "org.fcitx.Fcitx.InputMethod1".to_owned(),
            methods: vec![create, method("Version", "", "u")],
        }],
        provider: Some(INPUT_METHOD_APPLICATION_ID.to_owned()),
    }
}

fn registry() -> CooperationRegistry {
    CooperationRegistry {
        version: COOPERATION_REGISTRY_VERSION,
        // Mousepad 0.6.5 mousepad-private.h MOUSEPAD_ID and main.c; Drawing
        // 1.0.2 src/main.py APP_ID and HANDLES_COMMAND_LINE. GLib derives the
        // object path by replacing dots with slashes. Exact base identities
        // exclude profile-specific names and G_APPLICATION_NON_UNIQUE.
        // https://github.com/xfce-mirror/mousepad/tree/mousepad-0.6.5/mousepad
        // https://github.com/maoschanz/drawing/blob/1.0.2/src/main.py
        native_routes: [
            ("org.xfce.mousepad", "/org/xfce/mousepad"),
            (
                "com.github.maoschanz.drawing",
                "/com/github/maoschanz/drawing",
            ),
        ]
        .into_iter()
        .map(|(service, object_path)| NativeRoute {
            service: service.to_owned(),
            object_path: object_path.to_owned(),
            profile_key: service.to_owned(),
            interfaces: interfaces(),
            provider: None,
        })
        .chain([input_method_route()])
        .collect(),
        runtime_endpoints: vec![
            RuntimeEndpoint {
                relative_directory: "app/org.keepassxc.KeePassXC".to_owned(),
                socket_names: vec!["org.keepassxc.KeePassXC.BrowserServer".to_owned()],
            },
            // Notepad's per-owner directories and Mutator's short-lived
            // comparison deliveries share sockets, never document files.
            RuntimeEndpoint {
                relative_directory: "app/seeddesk-notepad".to_owned(),
                socket_names: vec!["owner.sock".to_owned(), "item.sock".to_owned()],
            },
            // A SeedTerm carrying a tab out of a window offers it on a
            // one-use socket here, so that a window of any other SeedTerm it
            // is dropped on can fetch it (`apps/seedterm/src/tab_handoff.rs`).
            RuntimeEndpoint {
                relative_directory: "app/seedterm".to_owned(),
                socket_names: vec!["tab.sock".to_owned()],
            },
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_limits_native_routes_to_exact_base_identities_and_contracts() {
        let registry = registry();
        registry.validate().unwrap();
        assert_eq!(
            registry
                .native_routes
                .iter()
                .map(|r| (
                    r.service.as_str(),
                    r.object_path.as_str(),
                    r.profile_key.as_str()
                ))
                .collect::<Vec<_>>(),
            vec![
                (
                    "org.xfce.mousepad",
                    "/org/xfce/mousepad",
                    "org.xfce.mousepad"
                ),
                (
                    "com.github.maoschanz.drawing",
                    "/com/github/maoschanz/drawing",
                    "com.github.maoschanz.drawing"
                ),
                (
                    "org.fcitx.Fcitx5",
                    "/org/freedesktop/portal/inputmethod",
                    "org.fcitx.Fcitx5"
                ),
            ]
        );
        for route in registry
            .native_routes
            .into_iter()
            .filter(|route| route.provider.is_none())
        {
            assert_eq!(
                route
                    .interfaces
                    .iter()
                    .flat_map(|i| i.methods.iter().map(move |m| (
                        i.name.as_str(),
                        m.member.as_str(),
                        m.input_signature.as_str(),
                        m.output_signature.as_str()
                    )))
                    .collect::<Vec<_>>(),
                vec![
                    ("org.freedesktop.Application", "Activate", "a{sv}", ""),
                    ("org.freedesktop.Application", "Open", "asa{sv}", ""),
                    (
                        "org.freedesktop.Application",
                        "ActivateAction",
                        "sava{sv}",
                        ""
                    ),
                    ("org.gtk.Application", "Activate", "a{sv}", ""),
                    ("org.gtk.Application", "Open", "assa{sv}", ""),
                    ("org.gtk.Application", "CommandLine", "oaaya{sv}", "i"),
                    ("org.gtk.Actions", "List", "", "as"),
                    ("org.gtk.Actions", "Describe", "s", "(bgav)"),
                    ("org.gtk.Actions", "DescribeAll", "", "a{s(bgav)}"),
                    ("org.gtk.Actions", "Activate", "sava{sv}", ""),
                    ("org.gtk.Actions", "SetState", "sva{sv}", ""),
                ]
            );
            let methods = route
                .interfaces
                .iter()
                .flat_map(|i| i.methods.iter())
                .collect::<Vec<_>>();
            assert_eq!(methods.len(), 11);
            let stdin = methods
                .iter()
                .filter(|m| m.fd_policy == FdPolicy::Stdin)
                .collect::<Vec<_>>();
            assert_eq!(stdin.len(), 1);
            assert_eq!(stdin[0].member, "CommandLine");
            let callback = stdin[0].reverse_callback.as_ref().unwrap();
            assert_eq!(callback.argument_index, 0);
            assert_eq!(
                callback
                    .methods
                    .iter()
                    .map(|m| m.member.as_str())
                    .collect::<Vec<_>>(),
                ["Print", "PrintError"]
            );
            assert!(methods
                .iter()
                .all(|m| m.member == "CommandLine" || m.reverse_callback.is_none()));
        }
        assert_eq!(
            registry.runtime_endpoints,
            vec![
                RuntimeEndpoint {
                    relative_directory: "app/org.keepassxc.KeePassXC".to_owned(),
                    socket_names: vec!["org.keepassxc.KeePassXC.BrowserServer".to_owned()],
                },
                RuntimeEndpoint {
                    relative_directory: "app/seeddesk-notepad".to_owned(),
                    socket_names: vec!["owner.sock".to_owned(), "item.sock".to_owned()],
                },
                RuntimeEndpoint {
                    relative_directory: "app/seedterm".to_owned(),
                    socket_names: vec!["tab.sock".to_owned()],
                },
            ]
        );
        // A SeedTerm offer has one directory below the shared one, named for
        // the offering process and its count of offers, at their widest.
        assert!(seeddesk_core::launches::fits_socket_address(&format!(
            "app/seedterm/tab-{}-{}/tab.sock",
            u32::MAX,
            u64::MAX
        )));
        // The Notepad sockets have one bounded directory below the shared
        // directory: a hash for the owner, or tempfile's six random delivery
        // characters. Each fits below the longest launch runtime directory.
        for socket in [
            "owner-ffffffffffffffff/owner.sock",
            "notepad-review-XXXXXX/item.sock",
        ] {
            assert!(seeddesk_core::launches::fits_socket_address(&format!(
                "app/seeddesk-notepad/{socket}"
            )));
        }
    }

    /// Only the engine's own launch provides the input method, a program
    /// reaches only the contexts it created, and nothing carries the engine's
    /// controller, which could switch or quit it.
    #[test]
    fn the_input_method_route_carries_only_contexts_from_the_engine_launch() {
        let registry = registry();
        let restricted = registry
            .native_routes
            .iter()
            .filter(|route| route.provider.is_some())
            .collect::<Vec<_>>();
        assert_eq!(restricted, [&input_method_route()]);
        let route = input_method_route();
        assert_eq!(route.provider.as_deref(), Some(INPUT_METHOD_APPLICATION_ID));
        let methods = route
            .interfaces
            .iter()
            .flat_map(|interface| &interface.methods)
            .collect::<Vec<_>>();
        assert_eq!(
            methods
                .iter()
                .map(|method| method.member.as_str())
                .collect::<Vec<_>>(),
            ["CreateInputContext", "Version"]
        );
        let object = methods[0].returned_object.as_ref().unwrap();
        assert_eq!(object.argument_index, 0);
        assert_eq!(object.destructor.as_deref(), Some("DestroyIC"));
        assert!(object.admits("/org/freedesktop/portal/inputcontext/1"));
        for path in ["/controller", "/org/freedesktop/IBus", "/virtualkeyboard"] {
            assert!(!object.admits(path) && path != route.object_path);
        }
        let context = object
            .interfaces
            .iter()
            .flat_map(|interface| &interface.methods)
            .map(|method| {
                (
                    method.member.as_str(),
                    method.input_signature.as_str(),
                    method.output_signature.as_str(),
                )
            })
            .collect::<Vec<_>>();
        assert!(context.contains(&("ProcessKeyEvent", "uuubu", "b")));
        assert!(context.contains(&("SetCursorRectV2", "iiiid", "")));
        assert!(object.signals.iter().any(|signal| {
            signal.member == "UpdateClientSideUI" && signal.signature == "a(si)ia(si)a(si)a(ss)iibb"
        }));
        assert!(methods
            .iter()
            .all(|method| method.fd_policy == FdPolicy::None && method.reverse_callback.is_none()));
    }

    #[test]
    fn declarations_publish_whole_and_never_replace_an_earlier_generation() {
        let root = tempfile::tempdir().unwrap();
        let old = registry_path(root.path());
        let registry = registry();
        publish(root.path()).unwrap();
        let held = fs::File::open(&old).unwrap();
        let held_identity = held.metadata().unwrap();
        let original = fs::read(&old).unwrap();
        // A fresh worker computes this path from the declaration alone, with
        // no access to the previous process's cached name.
        let rebuilt: CooperationRegistry = serde_json::from_slice(&original).unwrap();
        assert_eq!(
            old,
            root.path().join(format!(
                "cooperation-{}.json",
                rebuilt.content_identity().unwrap()
            ))
        );
        assert_eq!(
            serde_json::from_slice::<CooperationRegistry>(&original).unwrap(),
            registry
        );
        publish(root.path()).unwrap();
        let current_identity = fs::metadata(&old).unwrap();
        assert_eq!(
            (held_identity.dev(), held_identity.ino()),
            (current_identity.dev(), current_identity.ino())
        );
        let changed = CooperationRegistry::default();
        assert!(publish_at(&old, &changed).is_err());
        assert_eq!(fs::read(&old).unwrap(), original);
        let new = root.path().join(format!(
            "cooperation-{}.json",
            changed.content_identity().unwrap()
        ));
        assert_ne!(new, old);
        publish_at(&new, &changed).unwrap();
        assert_ne!(fs::read(new).unwrap(), original);
        assert_eq!(
            fs::metadata(old).unwrap().permissions().mode() & 0o777,
            0o400
        );
        let invalid = CooperationRegistry {
            version: 0,
            ..registry
        };
        let rejected = root.path().join("invalid.json");
        assert!(publish_at(&rejected, &invalid).is_err());
        assert!(!rejected.exists());
    }

    #[test]
    fn separate_flag_is_declared_before_the_holder_separator() {
        let arguments = launch_arguments(None);
        assert!(
            matches!(&arguments[arguments.len()-2], ApplicationValue::OptionalLaunchParameter { name, prefix, suffix } if name == DISABLED_PARAMETER && prefix.is_empty() && suffix.is_empty())
        );
        assert_eq!(
            arguments.last(),
            Some(&ApplicationValue::Literal {
                text: "--".to_owned()
            })
        );
        let mut parameters = BTreeMap::new();
        disable(&mut parameters);
        assert_eq!(parameters[DISABLED_PARAMETER], b"--cooperation=disabled");
        assert_eq!(parameters[DISABLED_ENVIRONMENT_PARAMETER], b"1");
    }
}

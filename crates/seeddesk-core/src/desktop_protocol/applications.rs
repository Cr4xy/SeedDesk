use super::*;

pub const MAX_APPLICATIONS: usize = 64;
pub const MAX_APPLICATION_ARGUMENTS: usize = 64;
pub const MAX_APPLICATION_ENVIRONMENT: usize = 64;
/// Max distinct runtime-bound launch parameters an app may declare or fill (e.g. a clicked file or
/// link URL; apps need only a handful).
pub const MAX_LAUNCH_PARAMETERS: usize = 16;
pub const MAX_LAUNCH_PARAMETER_NAME_LENGTH: usize = 32;
/// Maximum bytes of one launch parameter's value. The longest value anything
/// is expected to carry is a filesystem path, and Linux stops at `PATH_MAX`.
pub const MAX_LAUNCH_PARAMETER_BYTES: usize = 4096;
/// How many launches may wait at once for the person's answer about a link on
/// the path they were opened on.
pub const MAX_OPEN_PATH_LINK_QUESTIONS: usize = 8;

/// Maximum number of kept "Always allow" entries for SeedDesk's own places.
pub const MAX_KEPT_OWN_FILES: usize = 64;

fn yes() -> bool {
    true
}

/// Why a launch waits because the target is, lies in or holds one of
/// SeedDesk's own places.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnFilesAsk {
    pub standing: crate::protected_places::Standing,
    pub write: bool,
    pub sandbox_id: String,
}

/// One kept "Always allow" place passed along on a launch so a covered opening
/// proceeds without asking and keeps launch activation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeptOpenPath {
    pub place: Vec<u8>,
    pub write: bool,
}

/// Checks a launch's list of kept "Always allow" places.
pub fn validate_kept_open_paths(paths: &[KeptOpenPath]) -> Result<()> {
    if paths.len() > MAX_KEPT_OWN_FILES {
        bail!("too many kept open paths on a launch");
    }
    for kept in paths {
        if !valid_kept_open_path_bytes(&kept.place) {
            bail!("kept open path is malformed");
        }
    }
    Ok(())
}

/// Whether `bytes` is a bounded, NUL-free absolute path without `..`.
#[must_use]
pub fn valid_kept_open_path_bytes(bytes: &[u8]) -> bool {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Component, Path};
    if bytes.is_empty() || bytes.len() > MAX_LAUNCH_PARAMETER_BYTES || bytes.contains(&0) {
        return false;
    }
    let path = Path::new(OsStr::from_bytes(bytes));
    path.is_absolute()
        && !path
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::Prefix(_)))
}

/// One launch waiting for the person: the path a sandboxed app was opened on
/// leads through a link, touches SeedDesk's own places, or both. The
/// generation shows where it leads and answers with
/// [`DesktopAction::AnswerOpenPathLink`]; nothing opens without their yes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenPathLinkQuestion {
    pub id: u64,
    pub application_id: String,
    pub requested: Vec<u8>,
    /// Where that path leads, every link followed.
    pub target: Vec<u8>,
    /// Whether an unplaced link on the way asks (defaults true for older wire
    /// fixtures without this field).
    #[serde(default = "yes")]
    pub link: bool,
    /// Present when the target is, lies in or holds one of SeedDesk's own
    /// places.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own_files: Option<OwnFilesAsk>,
}

impl OpenPathLinkQuestion {
    /// Escapes invisible, bidi, and non-UTF-8 bytes so distinct paths never render identically.
    #[must_use]
    pub fn shown_path(path: &[u8]) -> String {
        use std::fmt::Write as _;
        let mut shown = String::new();
        for chunk in path.utf8_chunks() {
            for character in chunk.valid().chars() {
                if character == '\\' {
                    shown.push_str("\\\\");
                } else if character.is_control() || super::invisible_text::is_invisible(character) {
                    let _ = write!(shown, "\\u{{{:x}}}", u32::from(character));
                } else {
                    shown.push(character);
                }
            }
            for byte in chunk.invalid() {
                let _ = write!(shown, "\\x{byte:02x}");
            }
        }
        shown
    }
}

pub fn validate_open_path_links(questions: &[OpenPathLinkQuestion]) -> Result<()> {
    if questions.len() > MAX_OPEN_PATH_LINK_QUESTIONS {
        bail!("too many launches wait for an answer about a link");
    }
    let mut ids = BTreeSet::new();
    for question in questions {
        if question.id == 0 || !ids.insert(question.id) {
            bail!("invalid open path link question identity");
        }
        if question.application_id.is_empty()
            || question.requested.len() > MAX_LAUNCH_PARAMETER_BYTES
            || question.target.is_empty()
            || question.target.len() > MAX_LAUNCH_PARAMETER_BYTES
            || (!question.link && question.own_files.is_none())
        {
            bail!("open path link question {} is malformed", question.id);
        }
        if let Some(own) = &question.own_files {
            if own.standing.is_free()
                || !crate::app_sandbox_launch::valid_application_id(&own.sandbox_id)
            {
                bail!(
                    "open path link question {} has invalid own-files details",
                    question.id
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod open_path_link_tests {
    use super::*;

    #[test]
    fn a_shown_path_writes_out_what_would_not_show() {
        assert_eq!(
            OpenPathLinkQuestion::shown_path("/home/me/Übung – 1.txt".as_bytes()),
            "/home/me/Übung – 1.txt"
        );
        assert_eq!(
            OpenPathLinkQuestion::shown_path("/a\u{202e}b\n\u{200b}c\\d".as_bytes()),
            "/a\\u{202e}b\\u{a}\\u{200b}c\\\\d"
        );
        assert_eq!(OpenPathLinkQuestion::shown_path(b"/a\xffb"), "/a\\xffb");
    }

    #[test]
    fn waiting_link_questions_are_bounded_and_distinct() {
        let question = |id| OpenPathLinkQuestion {
            id,
            application_id: "viewer".into(),
            requested: b"/a".to_vec(),
            target: b"/b".to_vec(),
            link: true,
            own_files: None,
        };
        assert!(validate_open_path_links(&[question(1), question(2)]).is_ok());
        assert!(validate_open_path_links(&[question(1), question(1)]).is_err());
        assert!(validate_open_path_links(&[question(0)]).is_err());
        let many: Vec<_> = (1..=9).map(question).collect();
        assert!(validate_open_path_links(&many).is_err());

        // An older OpenPathLinkQuestion without `link`/`own_files` reads as a
        // link question.
        let legacy: OpenPathLinkQuestion = serde_json::from_value(serde_json::json!({
            "id": 3,
            "application_id": "viewer",
            "requested": [47, 97],
            "target": [47, 98],
        }))
        .unwrap();
        assert!(legacy.link);
        assert!(legacy.own_files.is_none());
        assert!(validate_open_path_links(&[legacy]).is_ok());

        // Own-files-only question validates sandbox_id and non-free standing.
        let own_only = OpenPathLinkQuestion {
            id: 4,
            application_id: "viewer".into(),
            requested: b"/home/u/projects".to_vec(),
            target: b"/home/u/projects".to_vec(),
            link: false,
            own_files: Some(OwnFilesAsk {
                standing: crate::protected_places::Standing::HoldsStore(Default::default()),
                write: true,
                sandbox_id: "org.seeddesk.app.repo-viewer".into(),
            }),
        };
        assert!(validate_open_path_links(std::slice::from_ref(&own_only)).is_ok());

        let mut bad_sandbox = own_only.clone();
        bad_sandbox.own_files.as_mut().unwrap().sandbox_id = "bad id".into();
        assert!(validate_open_path_links(&[bad_sandbox]).is_err());

        let mut bad_standing = own_only.clone();
        bad_standing.own_files.as_mut().unwrap().standing = crate::protected_places::Standing::Free;
        assert!(validate_open_path_links(&[bad_standing]).is_err());

        let mut neither = own_only;
        neither.own_files = None;
        assert!(validate_open_path_links(&[neither]).is_err());

        // Kept open paths validation.
        assert!(validate_kept_open_paths(&[KeptOpenPath {
            place: b"/home/u/projects/SeedDesk".to_vec(),
            write: true,
        }])
        .is_ok());
        assert!(validate_kept_open_paths(&[KeptOpenPath {
            place: b"relative/path".to_vec(),
            write: false,
        }])
        .is_err());
        assert!(validate_kept_open_paths(&[KeptOpenPath {
            place: b"/home/../etc".to_vec(),
            write: false,
        }])
        .is_err());
        let too_many: Vec<_> = (0..=MAX_KEPT_OWN_FILES)
            .map(|i| KeptOpenPath {
                place: format!("/home/u/p{i}").into_bytes(),
                write: false,
            })
            .collect();
        assert!(validate_kept_open_paths(&too_many).is_err());
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationSpec {
    /// An accepted prelude started before any application code. Its literal
    /// prefix is followed by the retained application executable and arguments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launcher: Option<ApplicationLauncher>,
    pub id: String,
    pub source: ApplicationSource,
    pub arguments: Vec<ApplicationValue>,
    pub working_directory: ApplicationWorkingDirectory,
    pub environment: BTreeMap<String, ApplicationValue>,
    pub display_server: ApplicationDisplayServer,
    /// Args for the persistent background process; Some(vec![]) runs with no args, None means none.
    pub background: Option<Vec<ApplicationValue>>,
}

/// A generation-declared process wrapper, never selected by launch parameters.
/// Bundled wrappers refer to a primary bundled registry image in the same
/// generation, retaining its existing artifact verification and lifetime.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationLauncher {
    pub source: ApplicationSource,
    pub arguments: Vec<String>,
}

impl ApplicationSpec {
    #[must_use]
    pub fn launch_source(&self) -> &ApplicationSource {
        self.launcher
            .as_ref()
            .map_or(&self.source, |launcher| &launcher.source)
    }
}

pub fn validate_application_launcher(launcher: &ApplicationLauncher) -> Result<()> {
    anyhow::ensure!(
        matches!(launcher.source, ApplicationSource::Bundled { .. }),
        "application launcher must use an accepted bundled image"
    );
    validate_application_source(&launcher.source)?;
    anyhow::ensure!(
        launcher.arguments.len() <= MAX_APPLICATION_ARGUMENTS,
        "application launcher declares too many arguments"
    );
    for argument in &launcher.arguments {
        validate_text(argument, "literal launcher argument")?;
    }
    Ok(())
}

fn validate_application_source(source: &ApplicationSource) -> Result<()> {
    match source {
        ApplicationSource::Bundled { artifact } => {
            validate_identifier(artifact, "bundled application artifact")
        }
        ApplicationSource::System { executable } => {
            let path = Path::new(executable);
            anyhow::ensure!(
                path.is_absolute()
                    && executable.len() <= MAX_LAUNCH_PARAMETER_BYTES
                    && !executable.contains(['\0', '\n'])
                    && !path.components().any(|component| matches!(
                        component,
                        std::path::Component::ParentDir
                            | std::path::Component::CurDir
                            | std::path::Component::Prefix(_)
                    )),
                "system application must declare a clean absolute executable path"
            );
            Ok(())
        }
    }
}

/// Display servers granted to an app. `DISPLAY` and X server/socket lifecycle are broker-owned;
/// generations cannot start an X server or name its socket and only request one here.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplicationDisplayServer {
    /// Wayland alone. The application is given an empty `DISPLAY`, an empty
    /// private X socket view, and no access to the host's abstract X sockets,
    /// so a descendant cannot silently reach some other application's server.
    #[default]
    Wayland,
    /// Starts one rootless Xwayland per launch, exposing its filesystem socket as `DISPLAY=:0` in a
    /// private mount namespace with abstract X sockets refused (forces fallback to the private
    /// socket and keeps `:0`-hardcoding or nested-container apps isolated). Per-app servers prevent
    /// X11 clients from snooping other apps' input/selections.
    XWayland,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum ApplicationSource {
    Bundled { artifact: String },
    System { executable: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "value", rename_all = "snake_case", deny_unknown_fields)]
pub enum ApplicationValue {
    Literal {
        text: String,
    },
    SessionHome {
        prefix: String,
        suffix: String,
    },
    ProjectRoot {
        prefix: String,
        suffix: String,
    },
    /// Substitutes a runtime launch parameter under a registry-declared slot `name`. Only declared
    /// slots may receive runtime values, and missing a required slot or passing an undeclared one
    /// rejects the whole launch.
    LaunchParameter {
        name: String,
        prefix: String,
        suffix: String,
    },
    /// Omitted from the command/environment completely when absent (avoids an empty-string sentinel
    /// being mistaken for a path by apps that support both empty launch and opening a file).
    OptionalLaunchParameter {
        name: String,
        prefix: String,
        suffix: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplicationWorkingDirectory {
    SessionHome,
    ProjectRoot,
}

/// Standalone env check needed because a generation declares the shared repository-app environment
/// before the broker knows which catalog entries will combine with it.
pub fn validate_application_environment(
    environment: &BTreeMap<String, ApplicationValue>,
) -> Result<()> {
    if environment.len() > MAX_APPLICATION_ENVIRONMENT {
        bail!("application environment declares more than {MAX_APPLICATION_ENVIRONMENT} values");
    }
    for (name, value) in environment {
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
            || PROTECTED_APPLICATION_ENVIRONMENT.contains(&name.as_str())
        {
            bail!("application environment declares invalid or broker-owned name {name:?}");
        }
        validate_application_value(value)?;
    }
    Ok(())
}

pub fn validate_application_registry(applications: &[ApplicationSpec]) -> Result<()> {
    if applications.len() > MAX_APPLICATIONS {
        bail!("generation declares more than {MAX_APPLICATIONS} applications");
    }
    let mut ids = applications
        .iter()
        .map(|application| application.id.as_str())
        .collect::<Vec<_>>();
    ids.sort_unstable();
    if ids.windows(2).any(|pair| pair[0] == pair[1]) {
        bail!("generation application identifiers must be unique");
    }
    for application in applications {
        validate_application_spec(application)?;
        if let Some(launcher) = &application.launcher {
            if let ApplicationSource::Bundled { artifact } = &launcher.source {
                anyhow::ensure!(
                    applications
                        .iter()
                        .any(|declared| declared.launcher.is_none()
                            && matches!(&declared.source,
                    ApplicationSource::Bundled { artifact: primary } if primary == artifact)),
                    "bundled application launcher is not a primary registry image"
                );
            }
        }
    }
    Ok(())
}

/// Validate one specification's bounded structured values. This proves no
/// registry membership: the full registry validator separately requires every
/// bundled launcher to name a declared primary image.
pub fn validate_application_spec(application: &ApplicationSpec) -> Result<()> {
    validate_identifier(&application.id, "application identifier")?;
    validate_application_source(&application.source)?;
    if let Some(launcher) = &application.launcher {
        validate_application_launcher(launcher)?;
    }
    if let Some(launcher) = &application.launcher {
        for arguments in
            std::iter::once(&application.arguments).chain(application.background.iter())
        {
            anyhow::ensure!(
                launcher.arguments.len() + 1 + arguments.len() <= MAX_APPLICATION_ARGUMENTS,
                "wrapped application command declares too many arguments"
            );
            // Each argument remains independently bounded; the retained
            // payload path is supplied by the registry, never parameters.
        }
    }
    if application.arguments.len() > MAX_APPLICATION_ARGUMENTS {
        bail!(
            "application {:?} declares more than {MAX_APPLICATION_ARGUMENTS} arguments",
            application.id
        );
    }
    for argument in &application.arguments {
        validate_application_value(argument)?;
    }
    validate_application_environment(&application.environment)
        .with_context(|| format!("validate application {:?} environment", application.id))?;
    if let Some(background) = &application.background {
        if background.len() > MAX_APPLICATION_ARGUMENTS {
            bail!(
                "the background half of application {:?} declares more than \
             {MAX_APPLICATION_ARGUMENTS} arguments",
                application.id
            );
        }
        for argument in background {
            validate_application_value(argument)?;
            if matches!(
                argument,
                ApplicationValue::LaunchParameter { .. }
                    | ApplicationValue::OptionalLaunchParameter { .. }
            ) {
                bail!(
                    "the background half of application {:?} declares a launch parameter, \
                 which no launch is ever there to fill",
                    application.id
                );
            }
        }
    }
    let declared = declared_launch_parameters(application);
    if declared.len() > MAX_LAUNCH_PARAMETERS {
        bail!(
            "application {:?} declares more than {MAX_LAUNCH_PARAMETERS} launch parameters",
            application.id
        );
    }
    Ok(())
}

/// Returns sorted, deduplicated parameter names declared across arguments and environment (a single
/// parameter name may appear in multiple slots).
#[must_use]
pub fn declared_launch_parameters(application: &ApplicationSpec) -> Vec<&str> {
    let mut declared = application
        .arguments
        .iter()
        .chain(application.environment.values())
        .filter_map(|value| match value {
            ApplicationValue::LaunchParameter { name, .. }
            | ApplicationValue::OptionalLaunchParameter { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    declared.sort_unstable();
    declared.dedup();
    declared
}

/// Run by both generation (before offering) and broker (before exec). Requires every non-optional
/// slot and rejects undeclared keys rather than silently dropping them, so a launch never silently
/// runs with wrong/missing inputs.
pub fn validate_launch_parameters(
    application: &ApplicationSpec,
    parameters: &BTreeMap<String, Vec<u8>>,
) -> Result<()> {
    let declared = declared_launch_parameters(application);
    let required = application
        .arguments
        .iter()
        .chain(application.environment.values())
        .filter_map(|value| match value {
            ApplicationValue::LaunchParameter { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    for name in &required {
        if !parameters.contains_key(*name) {
            bail!(
                "launch of application {:?} leaves declared parameter {name:?} unfilled",
                application.id
            );
        }
    }
    for (name, value) in parameters {
        if !declared.contains(&name.as_str()) {
            bail!(
                "launch of application {:?} supplies parameter {name:?}, which its registry entry declares no place for",
                application.id
            );
        }
        if value.len() > MAX_LAUNCH_PARAMETER_BYTES {
            bail!(
                "launch parameter {name:?} of application {:?} is {} bytes, above the {MAX_LAUNCH_PARAMETER_BYTES}-byte limit",
                application.id,
                value.len()
            );
        }
        // A zero byte ends an argument the kernel copies, so a value holding
        // one would reach the program cut short at a place the generation
        // never chose.
        if value.contains(&0) {
            bail!(
                "launch parameter {name:?} of application {:?} contains a zero byte",
                application.id
            );
        }
    }
    Ok(())
}

const PROTECTED_APPLICATION_ENVIRONMENT: &[&str] = &[
    seeddesk_ui_contract::fonts::FONT_DIRECTORY_ENV,
    "DISPLAY",
    "DESKTOP_SESSION",
    "GNOME_DESKTOP_SESSION_ID",
    "DESKTOP_STARTUP_ID",
    "GDK_BACKEND",
    "HOME",
    "LANG",
    "LOGNAME",
    "SEEDDESK_OPEN_HELPER",
    "SEEDDESK_RUNTIME_LAYOUT",
    "SEEDDESK_PERFORMANCE",
    "TERM",
    "USER",
    "WAYLAND_DISPLAY",
    "XDG_CURRENT_DESKTOP",
    "XDG_ACTIVATION_TOKEN",
    "XDG_RUNTIME_DIR",
    "XDG_SESSION_DESKTOP",
    "XDG_SESSION_TYPE",
    crate::resource_control::BACKGROUND_WORK_SOCKET_ENV,
    crate::process_priority::PROCESS_PRIORITY_SOCKET_ENV,
    crate::session_control::NOTIFY_SOCKET_ENV,
    crate::service_principal::SERVICE_LAUNCH_ADMISSION_ENV,
];

fn validate_application_value(value: &ApplicationValue) -> Result<()> {
    match value {
        ApplicationValue::Literal { text } => validate_text(text, "literal application value"),
        ApplicationValue::SessionHome { prefix, suffix }
        | ApplicationValue::ProjectRoot { prefix, suffix } => {
            validate_text(prefix, "dynamic application value prefix")?;
            validate_text(suffix, "dynamic application value suffix")
        }
        ApplicationValue::LaunchParameter {
            name,
            prefix,
            suffix,
        }
        | ApplicationValue::OptionalLaunchParameter {
            name,
            prefix,
            suffix,
        } => {
            if name.is_empty()
                || name.len() > MAX_LAUNCH_PARAMETER_NAME_LENGTH
                || !name.bytes().all(|byte| {
                    byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || matches!(byte, b'-' | b'_')
                })
            {
                bail!("launch parameter name {name:?} is not a safe lowercase identifier");
            }
            validate_text(prefix, "launch parameter prefix")?;
            validate_text(suffix, "launch parameter suffix")
        }
    }
}

pub(crate) fn validate_identifier(value: &str, description: &str) -> Result<()> {
    // A dot-only name is a directory entry, not an identifier: it would resolve
    // a bundled artifact to the bundle directory itself or to its parent.
    if value.is_empty()
        || value.len() > 64
        || value.bytes().all(|byte| byte == b'.')
        || !value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_' | b'.')
        })
    {
        bail!("{description} {value:?} is not a safe lowercase identifier");
    }
    Ok(())
}

fn validate_text(value: &str, description: &str) -> Result<()> {
    if value.len() > 4096 || value.contains(['\0', '\n']) {
        bail!("{description} contains forbidden or oversized data");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn bundled_application(id: &str, artifact: &str) -> ApplicationSpec {
        ApplicationSpec {
            launcher: None,
            id: id.to_owned(),
            source: ApplicationSource::Bundled {
                artifact: artifact.to_owned(),
            },
            arguments: Vec::new(),
            working_directory: ApplicationWorkingDirectory::ProjectRoot,
            environment: BTreeMap::new(),
            display_server: ApplicationDisplayServer::Wayland,
            background: None,
        }
    }

    #[test]
    fn application_launchers_chains_wire_shape_and_background_halves() {
        let mut app = bundled_application("native", "native");
        let mut holder = bundled_application("holder", "holder");
        app.launcher = Some(ApplicationLauncher {
            source: holder.source.clone(),
            arguments: vec!["--".into()],
        });
        validate_application_registry(&[app.clone(), holder.clone()]).unwrap();
        validate_application_spec(&app).unwrap();
        assert!(validate_application_registry(std::slice::from_ref(&app)).is_err());
        assert_eq!(
            (app.launch_source(), holder.launch_source()),
            (&holder.source, &holder.source)
        );

        let legacy = serde_json::to_value(&holder).unwrap();
        assert!(legacy.get("launcher").is_none());
        assert!(serde_json::from_value::<ApplicationSpec>(legacy)
            .unwrap()
            .launcher
            .is_none());
        assert_eq!(
            serde_json::from_str::<ApplicationSpec>(&serde_json::to_string(&app).unwrap()).unwrap(),
            app
        );

        for arguments in [
            vec!["bad\0argument".into()],
            vec!["bad\nargument".into()],
            vec!["x".repeat(4097)],
            vec![String::new(); MAX_APPLICATION_ARGUMENTS + 1],
        ] {
            app.launcher.as_mut().unwrap().arguments = arguments;
            assert!(validate_application_registry(&[app.clone(), holder.clone()]).is_err());
        }
        app.launcher.as_mut().unwrap().arguments = vec!["x".repeat(MAX_LAUNCH_PARAMETER_BYTES)];
        app.arguments =
            vec![ApplicationValue::Literal { text: "arg".into() }; MAX_APPLICATION_ARGUMENTS - 2];
        app.background = Some(app.arguments.clone());
        validate_application_registry(&[app.clone(), holder.clone()]).unwrap();
        app.background = None;
        app.launcher.as_mut().unwrap().arguments = vec!["--".into()];
        app.arguments =
            vec![ApplicationValue::Literal { text: "arg".into() }; MAX_APPLICATION_ARGUMENTS];
        assert!(validate_application_registry(&[app.clone(), holder.clone()]).is_err());
        app.arguments.clear();
        app.background = Some(vec![
            ApplicationValue::Literal { text: "arg".into() };
            MAX_APPLICATION_ARGUMENTS
        ]);
        assert!(validate_application_registry(&[app, holder.clone()]).is_err());
        holder.launcher = Some(ApplicationLauncher {
            source: ApplicationSource::System {
                executable: "/usr/bin/true".into(),
            },
            arguments: vec![],
        });
        assert!(validate_application_registry(&[holder]).is_err());

        let primary = bundled_application("primary", "primary");
        let mut middle = bundled_application("middle", "middle");
        middle.launcher = Some(ApplicationLauncher {
            source: primary.source.clone(),
            arguments: vec![],
        });
        let mut leaf = bundled_application("app", "app");
        leaf.launcher = Some(ApplicationLauncher {
            source: middle.source.clone(),
            arguments: vec![],
        });
        assert!(validate_application_registry(&[primary, middle.clone(), leaf.clone()]).is_err());
        middle.launcher.as_mut().unwrap().source = leaf.source.clone();
        assert!(validate_application_registry(&[middle, leaf.clone()]).is_err());
        leaf.launcher.as_mut().unwrap().source = leaf.source.clone();
        assert!(validate_application_registry(&[leaf]).is_err());

        for encoded in [
            r#"{"source":{"source":"bundled","artifact":"holder"},"arguments":[],"extra":true}"#,
            r#"{"source":{"source":"bundled","artifact":"holder"},"arguments":[{"value":"literal","text":"--"}]}"#,
        ] {
            assert!(serde_json::from_str::<ApplicationLauncher>(encoded).is_err());
        }

        let mut bg = bundled_application("indexer", "indexer");
        bg.background = Some(vec![ApplicationValue::Literal {
            text: REPOSITORY_APP_BACKGROUND_ARGUMENT.to_owned(),
        }]);
        validate_application_registry(std::slice::from_ref(&bg)).unwrap();
        assert_eq!(
            serde_json::from_str::<ApplicationSpec>(&serde_json::to_string(&bg).unwrap()).unwrap(),
            bg
        );
        bg.background = Some(vec![ApplicationValue::LaunchParameter {
            name: "path".to_owned(),
            prefix: String::new(),
            suffix: String::new(),
        }]);
        assert!(format!(
            "{:#}",
            validate_application_registry(std::slice::from_ref(&bg)).unwrap_err()
        )
        .contains("no launch is ever there to fill"));
        bg.background = Some(
            (0..=MAX_APPLICATION_ARGUMENTS)
                .map(|i| ApplicationValue::Literal {
                    text: format!("--flag-{i}"),
                })
                .collect(),
        );
        assert!(validate_application_registry(std::slice::from_ref(&bg)).is_err());
    }

    #[test]
    fn application_registry_validation_display_server_and_protected_env() {
        validate_application_registry(&[bundled_application("future-panel", "future-panel")])
            .unwrap();
        let action = DesktopAction::LaunchApplication {
            image_declaration: None,
            required_executable: None,
            service_context: BTreeMap::from([("future_policy".to_owned(), "opaque".to_owned())]),
            application_id: "future-panel".to_owned(),
            rectangle: Rect {
                x: 0,
                y: 0,
                width: 800,
                height: 40,
            },
            launch_context: 42,
            size: LaunchSize::Desktop,
            parameters: BTreeMap::new(),
            activation_target: LaunchActivationTarget::RegisteredApplication,
            activation_source: LaunchActivationSource::Desktop,
            clipboard_without_focus: false,
            desktop_tools: false,
            kept_open_paths: Vec::new(),
        };
        let encoded = serde_json::to_string(&action).unwrap();
        assert!(
            !encoded.contains("image_declaration")
                && !encoded.contains("kept_open_paths")
                && encoded.contains("future-panel")
                && encoded.contains("\"launch_context\":42")
        );
        assert_eq!(
            serde_json::from_str::<DesktopAction>(&encoded).unwrap(),
            action
        );
        let mut declared = serde_json::to_value(&action).unwrap();
        declared["image_declaration"] = serde_json::json!({
            "source_key": "opaque/source",
            "expected": {"kind": "registered", "application_id": "future-panel"},
        });
        assert_eq!(
            serde_json::to_value(
                serde_json::from_value::<DesktopAction>(declared.clone()).unwrap()
            )
            .unwrap(),
            declared
        );
        declared["image_declaration"]["source_key"] = serde_json::json!("bad key");
        assert!(serde_json::from_value::<DesktopAction>(declared).is_err());

        assert!(validate_application_registry(&[
            bundled_application("same", "first"),
            bundled_application("same", "second")
        ])
        .is_err());
        assert!(
            validate_application_registry(&[bundled_application("safe", "../escape")]).is_err()
        );
        for entry in [".", "..", "..."] {
            assert!(validate_application_registry(&[bundled_application("safe", entry)]).is_err());
            assert!(validate_application_registry(&[bundled_application(entry, "safe")]).is_err());
        }

        let declared_spec: ApplicationSpec = serde_json::from_str(
            r#"{"id":"terminal","source":{"source":"system","executable":"/usr/bin/terminal"},"arguments":[],"working_directory":"session_home","environment":{},"display_server":"wayland"}"#,
        )
        .unwrap();
        assert_eq!(
            declared_spec.display_server,
            ApplicationDisplayServer::Wayland
        );
        let mut with_x = declared_spec;
        with_x.display_server = ApplicationDisplayServer::XWayland;
        let enc_x = serde_json::to_string(&with_x).unwrap();
        assert!(enc_x.contains(r#""display_server":"x_wayland""#));
        assert_eq!(
            serde_json::from_str::<ApplicationSpec>(&enc_x).unwrap(),
            with_x
        );
        validate_application_registry(&[with_x]).unwrap();

        for name in [
            seeddesk_ui_contract::fonts::FONT_DIRECTORY_ENV,
            "WAYLAND_DISPLAY",
            "XDG_CURRENT_DESKTOP",
            "XDG_SESSION_DESKTOP",
            "XDG_ACTIVATION_TOKEN",
            "DESKTOP_STARTUP_ID",
            "SEEDDESK_OPEN_HELPER",
            "SEEDDESK_RUNTIME_LAYOUT",
            "SEEDDESK_PERFORMANCE",
            crate::resource_control::BACKGROUND_WORK_SOCKET_ENV,
            crate::process_priority::PROCESS_PRIORITY_SOCKET_ENV,
            crate::service_principal::SERVICE_LAUNCH_ADMISSION_ENV,
        ] {
            let mut app = bundled_application("safe", "safe");
            app.environment.insert(
                name.to_owned(),
                ApplicationValue::Literal {
                    text: "foreign".to_owned(),
                },
            );
            assert!(validate_application_registry(&[app]).is_err(), "{name}");
        }
    }

    #[test]
    fn application_launch_parameters_slots_values_and_names() {
        let mut app = bundled_application("opener", "opener");
        app.arguments = vec![
            ApplicationValue::Literal {
                text: "--open".to_owned(),
            },
            ApplicationValue::LaunchParameter {
                name: "path".to_owned(),
                prefix: String::new(),
                suffix: String::new(),
            },
        ];
        app.environment = BTreeMap::from([(
            "OPENED".to_owned(),
            ApplicationValue::LaunchParameter {
                name: "path".to_owned(),
                prefix: "file://".to_owned(),
                suffix: String::new(),
            },
        )]);
        assert_eq!(declared_launch_parameters(&app), vec!["path"]);
        validate_application_registry(std::slice::from_ref(&app)).unwrap();

        for (value, ok) in [
            (b"/home/person/notes.txt".to_vec(), true),
            (vec![b'a'; MAX_LAUNCH_PARAMETER_BYTES], true),
            (vec![b'a'; MAX_LAUNCH_PARAMETER_BYTES + 1], false),
            (b"/home/person/caf\xe9.txt".to_vec(), true),
            (b"/home/person/cut\0off".to_vec(), false),
        ] {
            assert_eq!(
                validate_launch_parameters(&app, &BTreeMap::from([("path".to_owned(), value)]))
                    .is_ok(),
                ok
            );
        }
        assert!(format!(
            "{:#}",
            validate_launch_parameters(&app, &BTreeMap::new()).unwrap_err()
        )
        .contains("unfilled"));
        assert!(format!(
            "{:#}",
            validate_launch_parameters(
                &app,
                &BTreeMap::from([
                    ("path".to_owned(), b"/home/person".to_vec()),
                    ("colour".to_owned(), b"green".to_vec())
                ])
            )
            .unwrap_err()
        )
        .contains("colour"));
        assert!(validate_launch_parameters(
            &bundled_application("panel", "panel"),
            &BTreeMap::from([("path".to_owned(), b"/home/person".to_vec())])
        )
        .is_err());

        let mut coop = bundled_application("native", "native");
        coop.environment.insert(
            "SEEDDESK_COOPERATION_DISABLED".into(),
            ApplicationValue::OptionalLaunchParameter {
                name: "cooperation_disabled".into(),
                prefix: String::new(),
                suffix: String::new(),
            },
        );
        validate_application_registry(std::slice::from_ref(&coop)).unwrap();
        validate_launch_parameters(
            &coop,
            &BTreeMap::from([("cooperation_disabled".into(), b"1".to_vec())]),
        )
        .unwrap();

        for name in ["", "Path", "path name", "path\n", &"p".repeat(33)] {
            let mut bad = bundled_application("opener", "opener");
            bad.arguments = vec![ApplicationValue::LaunchParameter {
                name: name.to_owned(),
                prefix: String::new(),
                suffix: String::new(),
            }];
            assert!(validate_application_registry(&[bad]).is_err(), "{name:?}");
        }
    }
}

//! What a headless session does with a launch: it starts nothing, and records
//! what the product was asked to start.
//!
//! Recording a launch starts no process, and a recorded `StandIn` stays a
//! stand-in. A scenario that needs the real program attaches one declared
//! executable to that exact recorded launch with [`HeadlessSession::launch_client`]
//! (see `actual_clients`),
//! declaring its build job. What the default scenario crosses is the broker's
//! and the generation's half of a launch: that the generation asked for it,
//! with which parameters, where its window is to stand, and which activation
//! it carries, and that the
//! window it opens arrives as that launch. So a scenario declares stand-ins
//! for the applications it expects to be asked for ([`StandIn`]); the
//! session catalogues and registers each exactly as the product would, from
//! the catalog entry a repository app's manifest yields or from the
//! generation's own registry; and a launch of one is decided by the product's
//! own launch path up to the moment it would start a process, then recorded
//! here ([`HeadlessLaunch::Started`]) with the serial, the queued placement and
//! the activation token the product gives a launch. A probe connected as that
//! launch ([`HeadlessSession::connect_launch`]) is then the program that
//! launch started.
//!
//! A launch whose registry entry asks for an X display is given an X server
//! of its own in a session that asks for X servers
//! ([`HeadlessStart::x_servers`], `x_server.rs`), through the broker's own
//! path, and the recorded launch names its display; in any other session it
//! only records that it would have had one.
//!
//! A recorded launch that should have the private session bus its holder
//! would have started is given one by `HeadlessSession::private_bus`, which
//! registers that bus as the launch's process: a launch comes into being only
//! here, and the bus only attaches to one.
//!
//! A launch of anything the scenario did not declare is refused by the
//! product's own lookup and recorded as refused ([`HeadlessLaunch::Refused`]).
//! It follows the ordinary broker failure reporter: the session stays alive,
//! and the generation answers the failed opening attempt.

use super::*;
use crate::desktop_protocol::{
    repository_application_spec, validate_repository_catalog, ApplicationServiceContext,
    GenerationManifest, LaunchActivationSource, LaunchActivationTarget, LaunchSize,
    RepositoryApplication, RepositoryCatalog, REPOSITORY_CATALOG_SCHEMA,
};

/// The desktop's own helper that saves a Print picture. Every session declares
/// it: taking a picture always starts it, and a scenario plays its part with
/// [`HeadlessSession::save_taken_picture`].
pub(in crate::compositor) const PICTURE_SAVER: &str = "picture-saver";

#[derive(Clone, Debug)]
pub(in crate::compositor) struct StandIn {
    id: String,
    source: StandInSource,
    converter: bool,
}

#[derive(Clone, Debug)]
enum StandInSource {
    Repository(Box<RepositoryApplication>),
    Generation,
}

impl StandIn {
    pub(in crate::compositor) fn repository(id: &str, title: &str, size: (i32, i32)) -> Self {
        Self {
            id: id.to_owned(),
            converter: false,
            source: StandInSource::Repository(Box::new(RepositoryApplication {
                id: id.to_owned(),
                repository: None,
                title: title.to_owned(),
                description: format!("{title}, as a headless session stands in for it"),
                keywords: Vec::new(),
                locales: Default::default(),
                artifact: format!("app-{id}"),
                icon_png: Vec::new(),
                width: size.0,
                height: size.1,
                background: false,
                open_path: false,
                command_argv: false,
                xwayland: false,
                type_ahead: false,
                noninteractive: false,
                unlisted: false,
                open_types: Vec::new(),
                open_extensions: Vec::new(),
                places: Vec::new(),
                capabilities: Default::default(),
            })),
        }
    }

    /// SeedTerm stand-in matching its manifest: dedicated X server, opens a path/command, and
    /// supports typing ahead of its window.
    pub(in crate::compositor) fn seedterm() -> Self {
        let mut terminal = Self::repository("seedterm", "SeedTerm", (940, 620));
        if let StandInSource::Repository(application) = &mut terminal.source {
            application.open_path = true;
            application.command_argv = true;
            application.xwayland = true;
            application.type_ahead = true;
        }
        terminal
    }

    /// Settings, as its manifest catalogues it: a window that accepts a
    /// picture to make the desktop's background. Its background half is left
    /// out, so a session that declares it is not also asked to start one.
    pub(in crate::compositor) fn settings() -> Self {
        let mut settings = Self::repository("settings", "Settings", (1280, 800));
        if let StandInSource::Repository(application) = &mut settings.source {
            application.open_path = true;
        }
        settings
    }

    /// A noninteractive registry converter. Its test process reads the actual
    /// input pipe and derives a digest from those bytes; the production
    /// conversion worker still owns exchange, completion and paste caching.
    pub(in crate::compositor) fn converter(id: &str) -> Self {
        let mut converter = Self::repository(id, id, (640, 400));
        converter.converter = true;
        if let StandInSource::Repository(application) = &mut converter.source {
            application.noninteractive = true;
        }
        converter
    }

    pub(in crate::compositor) fn windowless(mut self) -> Self {
        if let StandInSource::Repository(application) = &mut self.source {
            application.noninteractive = true;
        }
        self
    }

    /// File Explorer, as its manifest catalogues it: a window that accepts a
    /// path to open, which is how the desktop starts one to put a program's
    /// file question.
    pub(in crate::compositor) fn file_explorer() -> Self {
        let mut explorer = Self::repository("file-explorer", "File Explorer", (1000, 640));
        if let StandInSource::Repository(application) = &mut explorer.source {
            application.open_path = true;
        }
        explorer
    }

    pub(in crate::compositor) fn opening(mut self, types: &[&str], extensions: &[&str]) -> Self {
        if let StandInSource::Repository(application) = &mut self.source {
            application.open_path = true;
            application.open_types = types.iter().map(|value| (*value).to_owned()).collect();
            application.open_extensions =
                extensions.iter().map(|value| (*value).to_owned()).collect();
        }
        self
    }

    /// Wraps a built catalog entry verbatim for Start menu listing, omitting its background half as
    /// in [`Self::settings`].
    pub(in crate::compositor) fn catalogued(mut application: RepositoryApplication) -> Self {
        application.background = false;
        Self {
            id: application.id.clone(),
            converter: false,
            source: StandInSource::Repository(Box::new(application)),
        }
    }

    pub(in crate::compositor) fn generation(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            converter: false,
            source: StandInSource::Generation,
        }
    }
}

/// One launch the broker was asked for.
#[derive(Clone, Debug, PartialEq)]
// Nearly every recorded launch is a started one. Boxing it would allocate for
// every record merely to shrink the rare refusal.
#[allow(clippy::large_enum_variant)]
pub(in crate::compositor) enum HeadlessLaunch {
    Started(StartedLaunch),
    Refused {
        application_id: String,
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::compositor) struct StartedLaunch {
    pub(in crate::compositor) image_declaration: Option<Arc<launch_images::RetainedLaunchImage>>,
    /// The launch's serial, which the windows it opens carry as their
    /// application instance.
    pub(in crate::compositor) serial: u64,
    pub(in crate::compositor) application_id: String,
    pub(in crate::compositor) executable: PathBuf,
    /// The payload directory a real process would keep until it exits.
    pub(super) registry_directory: Option<PathBuf>,
    /// The launcher's directory, retained independently of the payload.
    pub(super) launcher_registry_directory: Option<PathBuf>,
    pub(in crate::compositor) build_id: Option<String>,
    pub(in crate::compositor) parameters: BTreeMap<String, Vec<u8>>,
    /// Registry-declared environment variables filled from `parameters` via `declared_environment`,
    /// matching what the broker passes to the process.
    pub(in crate::compositor) environment: BTreeMap<String, std::ffi::OsString>,
    /// Window arguments from the registry entry, filled from `parameters` as the broker passes them
    /// (e.g. an opened file path).
    pub(in crate::compositor) arguments: Vec<std::ffi::OsString>,
    /// Where the generation asked the launch's first window to stand.
    pub(in crate::compositor) rectangle: Rect,
    pub(in crate::compositor) size: LaunchSize,
    /// The generation's own correlation value, which every window of the
    /// launch reports back: how the generation knows, among other things,
    /// which virtual desktop a window it launched belongs to.
    pub(in crate::compositor) launch_context: u64,
    pub(in crate::compositor) service_context: ApplicationServiceContext,
    pub(in crate::compositor) clipboard_without_focus: bool,
    pub(in crate::compositor) desktop_tools: bool,
    pub(in crate::compositor) desktop_initiated: bool,
    pub(in crate::compositor) activation_target: LaunchActivationTarget,
    pub(in crate::compositor) activation_source: LaunchActivationSource,
    pub(in crate::compositor) activation_token: Option<String>,
    pub(in crate::compositor) x_server: bool,
    /// The display number of the X server it was given, in a session that
    /// asked for X servers (`x_server.rs`).
    pub(in crate::compositor) x_display: Option<u32>,
}

impl HeadlessLaunch {
    pub(in crate::compositor) fn started(&self) -> Option<&StartedLaunch> {
        match self {
            Self::Started(launch) => Some(launch),
            Self::Refused { .. } => None,
        }
    }
}

#[derive(Default)]
pub(in crate::compositor) struct LaunchStub {
    pub(in crate::compositor) launches: Vec<HeadlessLaunch>,
    pub(in crate::compositor) converters: std::collections::BTreeSet<String>,
    pub(in crate::compositor) failures: BTreeMap<String, String>,
    /// Custody for launches a scenario explicitly keeps running.
    pub(in crate::compositor) registry_directories: BTreeMap<u64, BTreeSet<PathBuf>>,
    held_answers: Option<HeldAnswers>,
}

/// The launch completions whose answers the session holds back: the loop
/// does not take their channels in until the session lets them go.
#[derive(Default)]
pub(in crate::compositor) struct HeldAnswers {
    withheld: Vec<RegistrationToken>,
    /// Completions already let go, which are not held again.
    released: Vec<RegistrationToken>,
}

impl LaunchStub {
    pub(super) fn new(declared: &[StandIn]) -> Self {
        Self {
            launches: Vec::new(),
            failures: BTreeMap::new(),
            registry_directories: BTreeMap::new(),
            held_answers: None,
            converters: declared
                .iter()
                .filter(|entry| entry.converter)
                .map(|entry| entry.id.clone())
                .collect(),
        }
    }

    pub(in crate::compositor) fn refuse(&mut self, application_id: &str, reason: &anyhow::Error) {
        self.launches.push(HeadlessLaunch::Refused {
            application_id: application_id.to_owned(),
            reason: format!("{reason:#}"),
        });
    }
}

impl HeadlessSession {
    /// Holds subsequent launch-worker completions (from launches with image declarations) out of
    /// the event loop until `settle` releases them, without altering the broker.
    pub(in crate::compositor) fn hold_launch_answers(&mut self) {
        self.runtime
            .launch_stub
            .as_mut()
            .expect("a headless session records its launches")
            .held_answers
            .get_or_insert_with(HeldAnswers::default);
    }

    /// Before each loop turn while holding answers, keeps newly registered launch completions out
    /// of the loop; completions registered mid-turn wait until the next turn so none slip past.
    pub(super) fn withhold_launch_answers(&mut self) {
        let Some(held) = self
            .runtime
            .launch_stub
            .as_mut()
            .and_then(|stub| stub.held_answers.as_mut())
        else {
            return;
        };
        let arrived = self
            .runtime
            .pending_launch_completions
            .iter()
            .copied()
            .filter(|token| {
                !self.held_launch_completions.contains(token)
                    && !held.withheld.contains(token)
                    && !held.released.contains(token)
            })
            .collect::<Vec<_>>();
        for token in arrived {
            self.runtime
                .loop_handle
                .disable(&token)
                .expect("hold a launch worker's answer back");
            held.withheld.push(token);
        }
    }

    /// Lets every held launch worker's answer reach the loop:
    /// `HeadlessSession::settle` does, once it waits for the answers.
    pub(super) fn release_launch_answers(&mut self) {
        let Some(held) = self
            .runtime
            .launch_stub
            .as_mut()
            .and_then(|stub| stub.held_answers.as_mut())
        else {
            return;
        };
        let pending = &self.runtime.pending_launch_completions;
        held.withheld.retain(|token| pending.contains(token));
        held.released.retain(|token| pending.contains(token));
        for token in std::mem::take(&mut held.withheld) {
            self.runtime
                .loop_handle
                .enable(&token)
                .expect("let a held launch worker's answer go");
            held.released.push(token);
        }
    }
}

impl HeadlessSession {
    /// Gives a recorded launch the registry custody its real process would hold.
    pub(super) fn keep_launch_running(&mut self, launch: &StartedLaunch) {
        let directories = launch_registry_directories(launch);
        if !directories.is_empty() {
            let previous = self
                .runtime
                .launch_stub
                .as_mut()
                .expect("a headless session records launches")
                .registry_directories
                .insert(launch.serial, directories);
            assert!(previous.is_none(), "a launch is kept running only once");
        }
    }

    pub(super) fn exit_launch(
        &mut self,
        launch: &StartedLaunch,
        outcome: crate::application_crash::ApplicationExitOutcome,
    ) {
        self.runtime.dispatch_desktop_event(
            crate::desktop_protocol::DesktopEvent::ApplicationExited {
                application_id: launch.application_id.clone(),
                application_instance: DesktopApplicationInstance::Launch {
                    serial: launch.serial,
                },
                launch_context: launch.launch_context,
                outcome,
                process_role: crate::application_crash::ApplicationProcessRole::Window,
                build_id: None,
                incident_id: None,
                occurred_unix_ms: 0,
                lifetime_millis: 0,
            },
        );
        self.settle();
    }

    /// Plays the desktop's picture saver for the newest picture taken, as the
    /// real one does: it hands the desktop a fresh private file, waits for the
    /// answer, and ends. Returns what was written into the file.
    pub(super) fn save_taken_picture(&mut self) -> Vec<u8> {
        let launch = self
            .launches()
            .iter()
            .rev()
            .find_map(|launch| match launch {
                HeadlessLaunch::Started(launch) if launch.application_id == PICTURE_SAVER => {
                    Some(launch.clone())
                }
                _ => None,
            })
            .expect("taking a picture starts its saver");
        let file = tempfile::NamedTempFile::new().expect("the saver's private file");
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))
            .unwrap();
        let call = self.call_desktop_service_as_with_descriptor(
            &launch,
            br#"{"service":"picture_save","version":1}"#,
            Some(OwnedFd::from(file.reopen().unwrap())),
        );
        let answer: serde_json::Value =
            serde_json::from_slice(&self.answer(&call)).expect("the desktop answers the saver");
        assert_eq!(
            answer["saved"], true,
            "the picture was not written: {answer}"
        );
        let written = fs::read(file.path()).unwrap();
        self.exit_launch(
            &launch,
            crate::application_crash::ApplicationExitOutcome::Success {},
        );
        written
    }

    /// Releases a simulated process's custody and runs normal registry cleanup.
    pub(super) fn finish_launch(&mut self, launch: &StartedLaunch) {
        let directories = self
            .runtime
            .launch_stub
            .as_mut()
            .expect("a headless session records launches")
            .registry_directories
            .remove(&launch.serial);
        let expected = launch_registry_directories(launch);
        assert_eq!(directories, (!expected.is_empty()).then_some(expected));
        self.settle();
    }
}

fn launch_registry_directories(launch: &StartedLaunch) -> BTreeSet<PathBuf> {
    launch
        .registry_directory
        .iter()
        .chain(launch.launcher_registry_directory.iter())
        .chain(
            launch
                .image_declaration
                .as_ref()
                .and_then(|image| image.registry_directory()),
        )
        .cloned()
        .collect()
}

pub(in crate::compositor) struct StubbedLaunch {
    pub(in crate::compositor) image_declaration: Option<Arc<launch_images::RetainedLaunchImage>>,
    pub(in crate::compositor) environment: BTreeMap<String, std::ffi::OsString>,
    pub(in crate::compositor) arguments: Vec<std::ffi::OsString>,
    pub(in crate::compositor) application: ActiveApplication,
    pub(in crate::compositor) placement: LaunchPlacement,
    pub(in crate::compositor) parameters: BTreeMap<String, Vec<u8>>,
    pub(in crate::compositor) activation_target: LaunchActivationTarget,
    pub(in crate::compositor) activation_source: LaunchActivationSource,
    pub(in crate::compositor) launch_context: u64,
    pub(in crate::compositor) service_context: ApplicationServiceContext,
    pub(in crate::compositor) clipboard_without_focus: bool,
    pub(in crate::compositor) desktop_tools: bool,
    pub(in crate::compositor) activation: Option<PreparedActivation>,
}

/// The process-tree root a headless launch's connections are said to belong
/// to. No process of the machine is one: the harness names the connection,
/// not a process, and a launch's serial names its root.
pub(in crate::compositor) fn launch_pid(serial: u64) -> u32 {
    u32::MAX - u32::try_from(serial).expect("a small launch serial")
}

impl Runtime {
    /// Performs broker-side launch state setup (serial, activation token, first-window placement,
    /// controlled-window origin) and records the launch instead of spawning a process.
    pub(in crate::compositor) fn stand_in_for_launch(
        &mut self,
        launch: StubbedLaunch,
    ) -> Result<()> {
        let StubbedLaunch {
            image_declaration,
            environment,
            arguments,
            application,
            placement,
            parameters,
            activation_target,
            activation_source,
            launch_context,
            service_context,
            clipboard_without_focus,
            desktop_tools,
            activation,
        } = launch;
        if let Some(reason) = self
            .launch_stub
            .as_mut()
            .and_then(|stub| stub.failures.remove(&application.spec.id))
        {
            bail!(reason);
        }
        let serial = self.next_application_runtime;
        self.next_application_runtime = self.next_application_runtime.saturating_add(1);
        let control_origin = activation
            .as_ref()
            .and_then(PreparedActivation::remote_origin);
        let instance = DesktopApplicationInstance::Launch { serial };
        if let Some(origin) = control_origin.clone() {
            self.wayland.window_launch_origins.insert(instance, origin);
        }
        let activation_token =
            activation.map(|source| self.wayland.issue_prepared_activation_token(source));
        let application_id = application.spec.id.clone();
        let executable = application.executable.clone();
        let build_id = application.build_id.clone();
        let x_server = application.spec.display_server == ApplicationDisplayServer::XWayland;
        // A session that asked for X servers gives the launch its own, as a
        // live broker does before it starts the launch's process; one that
        // did not only records that the launch would have had one.
        let x_display = (x_server && self.xwayland_refusal.is_none()).then(|| {
            self.start_stand_in_x_server(&application_id, placement, launch_context, serial)
                .unwrap_or_else(|error| {
                    panic!("the headless session could not start {application_id:?}'s X server: {error:#}")
                })
        });
        self.wayland.queue_application(ApplicationPlacement {
            rectangle: placement.rectangle,
            application: Some(application_id.clone()),
            launch_context,
            launch_pid: Some(launch_pid(serial)),
            arrival: WindowArrival::Launched,
            desktop_initiated: placement.desktop_initiated && control_origin.is_none(),
            size: placement.size,
        });
        self.launch_stub
            .as_mut()
            .expect("only a headless session stands in for a launch")
            .launches
            .push(HeadlessLaunch::Started(StartedLaunch {
                image_declaration,
                serial,
                application_id,
                executable,
                registry_directory: application.registry_directory,
                launcher_registry_directory: application.launcher_registry_directory,
                build_id,
                parameters,
                environment,
                arguments,
                rectangle: placement.rectangle,
                size: placement.size,
                launch_context,
                service_context,
                clipboard_without_focus,
                desktop_tools,
                desktop_initiated: placement.desktop_initiated,
                activation_target,
                activation_source,
                activation_token,
                x_server,
                x_display,
            }));
        Ok(())
    }
}

/// Builds the initial catalog and registry from `declared` stand-ins (deriving repository apps via
/// the generation's environment; using generation entries otherwise) against unrunnable
/// placeholders.
pub(super) fn stand_ins(
    declared: &[StandIn],
    manifest: &GenerationManifest,
    root: &Path,
) -> Result<(RepositoryCatalog, BTreeMap<String, ActiveApplication>)> {
    // Keep a primary placeholder for each relay launcher image to match the real registry.
    let mut declared = declared.to_vec();
    for artifact in &manifest.service_relay_launcher_artifacts {
        let primary = manifest.applications.iter().find(|spec| {
            spec.launcher.is_none()
                && spec.background.is_none()
                && matches!(&spec.source, ApplicationSource::Bundled { artifact: image } if image == artifact)
        }).with_context(|| format!("the generation declares no direct primary for relay image {artifact:?}"))?;
        if !declared.iter().any(|stand_in| stand_in.id == primary.id) {
            declared.push(StandIn::generation(&primary.id));
        }
    }
    let placeholders = root.join("stand-ins");
    fs::create_dir_all(&placeholders)?;
    let mut catalog = RepositoryCatalog {
        schema: REPOSITORY_CATALOG_SCHEMA,
        build_id: manifest.build_id.clone(),
        applications: Vec::new(),
    };
    let mut applications = BTreeMap::new();
    for stand_in in &declared {
        let spec = match &stand_in.source {
            StandInSource::Repository(application) => {
                catalog.applications.push((**application).clone());
                repository_application_spec(
                    application,
                    &manifest.repository_application_environment,
                    manifest.repository_application_launcher.as_ref(),
                )
            }
            StandInSource::Generation => manifest
                .applications
                .iter()
                .find(|spec| spec.id == stand_in.id)
                .with_context(|| {
                    format!("the generation's registry declares no {:?}", stand_in.id)
                })?
                .clone(),
        };
        // A background half is started beside the session rather than
        // launched, which is nothing a stand-in can take the place of.
        ensure!(
            spec.background.is_none(),
            "{:?} runs a background half, which a headless session cannot stand in for",
            spec.id
        );
        // Placeholder path is non-executable so stub bypasses fail safely; entries of one bundled
        // image share one executable as in the product registry.
        let executable = placeholders.join(match &spec.source {
            ApplicationSource::Bundled { artifact } => artifact.as_str(),
            ApplicationSource::System { .. } => spec.id.as_str(),
        });
        seeddesk_atomic_file::write(&executable, b"a headless session starts no program\n")?;
        let build_id = Some(manifest.build_id.clone());
        let previous = applications.insert(
            spec.id.clone(),
            ActiveApplication {
                launcher_executable: None,
                launcher_registry_directory: None,
                cooperation_host_launcher: None,
                spec,
                executable,
                registry_directory: None,
                build_id,
                app_sandbox: None,
            },
        );
        ensure!(previous.is_none(), "{:?} is declared twice", stand_in.id);
    }
    validate_repository_catalog(&catalog).context("the stand-ins make a valid catalog")?;
    Ok((catalog, applications))
}

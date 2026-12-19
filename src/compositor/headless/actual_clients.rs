//! Explicitly owned ordinary application processes on the real broker socket.
//!
//! Recording a `StandIn` still starts nothing. A scenario separately opts in
//! by attaching one declared executable to that exact recorded launch. The
//! executable uses its normal Wayland/X11 backend, with no UI interception.
//! Only privilege/mount setup is omitted inside the test's existing seal.
//! Readiness and input consumption must come from the application; neither a
//! process, a mapped window nor a compositor roundtrip supplies them.

use super::launches::{launch_pid, HeadlessLaunch, StartedLaunch};
use super::*;
use crate::widget_inspection::{UiInventorySource, UiInventorySourceStatus};
use seeddesk_test_seal::process::{Birth, OwnedProcess, ProcessSpec, ProcessState};

/// A concrete executable whose build/package prerequisite the caller declares
/// in its Test Job. Merely having an installed program is no qualification.
pub(in crate::compositor) struct ClientProgram {
    executable: PathBuf,
    arguments: Vec<OsString>,
    environment: BTreeMap<OsString, OsString>,
}

impl ClientProgram {
    pub(in crate::compositor) fn executable(executable: PathBuf) -> Self {
        Self {
            executable,
            arguments: Vec::new(),
            environment: BTreeMap::new(),
        }
    }

    pub(in crate::compositor) fn environment_value(&self, name: &str) -> Option<&OsString> {
        self.environment.get(std::ffi::OsStr::new(name))
    }

    /// The unmodified payload produced by the application's ordinary build
    /// job, never an app test binary or a toolkit offscreen backend.
    pub(in crate::compositor) fn calculator() -> Self {
        Self::executable(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("target/seeddesk-app-targets/calculator/release/calculator"),
        )
    }

    pub(in crate::compositor) fn arg(mut self, value: impl Into<OsString>) -> Self {
        self.arguments.push(value.into());
        self
    }

    pub(in crate::compositor) fn env(
        mut self,
        name: impl Into<OsString>,
        value: impl Into<OsString>,
    ) -> Self {
        self.environment.insert(name.into(), value.into());
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::compositor) struct ClientWindow {
    pub(in crate::compositor) id: u64,
    pub(in crate::compositor) launch: u64,
    pub(in crate::compositor) connection: u64,
    /// X11 peers report a per-window process through their separate protocol;
    /// a Wayland window always carries its authenticated socket peer here.
    pub(in crate::compositor) process: Option<Birth>,
}

pub(in crate::compositor) struct OwnedClient {
    pub(in crate::compositor) process: OwnedProcess,
    launch: StartedLaunch,
    incarnation: u32,
    _guard_peer: UnixStream,
}

/// The actual application's inventory response to one owned collection. A
/// paused client leaves this pending even when all broker input has drained.
pub(in crate::compositor) struct ClientInventory {
    window: ClientWindow,
    received: mpsc::Receiver<GenerationControlResponse>,
    _reader: Arc<()>,
}

impl ClientInventory {
    pub(in crate::compositor) fn try_complete(&self) -> Option<UiInventorySource> {
        match self.received.try_recv() {
            Ok(GenerationControlResponse::Inventory { inventory, .. }) => {
                let source = inventory
                    .sources
                    .into_iter()
                    .find(|source| source.window == Some(self.window.id))
                    .expect("the exact application's inventory source");
                assert_eq!(
                    source.status,
                    UiInventorySourceStatus::Complete,
                    "client did not complete its inventory"
                );
                assert!(source.nodes_complete, "client inventory is truncated");
                Some(source)
            }
            Err(mpsc::TryRecvError::Empty) => None,
            Ok(_) => panic!("actual application inventory returned an unexpected response"),
            Err(mpsc::TryRecvError::Disconnected) => {
                panic!("actual application inventory closed without a response")
            }
        }
    }
}

impl OwnedClient {
    pub(in crate::compositor) fn release(&mut self) -> Result<()> {
        self.process
            .release()
            .context("release the owned application")
    }

    pub(in crate::compositor) fn request_inventory(
        &self,
        session: &mut HeadlessSession,
        window: ClientWindow,
    ) -> ClientInventory {
        assert!(
            self.windows(session).contains(&window),
            "inventory target is a stale or foreign window"
        );
        let (received, reader) = session.runtime.request_ui_inventory();
        ClientInventory {
            window,
            received,
            _reader: reader,
        }
    }

    pub(in crate::compositor) fn inventory(
        &mut self,
        session: &mut HeadlessSession,
        window: ClientWindow,
    ) -> UiInventorySource {
        let collection = self.request_inventory(session, window);
        let mut result = None;
        session.wait_for("the actual application's complete inventory", |_| {
            assert!(
                !self
                    .process
                    .snapshot()
                    .expect("client process evidence")
                    .complete,
                "client exited while its inventory was outstanding"
            );
            result = collection.try_complete();
            result.is_some()
        });
        result.expect("the collection completed")
    }

    /// A complete toolkit reply can still describe work in progress. Wait
    /// through fresh owned collections for the state the scenario needs,
    /// without treating input consumption as completion of background work.
    pub(in crate::compositor) fn inventory_until(
        &mut self,
        session: &mut HeadlessSession,
        window: ClientWindow,
        what: &str,
        mut ready: impl FnMut(&UiInventorySource) -> bool,
    ) -> UiInventorySource {
        let mut result = None;
        session.wait_for(what, |session| {
            let inventory = self.inventory(session, window);
            if ready(&inventory) {
                result = Some(inventory);
                true
            } else {
                false
            }
        });
        result.expect("the requested client state arrived")
    }

    /// This only proves a real buffer-backed window arrived under this exact
    /// launch. Application-specific initialization/consumption is separate.
    pub(in crate::compositor) fn windows(&self, session: &HeadlessSession) -> Vec<ClientWindow> {
        assert_eq!(
            session.incarnation, self.incarnation,
            "client belongs to another broker incarnation"
        );
        let observed = session.runtime.desktop_observation();
        session
            .runtime
            .wayland
            .windows
            .iter()
            .filter(|window| {
                window.application_instance
                    == Some(DesktopApplicationInstance::Launch {
                        serial: self.launch.serial,
                    })
                    && window.application.as_deref() == Some(self.launch.application_id.as_str())
                    && window.mapped
                    && window.shell.alive()
            })
            .map(|window| ClientWindow {
                id: window.id,
                launch: self.launch.serial,
                connection: window.client_connection,
                process: observed
                    .windows
                    .iter()
                    .find(|entry| entry.id == window.id)
                    .and_then(|entry| entry.client_process.as_ref())
                    .map(|process| Birth {
                        pid: process.pid,
                        start_ticks: process.start_ticks,
                    }),
            })
            .collect()
    }

    pub(in crate::compositor) fn await_window(
        &mut self,
        session: &mut HeadlessSession,
    ) -> ClientWindow {
        session.wait_for("the owned application's exact window", |session| {
            let state = self
                .process
                .snapshot()
                .expect("read application execution evidence");
            assert!(
                !state.complete,
                "application retired before mapping a window: {state:?}"
            );
            !self.windows(session).is_empty()
        });
        let windows = self.windows(session);
        assert_eq!(
            windows.len(),
            1,
            "the caller must select among multiple actual windows explicitly"
        );
        windows[0]
    }

    /// A terminal producer receipt, then the broker's complete canonical
    /// retirement. No assertion mistakes unmapping for process exit/reaping.
    pub(in crate::compositor) fn finish(&mut self, session: &mut HeadlessSession) -> ProcessState {
        let serial = self.launch.serial;
        session.wait_for(
            "the owned application and its broker resources to retire",
            |session| {
                let state = self
                    .process
                    .snapshot()
                    .expect("read application retirement");
                state.complete
                    && !session.runtime.application_children.iter().any(|child| {
                        child.instance == DesktopApplicationInstance::Launch { serial }
                    })
                    && !session.runtime.wayland.windows.iter().any(|window| {
                        window.application_instance
                            == Some(DesktopApplicationInstance::Launch { serial })
                    })
                    && self.launch.x_display.is_none_or(|display| {
                        !session
                            .runtime
                            .wayland
                            .xwayland
                            .iter()
                            .any(|server| server.display_number == display)
                    })
            },
        );
        self.process
            .finish()
            .expect("reap the owned application custodian")
    }
}

impl HeadlessSession {
    pub(in crate::compositor) fn launch_client(
        &mut self,
        launch: &StartedLaunch,
        program: ClientProgram,
    ) -> Result<OwnedClient> {
        if let Some(image) = &launch.image_declaration {
            image.ensure_consistent()?;
        }
        ensure!(
            self.launches()
                .iter()
                .filter_map(HeadlessLaunch::started)
                .any(|recorded| recorded == launch),
            "actual client must belong to this session's exact recorded launch"
        );
        let instance = DesktopApplicationInstance::Launch {
            serial: launch.serial,
        };
        ensure!(
            !self
                .runtime
                .application_children
                .iter()
                .any(|child| child.instance == instance),
            "recorded launch already owns a real process"
        );
        let executable = fs::symlink_metadata(&program.executable).with_context(|| {
            format!(
                "inspect declared client executable {} (build its declared prerequisite)",
                program.executable.display()
            )
        })?;
        ensure!(
            executable.is_file() && executable.permissions().mode() & 0o111 != 0,
            "declared client is not a regular executable"
        );
        let application_image = Arc::new(File::open(&program.executable)?);
        let service_relay_image = self.runtime.accepted_service_relay_image()?;
        let x_display = if launch.x_server {
            ensure!(
                launch.x_display.is_some(),
                "actual client requested X11 without HeadlessStart::x_servers"
            );
            Some(self.x_display(launch))
        } else {
            None
        };
        let runtime_directory = self
            .runtime
            .application_runtime_root
            .join(format!("actual-client-{}", launch.serial));
        fs::create_dir(&runtime_directory)?;
        fs::set_permissions(&runtime_directory, fs::Permissions::from_mode(0o700))?;
        let workspace = LaunchWorkspace::headless(runtime_directory.clone())?;
        let (guard_listener, guard_peer) = UnixStream::pair()?;
        let socket_guard =
            ApplicationSocketGuard::start(guard_listener.into(), &launch.application_id, None)?;
        // Production payloads lack a dev font fallback and require explicit runtime fonts.
        let font_directory = self
            .directory()
            .join(seeddesk_ui::text_layout::fonts::FONT_DIRECTORY);
        fs::create_dir_all(&font_directory)?;
        let font = font_directory.join(seeddesk_ui::text_layout::fonts::CJK_INSTALLED);
        if !font.exists() {
            let mut source = fs::File::open(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("crates/seeddesk-text/fonts/NotoSansCJKsc-Regular.otf"),
            )?;
            let mut copy = seeddesk_atomic_file::Replacing::create(&font)?;
            std::io::copy(&mut source, &mut copy)?;
            copy.commit_with_permissions(fs::Permissions::from_mode(0o444))?;
        }
        let mut environment = Command::new(&program.executable);
        self.runtime
            .application_session
            .harness
            .as_ref()
            .expect("headless session environment")
            .generation_environment(&mut environment);
        environment
            .envs(&launch.environment)
            .envs(&program.environment)
            .env(
                seeddesk_ui::text_layout::fonts::FONT_DIRECTORY_ENV,
                &font_directory,
            )
            .env("PATH", "/usr/bin:/bin")
            .env("LANG", "C.UTF-8")
            .env("XDG_RUNTIME_DIR", &runtime_directory)
            .env("WAYLAND_DISPLAY", self.socket())
            .env("XDG_SESSION_TYPE", "wayland");
        // Absolute Wayland socket and exact managed X display always override
        // caller values; no client can silently reach the person's session.
        if let Some(display) = x_display {
            environment.env("DISPLAY", format!(":{display}"));
        } else {
            environment.env_remove("DISPLAY");
        }
        if let Some(token) = &launch.activation_token {
            environment.env("XDG_ACTIVATION_TOKEN", token);
        }
        if self.account_relay.is_none() {
            self.account_relay = Some(AccountRelay::start(
                &self.event_loop,
                self.runtime.application_session.uid,
            )?);
        }
        let mut spec = ProcessSpec::new(program.executable, self.directory().join("home"))
            .environment(&environment);
        for argument in program.arguments {
            spec = spec.arg(argument);
        }
        let mut process = OwnedProcess::spawn_held(spec)?;
        let birth = process.supervisor();
        let launcher_image = Arc::new(File::open(format!("/proc/{}/exe", birth.pid))?);
        let custodian_executable = launcher_image.metadata()?;
        // The program has not executed. Register the exact kernel root before
        // releasing it, replacing only this launch's synthetic placement.
        self.runtime.wayland.discard_queued_application(
            Some(&launch.application_id),
            Some(launch_pid(launch.serial)),
        );
        self.runtime
            .wayland
            .queue_application(ApplicationPlacement {
                rectangle: launch.rectangle,
                application: Some(launch.application_id.clone()),
                launch_context: launch.launch_context,
                launch_pid: Some(birth.pid),
                arrival: WindowArrival::Launched,
                desktop_initiated: launch.desktop_initiated
                    && !self
                        .runtime
                        .wayland
                        .window_launch_origins
                        .contains_key(&instance),
                size: launch.size,
            });
        if let Some(display) = x_display {
            self.runtime
                .wayland
                .xwayland
                .iter_mut()
                .find(|server| server.display_number == display)
                .expect("the managed X server was retained")
                .launch_pid = Some(birth.pid);
        }
        self.runtime.application_children.push(ApplicationChild {
            output: None,
            person_chosen_path: None,
            image_declaration: launch.image_declaration.clone(),
            relay_launcher: false,
            service_context: launch.service_context.clone(),
            application_id: launch.application_id.clone(),
            instance,
            launch_context: launch.launch_context,
            clipboard_without_focus: launch.clipboard_without_focus,
            desktop_tools: launch.desktop_tools,
            registry_directory: None,
            launcher_registry_directory: None,
            cooperation_host_launcher: None,
            x_display,
            runtime_directory,
            workspace,
            session_control: Vec::new(),
            socket_guard,
            child: process.take_child().into(),
            build_id: None,
            started: crate::clock::behaviour(),
            process_start_ticks: Some(birth.start_ticks),
            launcher_image,
            application_image,
            service_relay_image,
            executable_device: custodian_executable.dev(),
            executable_inode: custodian_executable.ino(),
            half: ApplicationHalf::Window,
            sandbox: None,
            // Headless sessions record no crash incidents, so this decides nothing.
            external_repository: false,
        });
        Ok(OwnedClient {
            process,
            launch: launch.clone(),
            incarnation: self.incarnation,
            _guard_peer: guard_peer,
        })
    }
}

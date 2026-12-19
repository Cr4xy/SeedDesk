//! Genuine declared launcher, original protected bus, and kernel caller facts.
//! Unlike the lightweight private-bus fixture, the tracked launcher is the
//! compiled holder itself. Native wrapper scenarios retain a distinct payload
//! image for principal equality, never a daemon or a process custodian.

use super::bus_client::BusClient;
use super::launches::{HeadlessLaunch, StartedLaunch};
use super::private_bus::{BusCustody, StartingBusProcess};
use super::*;
use crate::dbus::{Connection, Message, Value};
use seeddesk_core::service_principal::{DelegatedProcessIdentity, DesktopServicePrincipal};
use std::os::unix::process::CommandExt;

pub(super) const PROBE: &str = "org.seeddesk.HeadlessRelay";
pub(super) const UNREGISTERED_PROBE: &str = "org.seeddesk.HeadlessUnregisteredRelay";

/// Owns the actual launcher. The control socket carries only bus traffic;
/// its sender is an actual child with the expected payload image, or a
/// deliberately different-image descendant of the admitted holder.
pub(super) struct TrustedLauncher {
    client: BusClient,
    _control: crate::socket_end::EndOnDrop<UnixStream>,
    end: seeddesk_wait::Process,
    _launcher: BusCustody,
    // Keep the inert notification listener neutral until the launch retires.
    _guard_peer: crate::socket_end::EndOnDrop<UnixStream>,
    pub(super) process: u32,
    pub(super) caller: DelegatedProcessIdentity,
    pub(super) unique_name: String,
    pub(super) socket: PathBuf,
}

impl Drop for TrustedLauncher {
    fn drop(&mut self) {
        crate::socket_end::end_socket(&*self._control);
        let guard = seeddesk_test_seal::hang_guard::deadline(HANG_GUARD);
        while !self.end.ended().unwrap_or(false) {
            if seeddesk_test_seal::hang_guard::passed(guard) {
                if std::thread::panicking() {
                    eprintln!("genuine holder did not retire its private bus");
                    return;
                }
                panic!("genuine holder did not retire its private bus");
            }
            std::thread::yield_now();
        }
    }
}

impl TrustedLauncher {
    pub(super) fn client(&mut self) -> &mut BusClient {
        &mut self.client
    }

    pub(super) fn begin_probe(&mut self, body: &[u8]) -> u32 {
        self.client.begin_call(
            Message::call(PROBE, "/org/seeddesk/HeadlessRelay", PROBE, "Call")
                .with_body(vec![Value::Bytes(body.to_vec())]),
        )
    }

    pub(super) fn begin_direct(&mut self, body: &[u8]) -> u32 {
        self.client.begin_call(
            Message::call(
                "org.seeddesk.HeadlessClient",
                "/org/seeddesk/HeadlessClient",
                "org.seeddesk.HeadlessClient",
                "ServiceCall",
            )
            .with_body(vec![Value::Bytes(body.to_vec())]),
        )
    }

    fn begin_root_registration(&mut self) -> u32 {
        self.client.begin_call(Message::call(
            "org.seeddesk.HeadlessClient",
            "/org/seeddesk/HeadlessClient",
            "org.seeddesk.HeadlessClient",
            "RegisterRelay",
        ))
    }

    fn begin_root_delegated(&mut self, body: &[u8]) -> u32 {
        self.client.begin_call(
            Message::call(
                "org.seeddesk.HeadlessClient",
                "/org/seeddesk/HeadlessClient",
                "org.seeddesk.HeadlessClient",
                "DelegatedServiceCall",
            )
            .with_body(vec![Value::Bytes(body.to_vec())]),
        )
    }
}

fn xml(path: &Path) -> String {
    path.to_str()
        .unwrap()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

impl HeadlessSession {
    /// Record a normal request to launch one of this session's declared apps.
    /// Its accepted manifest, rather than the fixture, grants the holder role.
    pub(super) fn launch_service_application(
        &mut self,
        application: &str,
        parameters: BTreeMap<String, Vec<u8>>,
    ) -> StartedLaunch {
        let before = self.launches().len();
        self.runtime
            .spawn_application_with_executable(
                application.to_owned(),
                LaunchPlacement {
                    rectangle: Rect {
                        x: 0,
                        y: 0,
                        width: 640,
                        height: 480,
                    },
                    size: LaunchSize::Program,
                    desktop_initiated: true,
                    person_input: false,
                },
                parameters,
                crate::desktop_protocol::LaunchActivationTarget::RegisteredApplication,
                crate::desktop_protocol::LaunchActivationSource::Desktop,
                0,
                BTreeMap::new(),
                false,
                false,
                None,
                None,
                Vec::new(),
            )
            .unwrap();
        self.launches()[before].started().unwrap().clone()
    }

    pub(super) fn take_service_authentication(
        &mut self,
    ) -> Vec<super::super::service_principals::ServiceAuthenticationObservation> {
        std::mem::take(&mut self.runtime.service_principal_relays.observations)
    }

    pub(super) fn trusted_launcher(&mut self, launch: &StartedLaunch) -> TrustedLauncher {
        self.try_trusted_launcher(launch, false, false)
            .unwrap_or_else(|error| panic!("start genuine launcher: {error:#}"))
    }

    /// A descendant with a different executable inode must keep ephemeral
    /// identity, even when its bus and helper are the registered launch's.
    pub(super) fn trusted_launcher_with_other_client(
        &mut self,
        launch: &StartedLaunch,
    ) -> TrustedLauncher {
        self.try_trusted_launcher(launch, true, false)
            .unwrap_or_else(|error| panic!("start other-image caller: {error:#}"))
    }

    fn trusted_root_launcher(&mut self, launch: &StartedLaunch) -> TrustedLauncher {
        self.try_trusted_launcher(launch, false, true)
            .unwrap_or_else(|error| panic!("start controlled launcher root: {error:#}"))
    }

    fn try_trusted_launcher(
        &mut self,
        launch: &StartedLaunch,
        other_image: bool,
        root_relay: bool,
    ) -> Result<TrustedLauncher> {
        ensure!(
            self.launches()
                .iter()
                .filter_map(HeadlessLaunch::started)
                .any(|entry| entry == launch),
            "launcher requires a recorded launch"
        );
        let instance = DesktopApplicationInstance::Launch {
            serial: launch.serial,
        };
        ensure!(
            !self
                .runtime
                .application_children
                .iter()
                .any(|entry| entry.instance == instance),
            "launch already owns a process"
        );
        let generation = generation_executable()?;
        ensure!(
            matches!(
                &self.runtime.application_registry.applications.get(&launch.application_id)
                    .context("launcher application is not registered")?.spec.launch_source(),
                crate::desktop_protocol::ApplicationSource::Bundled { artifact }
                    if artifact == "session-bus-holder"
            ),
            "fixture requires the generation's actual bundled holder artifact"
        );
        let holder = generation.with_file_name("seeddesk-session-bus-holder");
        ensure!(
            holder.is_file(),
            "desktop-all-features did not publish the fault holder executable"
        );
        let directory = self
            .runtime
            .application_runtime_root
            .join(format!("trusted-launch-{}", launch.serial));
        fs::create_dir(&directory)?;
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))?;
        let wrapped = self.runtime.application_registry.applications[&launch.application_id]
            .spec
            .launcher
            .is_some();
        let native_image = if wrapped {
            let image = directory.join("native-application");
            fs::copy(&holder, &image)?;
            Some(image)
        } else {
            None
        };
        let prepared = self.runtime.prepare_headless_launcher(
            launch,
            holder.clone(),
            native_image.clone(),
            LaunchWorkspace::headless(directory.clone())?,
        )?;
        let client_image = if other_image {
            let image = directory.join("other-client");
            fs::copy(&holder, &image)?;
            image
        } else {
            native_image.unwrap_or_else(|| holder.clone())
        };
        let services = directory.join("services");
        fs::create_dir(&services)?;
        seeddesk_atomic_file::write(
            services.join(format!("{PROBE}.service")),
            format!(
                "[D-BUS Service]\nName={PROBE}\nExec=\"{}\" --seeddesk-headless-service-relay\n",
                generation
                    .to_str()
                    .context("fixture executable is not UTF-8")?
                    .replace('\\', "\\\\")
                    .replace('"', "\\\""),
            ),
        )?;
        seeddesk_atomic_file::write(
            services.join(format!("{UNREGISTERED_PROBE}.service")),
            format!(
                "[D-BUS Service]\nName={UNREGISTERED_PROBE}\nExec=\"{}\" --seeddesk-headless-unregistered-relay\n",
                generation.to_str().context("fixture executable is not UTF-8")?
                    .replace('\\', "\\\\").replace('"', "\\\""),
            ),
        )?;
        let uid = self.runtime.application_session.uid;
        let original = PathBuf::from(format!(
            "/run/user/{uid}/seeddesk/accepted-services/bus.conf"
        ));
        ensure!(
            original.is_file(),
            "generation published no private bus configuration"
        );
        let configuration = directory.join("bus.conf");
        seeddesk_atomic_file::write(
            &configuration,
            format!(
                "<busconfig><servicedir>{}</servicedir><include>{}</include></busconfig>\n",
                xml(&services),
                xml(&original)
            ),
        )?;
        if self.account_relay.is_none() {
            self.account_relay = Some(AccountRelay::start(&self.event_loop, uid)?);
        }
        let control_path = self
            .directory()
            .join(format!("trusted-control-{}", launch.serial));
        let control_listener = UnixListener::bind(&control_path)?;
        control_listener.set_nonblocking(true)?;
        let (broker_admission, child_admission) = UnixStream::pair()?;
        let broker_admission = crate::socket_end::EndOnDrop::new(broker_admission);
        let mut command = Command::new(&holder);
        command.env_clear();
        self.harness().generation_environment(&mut command);
        command
            .envs(&launch.environment)
            // Disable application cooperation because these tests run without a fixed-spawner
            // cooperation host.
            .env(
                seeddesk_core::application_cooperation::DISABLED_ENVIRONMENT,
                "1",
            )
            .env("PATH", "/usr/bin:/bin")
            .env("LANG", "C.UTF-8")
            .env("XDG_RUNTIME_DIR", &directory)
            .env("WAYLAND_DISPLAY", self.socket())
            .env(
                seeddesk_core::session_control::NOTIFY_SOCKET_ENV,
                self.runtime
                    .application_session
                    .layout
                    .runtime_directory()
                    .join(seeddesk_core::session_control::NOTIFY_SOCKET_NAME),
            )
            .arg(format!("--config-file={}", configuration.display()))
            .arg(format!("--socket-directory={}", directory.display()))
            .arg("--")
            .arg(if root_relay {
                Path::new("/proc/self/exe")
            } else {
                &client_image
            })
            .arg(if root_relay {
                "--seeddesk-headless-root-bus-client"
            } else {
                "--seeddesk-headless-bus-client"
            })
            .arg(&control_path);
        // The admission socket at its slot, as the spawner hands it to an
        // accepted launcher.
        let mut holder = crate::spawner::ChildCommand::from_command(&command);
        holder
            .env(
                seeddesk_core::service_principal::SERVICE_LAUNCH_ADMISSION_ENV,
                crate::spawner::ChildValue::number(crate::spawner::Slot::SERVICE_LAUNCH_ADMISSION),
            )
            .inherit(
                child_admission.as_fd(),
                crate::spawner::Slot::SERVICE_LAUNCH_ADMISSION,
            );
        let mut starting = holder.prepare()?;
        starting
            .command()
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .process_group(0);
        let mut starting = StartingBusProcess::start(starting)?;
        drop((holder, command));
        drop(child_admission);
        starting.reserve_group()?;
        let process = starting.child().id();
        let end = seeddesk_wait::Process::of_child(starting.child())?;
        let admission = prepared.bind(broker_admission.into_inner(), starting.child())?;
        let (guard_listener, guard_peer) = UnixStream::pair()?;
        let socket_guard =
            ApplicationSocketGuard::start(guard_listener.into(), &launch.application_id, None)?;
        let (child, launcher_custody) = starting.transfer();
        let started = StartedApplication {
            admission: Some(admission),
            child: child.into(),
            socket_guard,
            output: None,
        };
        let completed = std::rc::Rc::new(std::cell::RefCell::new(None));
        let receipt = completed.clone();
        let (sender, _) = self.hold_launch_completion(None, move |runtime, started| {
            receipt.replace(Some(prepared.complete(runtime, started)));
        })?;
        self.runtime.wayland.discard_queued_application(
            Some(&launch.application_id),
            Some(launches::launch_pid(launch.serial)),
        );
        sender
            .send((BrokerLaunchSlot::claim()?, started))
            .map_err(|_| anyhow!("launch completion disappeared"))?;
        self.settle();
        completed
            .borrow_mut()
            .take()
            .context("launcher completion was not admitted")??;
        let mut accepted = None;
        self.wait_for(
            "genuine holder's controlled application",
            |_| match control_listener.accept() {
                Ok((stream, _)) => {
                    accepted = Some(stream);
                    true
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    assert!(
                        !end.ended().unwrap(),
                        "genuine holder exited before starting its controlled application"
                    );
                    false
                }
                Err(error) => panic!("accept genuine client: {error}"),
            },
        );
        let stream = accepted.unwrap();
        let control = crate::socket_end::EndOnDrop::new(stream.try_clone()?);
        let mut client = BusClient::over_connection(Connection::from_peer(stream)?);
        let mut ready = None;
        self.wait_for("genuine client's bus handshake receipt", |_| {
            ready = client
                .take_signals(|signal| signal.is("org.seeddesk.HeadlessClient", "Ready"))
                .pop();
            ready.is_some()
        });
        let ready = ready.unwrap();
        let [Value::Uint32(pid), Value::Str(unique_name), Value::Str(socket)] =
            ready.body.as_slice()
        else {
            bail!("malformed genuine client receipt");
        };
        let caller = DelegatedProcessIdentity {
            pid: *pid,
            start_ticks: process_start_ticks(*pid)?,
        };
        client.remote_unique_name(unique_name.clone());
        Ok(TrustedLauncher {
            client,
            _control: control,
            end,
            _launcher: launcher_custody,
            _guard_peer: crate::socket_end::EndOnDrop::new(guard_peer),
            process,
            caller,
            unique_name: unique_name.clone(),
            socket: socket.into(),
        })
    }
}

#[test]
fn service_principal_genuine_launcher_admission_and_authenticated_bus_caller() {
    seeddesk_test_seal::seal_test!();
    genuine_launcher_principal_scenario(false);
}

#[test]
fn service_principal_native_wrapper_retains_app_image_and_relay_across_reload() {
    seeddesk_test_seal::seal_test!();
    genuine_launcher_principal_scenario(true);
}

#[test]
fn service_principal_original_launcher_delegates_and_reregisters_across_reload() {
    seeddesk_test_seal::seal_test!();
    let application_id = "file-opener";
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 800, 600)])
            .application(launches::StandIn::generation(application_id))
            .capture_logs(),
    );
    let parameters = session.runtime.application_registry.applications[application_id]
        .spec
        .arguments
        .iter()
        .filter_map(|value| match value {
            crate::desktop_protocol::ApplicationValue::LaunchParameter { name, .. } => {
                Some((name.clone(), b"/tmp/probe".to_vec()))
            }
            _ => None,
        })
        .collect();
    let launch = session.launch_service_application(application_id, parameters);
    let mut launcher = session.trusted_root_launcher(&launch);
    assert_eq!(launcher.process, launcher.caller.pid);
    let original_name = launcher.unique_name.clone();
    let original_caller = launcher.caller;
    let body = br#"{"service":"headless-original-launcher-probe"}"#;
    let mut accepted_generation = session.generation_process_id();
    for stage in 0..3 {
        if stage == 1 {
            let candidate = session.stage_generation(generations::Bundle {
                desktop: "original launcher relay replacement",
                applications: "",
            });
            session.select_canonical(&candidate);
            session.press_reload();
            assert_eq!(session.runtime.active_generation.candidate_id, candidate);
            let replacement = session.generation_process_id();
            assert_ne!(replacement, accepted_generation);
            accepted_generation = replacement;
        } else if stage == 2 {
            let candidate = session.stage_generation(generations::Bundle {
                desktop: "rejected original launcher relay replacement",
                applications: "",
            });
            session.damage_bundle(&candidate, "seeddesk-desktop");
            let failures = session.logged("desktop_reload_failed").len();
            session.select_canonical(&candidate);
            session.press_reload();
            assert_eq!(session.logged("desktop_reload_failed").len(), failures + 1);
            assert_eq!(session.generation_process_id(), accepted_generation);
        }
        let serial = launcher.begin_root_registration();
        let mut answer = None;
        session.wait_for("the same original launcher's registration receipt", |_| {
            answer = launcher.client().poll_reply(serial);
            answer.is_some()
        });
        assert_eq!(answer.unwrap().unwrap().body, vec![Value::Bool(true)]);
        session.take_service_authentication();
        let serial = launcher.begin_root_delegated(body);
        session.wait_for("the original launcher delegated call", |_| {
            launcher
                .client()
                .poll_reply(serial)
                .map(|reply| reply.unwrap())
                .is_some()
        });
        let observed = session
            .take_service_authentication()
            .into_iter()
            .find(|entry| entry.body == body)
            .expect("root packet reached the real broker admission classifier");
        assert!(observed.authenticated_relay, "{observed:?}");
        assert!(
            observed.authenticated_image.is_none(),
            "a registered principal without an image declaration grants no image fact"
        );
        assert_eq!(observed.origin.peer.pid, launcher.process);
        let delegated = observed.origin.delegated.as_ref().unwrap();
        assert_eq!(delegated.pid, original_caller.pid);
        assert_eq!(delegated.start_ticks, original_caller.start_ticks);
        assert_eq!(
            observed.principal,
            Some(DesktopServicePrincipal::Registered {
                application_id: application_id.to_owned(),
            }),
        );
        assert_eq!(
            observed.instance,
            DesktopApplicationInstance::Launch {
                serial: launch.serial
            },
        );
        assert_eq!(launcher.unique_name, original_name);
        assert!(!launcher.end.ended().unwrap());
    }
}

fn genuine_launcher_principal_scenario(native: bool) {
    let application_id = if native { "settings" } else { "file-opener" };
    let stand_in = if native {
        launches::StandIn::settings()
    } else {
        launches::StandIn::generation(application_id)
    };
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 800, 600)])
            .application(stand_in)
            .capture_logs(),
    );
    let application = session.runtime.application_registry.applications[application_id]
        .spec
        .clone();
    let parameters = application
        .arguments
        .iter()
        .filter_map(|value| match value {
            crate::desktop_protocol::ApplicationValue::LaunchParameter { name, .. } => {
                Some((name.clone(), b"/tmp/probe".to_vec()))
            }
            _ => None,
        })
        .collect();
    let launch = session.launch_service_application(application_id, parameters);
    let mut launcher = session.trusted_launcher(&launch);
    // Activate the portal so the account-mode publisher registers the broker endpoint.
    let serial = launcher.client().begin_call(
        Message::call(
            "org.freedesktop.portal.Desktop",
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.DBus.Properties",
            "Get",
        )
        .with_body(vec![
            Value::Str("org.freedesktop.portal.Camera".into()),
            Value::Str("version".into()),
        ]),
    );
    let mut version = None;
    session.wait_for("the real activated portal's Camera version", |_| {
        version = launcher.client().poll_reply(serial);
        version.is_some()
    });
    assert_eq!(
        version.unwrap().unwrap().body,
        vec![Value::Variant(Box::new(Value::Uint32(
            seeddesk_core::camera_portal::CAMERA_VERSION,
        )))],
    );
    // A genuine current-image helper in the correct original daemon domain
    // still has no authority until its strict registration was accepted.
    let early = br#"{"service":"headless-unregistered-principal-probe"}"#;
    for accepted in [false, true] {
        if accepted {
            let serial = launcher.client().begin_call(Message::call(
                UNREGISTERED_PROBE,
                "/org/seeddesk/HeadlessRelay",
                UNREGISTERED_PROBE,
                "Register",
            ));
            let mut answer = None;
            session.wait_for("the exact helper registration acknowledgement", |_| {
                answer = launcher.client().poll_reply(serial);
                answer.is_some()
            });
            assert_eq!(answer.unwrap().unwrap().body, vec![Value::Bool(true)]);
        }
        session.take_service_authentication();
        let serial = launcher.client().begin_call(
            Message::call(
                UNREGISTERED_PROBE,
                "/org/seeddesk/HeadlessRelay",
                UNREGISTERED_PROBE,
                "Call",
            )
            .with_body(vec![Value::Bytes(early.to_vec())]),
        );
        session.wait_for("a protected call around registration acceptance", |_| {
            launcher
                .client()
                .poll_reply(serial)
                .map(|reply| reply.unwrap())
                .is_some()
        });
        let observed = session
            .take_service_authentication()
            .into_iter()
            .find(|entry| entry.body == early)
            .unwrap();
        assert_eq!(observed.authenticated_relay, accepted, "{observed:?}");
        assert_eq!(observed.principal.is_some(), accepted, "{observed:?}");
        assert_eq!(
            observed.instance,
            DesktopApplicationInstance::Launch {
                serial: launch.serial
            }
        );
        assert_eq!(
            observed.origin.delegated.as_ref().unwrap().pid,
            launcher.caller.pid
        );
    }
    let admitted = session
        .runtime
        .application_children
        .iter()
        .find(|entry| entry.child.id() == launcher.process)
        .unwrap();
    let actual = fs::metadata(format!("/proc/{}/exe", launcher.process)).unwrap();
    assert!(admitted.relay_launcher);
    assert_eq!(
        (admitted.executable_device, admitted.executable_inode),
        (actual.dev(), actual.ino())
    );
    let expected = fs::metadata(format!("/proc/{}/exe", launcher.caller.pid)).unwrap();
    let retained = admitted.application_image.metadata().unwrap();
    assert_eq!(
        (retained.dev(), retained.ino()),
        (expected.dev(), expected.ino())
    );
    assert_eq!(
        (retained.dev(), retained.ino()) != (actual.dev(), actual.ino()),
        native
    );
    assert_eq!(
        session
            .runtime
            .application_identity_for_process(launcher.caller.pid)
            .unwrap()
            .instance,
        DesktopApplicationInstance::Launch {
            serial: launch.serial
        }
    );
    session.take_service_authentication();
    let body = br#"{"service":"headless-principal-probe","application_id":"spoofed.application"}"#;
    let serial = launcher.begin_probe(body);
    let mut reply = None;
    session.wait_for("birth-authenticated service probe", |_| {
        reply = launcher.client().poll_reply(serial);
        reply.is_some()
    });
    reply.unwrap().unwrap();
    let observations = session.take_service_authentication();
    let observed = observations
        .iter()
        .find(|entry| entry.body == body)
        .expect("real packet reached broker admission");
    assert_eq!(observed.application_id, launch.application_id);
    assert_eq!(
        observed.instance,
        DesktopApplicationInstance::Launch {
            serial: launch.serial
        }
    );
    assert!(observed.authenticated_relay, "{observed:?}");
    assert_eq!(
        observed.principal,
        Some(DesktopServicePrincipal::Registered {
            application_id: launch.application_id.clone()
        })
    );
    let registered_helper = observed.origin.peer.pid;
    assert_eq!(
        observed.origin.delegated.as_ref().unwrap().pid,
        launcher.caller.pid
    );
    assert_eq!(
        observed.origin.delegated.as_ref().unwrap().start_ticks,
        launcher.caller.start_ticks
    );
    assert!(launcher.unique_name.starts_with(':'));
    assert!(fs::metadata(&launcher.socket)
        .unwrap()
        .file_type()
        .is_socket());
    let direct = br#"{"service":"headless-principal-direct"}"#;
    let serial = launcher.begin_direct(direct);
    session.wait_for("a direct same-image native caller", |_| {
        launcher
            .client()
            .poll_reply(serial)
            .map(|reply| reply.unwrap())
            .is_some()
    });
    let observed = session
        .take_service_authentication()
        .into_iter()
        .find(|entry| entry.body == direct)
        .unwrap();
    assert!(!observed.authenticated_relay);
    assert!(observed.principal.is_some());

    let second = session.launch_service_application(application_id, launch.parameters.clone());
    let mut other = session.trusted_launcher_with_other_client(&second);
    assert_ne!(launcher.process, other.process);
    let serial = other.begin_probe(body);
    session.wait_for("a different executable on its own launch's bus", |_| {
        other
            .client()
            .poll_reply(serial)
            .map(|reply| reply.unwrap())
            .is_some()
    });
    let observed = session
        .take_service_authentication()
        .into_iter()
        .find(|entry| entry.body == body)
        .unwrap();
    assert!(observed.authenticated_relay);
    assert!(observed.principal.is_none());
    assert_eq!(
        observed.instance,
        DesktopApplicationInstance::Launch {
            serial: second.serial
        }
    );
    let other_helper = observed.origin.peer.pid;

    let old_generation = session.generation_process_id();
    let candidate = session.stage_generation(generations::Bundle {
        desktop: "genuine principal relay replacement",
        applications: "",
    });
    session.select_canonical(&candidate);
    session.press_reload();
    assert_eq!(session.runtime.active_generation.candidate_id, candidate);
    let accepted_generation = session.generation_process_id();
    assert_ne!(old_generation, accepted_generation);
    let old_image = fs::metadata(format!("/proc/{registered_helper}/exe")).unwrap();
    let new_image = fs::metadata(format!("/proc/{accepted_generation}/exe")).unwrap();
    assert_ne!(
        (old_image.dev(), old_image.ino()),
        (new_image.dev(), new_image.ino())
    );

    for rejected in [false, true] {
        if rejected {
            let damaged = session.stage_generation(generations::Bundle {
                desktop: "rejected genuine principal relay replacement",
                applications: "",
            });
            session.damage_bundle(&damaged, "seeddesk-desktop");
            let failures = session.logged("desktop_reload_failed").len();
            session.select_canonical(&damaged);
            session.press_reload();
            assert_eq!(session.logged("desktop_reload_failed").len(), failures + 1);
            assert_eq!(session.generation_process_id(), accepted_generation);
            assert_eq!(session.runtime.active_generation.candidate_id, candidate);
        }
        for (fixture, serial, helper, principal) in [
            (
                &mut launcher,
                launch.serial,
                registered_helper,
                Some(DesktopServicePrincipal::Registered {
                    application_id: launch.application_id.clone(),
                }),
            ),
            (&mut other, second.serial, other_helper, None),
        ] {
            session.take_service_authentication();
            let call = fixture.begin_probe(body);
            session.wait_for("the retained genuine relay after replacement", |_| {
                fixture
                    .client()
                    .poll_reply(call)
                    .map(|reply| reply.unwrap())
                    .is_some()
            });
            let observed = session
                .take_service_authentication()
                .into_iter()
                .find(|entry| entry.body == body)
                .unwrap();
            assert_eq!(observed.origin.peer.pid, helper);
            assert_eq!(
                observed.origin.delegated.as_ref().unwrap().pid,
                fixture.caller.pid
            );
            assert_eq!(
                observed.instance,
                DesktopApplicationInstance::Launch { serial }
            );
            assert!(observed.authenticated_relay, "{observed:?}");
            assert_eq!(observed.principal, principal);
        }
    }
}

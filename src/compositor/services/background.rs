use super::*;

impl Runtime {
    /// Generic bounded, noninteractive launch reporting completion on a later turn; the broker
    /// enforces only identity, bounds, and lifecycle, leaving media semantics in the generation's
    /// declared executable and closed arg list.
    pub(super) fn start_background_job(
        &mut self,
        job: u64,
        application_id: String,
        parameters: BTreeMap<String, Vec<u8>>,
        timeout_millis: u64,
    ) -> Result<()> {
        validate_background_job_timeout(timeout_millis)
            .context("the generation asked for an invalid background-job timeout")?;
        if self
            .background_jobs
            .iter()
            .any(|running| running.job == job)
        {
            bail!("background job {job} is already running");
        }
        if self.background_jobs.len() >= MAX_BACKGROUND_JOBS {
            bail!("the broker runs at most {MAX_BACKGROUND_JOBS} background jobs at once");
        }
        let application = self
            .application_registry
            .applications
            .get(&application_id)
            .with_context(|| {
                format!(
                    "active generation asked to run undeclared background application {application_id:?}"
                )
            })?
            .clone();
        validate_launch_parameters(&application.spec, &parameters)?;

        let serial = self.next_application_runtime;
        self.next_application_runtime = self.next_application_runtime.saturating_add(1);

        let cancel = Arc::new(seeddesk_wait::Flag::new()?);
        let worker_cancel = cancel.clone();
        let registry_application = application_id.clone();
        self.start_cancellable_remote_helper(serial, application, parameters, ApplicationStart {
                admission: None,
                retained_control: None,
                program_image: None,
                required_executable: None, half: ApplicationHalf::Window,
                standard_input: crate::spawner::Stream::Null, standard_output: None,
                activation_token: None,
            }, cancel.clone(), Vec::new(), move |runtime, result| {
                let result = (|| -> Result<()> {
                    let mut helper = result?;
                    ensure!(!worker_cancel.is_raised() && runtime.running.load(Ordering::Acquire), "background job cancelled before program startup");
                    let index = runtime.background_jobs.iter().position(|running| running.job == job).context("background job retired before startup")?;
                    let sandbox_guard = helper
                        .take_sandbox()
                        .map(application_sandbox::PreparedAppSandbox::into_guard);
                    let (runtime_directory, _, started) = runtime.adopt_remote_helper(helper);
                    let pending = PendingBackgroundJob { child: Some(started.child), socket_guard: Some(started.socket_guard), runtime_directory: Some(runtime_directory), _sandbox_guard: sandbox_guard };
                    let finished = runtime.background_job_completion_sender.clone();
                    let worker = seeddesk_wait::spawn(thread::Builder::new().name(format!("seeddesk-job-{job}")),
                        move || run_background_job(job, pending, Duration::from_millis(timeout_millis), &worker_cancel, &finished))?;
                    runtime.background_jobs[index].worker = Some(worker);
                    info!(event = "background_job_started", job, application_id = %registry_application, application_session = %runtime.application_session.run_id, timeout_millis);
                    Ok(())
                })();
                if let Err(error) = result {
                    warn!(event = "background_job_start_failed", job, error = %format_args!("{error:#}"));
                    runtime.finish_background_job(FinishedBackgroundJob { job, outcome: BackgroundJobOutcome::Failed });
                }
            })?;
        self.background_jobs.push(BackgroundJob {
            job,
            application_id,
            cancel,
            worker: None,
        });
        Ok(())
    }

    /// The moment a background half that ended may next be started again,
    /// for the session loop to wake at.
    pub(super) fn background_half_deadline(&self) -> Option<Instant> {
        if !self.desktop_restored || self.wayland.desktop_error.is_some() {
            return None;
        }
        self.application_registry
            .applications
            .values()
            .filter(|application| application.spec.background.is_some())
            .filter(|application| !self.background_half_awaits_current_build(&application.spec.id))
            .filter_map(|application| self.background_halves.get(&application.spec.id))
            .filter_map(BackgroundHalfHistory::next_start)
            .min()
    }

    /// Holds launching a background half until the guardian confirms an asset-repo build matches
    /// this SeedDesk build (avoiding tight crash loops on stale builds); already-running halves are
    /// left alone.
    pub(super) fn background_half_awaits_current_build(&self, application_id: &str) -> bool {
        self.application_registry
            .user_layer
            .laid
            .contains(application_id)
            && self.user_applications.awaits_current_build(application_id)
    }

    /// Maintains one process per declared background half for the session lifetime, starting once
    /// desktop restore completes (so child exits can be reported) and keeping running halves across
    /// registry updates until exit except when their asset repository is removed
    /// (stop_withheld_background_halves).
    pub(super) fn maintain_background_halves(&mut self) {
        if !self.desktop_restored || self.wayland.desktop_error.is_some() {
            return;
        }
        // Every turn of the loop asks this, so it answers without allocating
        // in the case it is in nearly always: every declared half standing,
        // and nothing to start.
        let now = crate::clock::behaviour();
        let due = self
            .application_registry
            .applications
            .values()
            .filter(|application| application.spec.background.is_some())
            .filter(|application| {
                self.background_halves
                    .get(&application.spec.id)
                    .is_none_or(|history| history.due(now))
            })
            .filter(|application| !self.background_half_awaits_current_build(&application.spec.id))
            .map(|application| application.spec.id.clone())
            .collect::<Vec<_>>();
        for application_id in due {
            let started = self.start_background_half(&application_id);
            // Which asset repository it came from, so removing that
            // repository ends it (`stop_withheld_background_halves`).
            let repository = self
                .application_registry
                .user_layer
                .laid
                .contains(&application_id)
                .then(|| self.user_applications.entries.get(&application_id))
                .flatten()
                .and_then(|entry| entry.application.repository.clone());
            let history = self
                .background_halves
                .entry(application_id.clone())
                .or_insert_with(|| BackgroundHalfHistory::started(now));
            history.started = now;
            history.repository = repository;
            match started {
                Ok(pid) => {
                    history.running = true;
                    let Some(pid) = pid else { continue };
                    info!(
                        event = "background_half_started",
                        %application_id,
                        pid,
                        "it measures or watches whatever it is for until this session ends"
                    );
                }
                Err(error) => {
                    let next = history.could_not_start();
                    error!(
                        event = "background_half_start_failed",
                        %application_id,
                        error = %format_args!("{error:#}"),
                        give_up = matches!(next, BackgroundHalfNext::Stop(_)),
                        "the session, its windows and every other application remain"
                    );
                }
            }
        }
    }

    /// Launches with the same executable, cwd, env, and private fs namespace as the app's window
    /// (using background-half args) and tracks it in application_children for uniform reaping and
    /// cleanup.
    fn start_background_half(&mut self, application_id: &str) -> Result<Option<u32>> {
        let _span = performance::span(Phase::ApplicationSpawn);
        let application = self
            .application_registry
            .applications
            .get(application_id)
            .with_context(|| {
                format!("start the background half of unregistered application {application_id:?}")
            })?
            .clone();
        if application.spec.background.is_none() {
            bail!("application {application_id:?} declares no background half");
        }
        let app_hid = application
            .app_sandbox
            .as_ref()
            .filter(|sandbox| sandbox.is_confined())
            .map(application_sandbox::ApplicationSandboxMetadata::hid_devices)
            .unwrap_or_default();
        if !app_hid.is_empty() {
            let allowed = self.effective_session_hid_devices(&app_hid);
            self.hid_access.refresh_before_launch(&allowed);
        }
        let service_relay_image = self.accepted_service_relay_image()?;
        let ApplicationExecutableIdentities {
            launcher_image,
            application_image,
            launcher: (executable_device, executable_inode),
        } = active_application_executable_identity(&application)?;
        let relay_launcher = crate::desktop_protocol::is_service_relay_launcher(
            &self.wayland.desktop.manifest,
            &application.spec,
        );
        let serial = self.next_application_runtime;
        self.next_application_runtime = self.next_application_runtime.saturating_add(1);

        let application_id = application_id.to_owned();
        let completion_id = application_id.clone();
        let registry_directory = application.registry_directory.clone();
        let launcher_registry_directory = application.launcher_registry_directory.clone();
        let cooperation_host_launcher = relay_launcher
            .then_some(application.cooperation_host_launcher.clone())
            .flatten();
        let build_id = application.build_id.clone();
        let external_repository = application.is_from_external_repository();
        self.start_remote_helper(serial, application, BTreeMap::new(),
            ApplicationStart::background_half(
                relay_launcher.then_some(DesktopApplicationInstance::Launch { serial }),
            ), move |runtime, result| {
                let result = (|| -> Result<u32> {
                    let mut helper = result?;
                    ensure!(runtime.running.load(Ordering::Acquire), "session ended before background half startup");
                    let sandbox = helper
                        .take_sandbox()
                        .map(application_sandbox::PreparedAppSandbox::into_running);
                    let (runtime_directory, workspace, started) = runtime.adopt_remote_helper(helper);
                    let pid = started.child.id();
                    let admission = started.admission;
                    runtime.application_children.push(ApplicationChild {
                        output: started.output,
                        person_chosen_path: None,
                        image_declaration: None,
                        relay_launcher,
                        service_context: BTreeMap::new(), application_id: completion_id.clone(),
                        instance: DesktopApplicationInstance::Launch { serial }, launch_context: 0,
                        clipboard_without_focus: false,
                        desktop_tools: false,
                        registry_directory, launcher_registry_directory, cooperation_host_launcher,
                        x_display: None, runtime_directory, workspace,
                        session_control: Vec::new(), socket_guard: started.socket_guard,
                        child: started.child, build_id, started: crate::clock::behaviour(),
                        process_start_ticks: process_start_ticks(pid).ok(), executable_device,
                        launcher_image, application_image, service_relay_image,
                        executable_inode, half: ApplicationHalf::Background,
                        sandbox, external_repository,
                    });
                    if let Some(admission) = admission { admission.release(runtime.application_children.last().unwrap())?; }
                    Ok(pid)
                })();
                let history = runtime.background_halves.entry(completion_id.clone())
                    .or_insert_with(|| BackgroundHalfHistory::started(crate::clock::behaviour()));
                match result {
                    Ok(pid) => {
                        history.started = crate::clock::behaviour(); history.running = true;
                        info!(event = "background_half_started", application_id = %completion_id, pid,
                            "it measures or watches whatever it is for until this session ends");
                    }
                    Err(error) => {
                        let next = history.could_not_start();
                        error!(event = "background_half_start_failed", application_id = %completion_id,
                            error = %format_args!("{error:#}"), give_up = matches!(next, BackgroundHalfNext::Stop(_)),
                            "the session, its windows and every other application remain");
                    }
                }
            })?;
        Ok(None)
    }

    /// Sandbox /dev is static after launch, so running background halves must be restarted to see
    /// hotplugged HID nodes.
    pub(super) fn replace_background_halves_with_changed_hid_devices(&mut self) {
        let granted = self.hid_access.granted_nodes().snapshot();
        for child in &self.application_children {
            if child.half != ApplicationHalf::Background {
                continue;
            }
            let Some(sandbox) = child.sandbox.as_ref() else {
                continue;
            };
            if sandbox.hid_devices.is_empty() {
                continue;
            }
            let Some(history) = self.background_halves.get_mut(&child.application_id) else {
                continue;
            };
            if !history.running || history.stopping || history.replacing {
                continue;
            }
            let now = application_sandbox::current_hid_nodes(sandbox, &granted);
            if !application_sandbox::hid_nodes_changed(sandbox, &now) {
                continue;
            }
            kill_child_process_group(child.child.id());
            history.replacing = true;
            info!(
                event = "background_half_replaced",
                application_id = %child.application_id,
                pid = child.child.id(),
                given = sandbox.hid_nodes.len(),
                now = now.len(),
                "the HID devices it declares changed while it ran, so it is started again with the ones there are now"
            );
        }
    }

    /// Treats status = None (unwaitable process) as failure rather than clean exit, and returns
    /// whether the broker stopped it intentionally (not a crash).
    pub(super) fn background_half_ended(
        &mut self,
        application_id: &str,
        status: Option<ExitStatus>,
    ) -> bool {
        let Some(history) = self.background_halves.get_mut(application_id) else {
            return false;
        };
        if history.replacing && !history.stopping {
            history.stopped();
            info!(
                event = "background_half_replaced_ended",
                %application_id,
                "the background half given HID devices that are no longer the ones plugged in has ended; another is started with what is there now"
            );
            return true;
        }
        if history.stopping {
            history.stopped();
            info!(
                event = "background_half_withheld_ended",
                %application_id,
                "the background half of an app whose repository is no longer listed has ended"
            );
            return true;
        }
        let lasted = crate::clock::behaviour_since(history.started);
        let endings = history.brief_endings;
        match history.ended(status, lasted) {
            BackgroundHalfNext::Again => warn!(
                event = "background_half_ended",
                %application_id,
                seconds = lasted.as_secs(),
                "another is started in a few seconds"
            ),
            BackgroundHalfNext::Stop(reason) if status.is_some_and(|status| status.success()) => {
                info!(
                    event = "background_half_finished",
                    %application_id,
                    seconds = lasted.as_secs(),
                    reason,
                    "nothing starts another; a program that ended cleanly meant to"
                );
            }
            BackgroundHalfNext::Stop(reason) => error!(
                event = "background_half_abandoned",
                %application_id,
                endings = endings + 1,
                reason,
                "whatever it was watching goes unwatched for the rest of this session"
            ),
        }
        false
    }

    /// Terminates all desktop-owned background halves at session end so leftover processes (e.g.
    /// measurements) cannot keep writing over the next session.
    pub(super) fn stop_every_background_half(&mut self) {
        let (halves, windows) = std::mem::take(&mut self.application_children)
            .into_iter()
            .partition::<Vec<_>, _>(|child| child.half == ApplicationHalf::Background);
        self.application_children = windows;
        for half in halves {
            info!(
                event = "background_half_stopping",
                application_id = %half.application_id,
                pid = half.child.id()
            );
            terminate_child_process_group(half.child, "background half of an application");
            self.retire_launch_workspace(&half.workspace);
            remove_application_runtime_directory(&half.runtime_directory);
        }
    }

    pub(super) fn refuse_background_job(&self, job: u64) {
        if self
            .background_jobs
            .iter()
            .any(|running| running.job == job)
        {
            return;
        }
        if self
            .background_job_completion_sender
            .send(FinishedBackgroundJob {
                job,
                outcome: BackgroundJobOutcome::Failed,
            })
            .is_err()
        {
            error!(
                event = "background_job_refusal_undeliverable",
                job, "the background-job completion channel is closed"
            );
        }
    }

    pub(super) fn finish_background_job(&mut self, finished: FinishedBackgroundJob) {
        if let Some(index) = self
            .background_jobs
            .iter()
            .position(|running| running.job == finished.job)
        {
            let mut running = self.background_jobs.remove(index);
            if let Some(worker) = running.worker.take() {
                let _ = worker.join();
            }
            info!(
                event = "background_job_ended",
                job = finished.job,
                application_id = %running.application_id,
                application_session = %self.application_session.run_id,
                outcome = match finished.outcome {
                    BackgroundJobOutcome::Completed => "completed",
                    BackgroundJobOutcome::Failed => "failed",
                    BackgroundJobOutcome::TimedOut => "timed_out",
                }
            );
        }
        self.dispatch_desktop_event(DesktopEvent::BackgroundJobEnded {
            job: finished.job,
            outcome: finished.outcome,
        });
    }

    pub(super) fn stop_every_background_job(&mut self) {
        for job in &self.background_jobs {
            job.cancel.raise();
        }
        // Each job's waiter thread ends once it has stopped its process.
        const BACKGROUND_JOB_STOP: crate::clock::Watchdog =
            crate::clock::Watchdog::named("broker.background_job_stop");
        let stopping = BACKGROUND_JOB_STOP.within(Duration::from_secs(2));
        for job in &mut self.background_jobs {
            let Some(worker) = job.worker.take() else {
                continue;
            };
            if worker.wait(&stopping).unwrap_or(false) {
                let _ = worker.join();
            } else {
                warn!(
                    event = "background_job_unfinished",
                    job = job.job,
                    "the session stopped before this background job's worker finished"
                );
            }
        }
    }

    pub(super) fn execute_session_directive(&mut self, directive: SessionDirective) {
        self.revoke_all_service_sockets();
        #[cfg(test)]
        RECORDED_SESSION_DIRECTIVES.with(|recorded| recorded.borrow_mut().push(directive));
        let Some(verb) = session_directive_verb(directive) else {
            self.logout_requested = true;
            info!(
                event = "session_end_requested",
                "the generation asked to end the compositor session"
            );
            self.running.store(false, Ordering::SeqCst);
            return;
        };
        info!(event = "session_directive", ?directive, verb);
        let command = session_directive_command(
            directive,
            self.application_session.broker_credentials(),
            self.application_session.uid,
        );
        #[cfg(test)]
        RECORDED_SESSION_COMMANDS.with(|recorded| {
            recorded.borrow_mut().push(
                command
                    .as_ref()
                    .map(|c| {
                        c.get_args()
                            .map(|a| a.to_string_lossy().into_owned())
                            .collect::<Vec<_>>()
                    })
                    .map_err(|e| e.to_string()),
            );
        });
        // A test build records the directive and consumes only its explicit
        // service outcome; no test powers off or restarts its machine.
        #[cfg(test)]
        let result = command.map(|_| ()).and_then(|_| {
            if REFUSE_SESSION_COMMAND.with(|refused| refused.replace(false)) {
                bail!("the host refused this power command")
            }
            Ok(())
        });
        #[cfg(not(test))]
        let result = command.and_then(|mut command| {
            command
                .status()
                .with_context(|| format!("run {SYSTEMCTL_PATH} {verb}"))
                .and_then(|status| {
                    if status.success() {
                        Ok(())
                    } else {
                        bail!("{SYSTEMCTL_PATH} {verb} exited with {status}")
                    }
                })
        });
        if let Err(error) = result {
            error!(
                event = "session_directive_failed",
                ?directive,
                error = %format_args!("{error:#}")
            );
            self.dispatch_desktop_event(DesktopEvent::SessionDirectiveRefused);
        }
    }
}

pub(super) fn session_directive_command(
    directive: SessionDirective,
    credentials: crate::broker_credentials::BrokerCredentials,
    session_uid: u32,
) -> Result<Command> {
    let verb = session_directive_verb(directive).context("logout has no machine command")?;
    credentials.validate_session(session_uid)?;
    let mut command = Command::new(SYSTEMCTL_PATH);
    // Inherit the account's adopted login and namespace. systemctl keeps
    // its logind reboot flags and nonblocking system-manager fallback.
    command.args(["--no-ask-password", "--check-inhibitors=no"]);
    command.arg(verb);
    seeddesk_core::descriptor_limit::for_child(&mut command);
    Ok(command)
}

#[cfg(test)]
thread_local! {
    pub(super) static REFUSE_SESSION_COMMAND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
thread_local! {
    pub(super) static RECORDED_SESSION_COMMANDS: std::cell::RefCell<Vec<Result<Vec<String>, String>>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// Test-only ordered log of session directives: power-off/restart are recorded instead of
    /// calling systemctl, while session-end is both recorded and executed.
    pub(super) static RECORDED_SESSION_DIRECTIVES: std::cell::RefCell<Vec<SessionDirective>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
mod credential_tests {
    use super::*;
    use crate::broker_credentials::BrokerCredentials;

    #[test]
    fn power_commands_require_the_desktop_account() {
        for (directive, verb) in [
            (SessionDirective::PowerOff, "poweroff"),
            (SessionDirective::Reboot, "reboot"),
        ] {
            let command =
                session_directive_command(directive, BrokerCredentials::Account(1000), 1000)
                    .unwrap();
            assert_eq!(command.get_program(), SYSTEMCTL_PATH);
            assert_eq!(
                command.get_args().collect::<Vec<_>>(),
                ["--no-ask-password", "--check-inhibitors=no", verb]
            );
            for credentials in [BrokerCredentials::Root, BrokerCredentials::Account(1001)] {
                assert!(session_directive_command(directive, credentials, 1000).is_err());
            }
        }
    }
}

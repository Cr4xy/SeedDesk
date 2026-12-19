use super::*;
use crate::desktop_protocol::{
    accepts_retained_desktop_intent, ActivationTokenTarget, DesktopIntentId,
};

/// Constructed only by broker physical input ingress; never decoded from generation or synthetic
/// events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LocalShellInput {
    Pointer { sequence: u64 },
    Key { serial: u64 },
}

/// Authority lives only in the one accepted response being dispatched. A
/// batch shares this value, so a second token request cannot reuse its input.
#[derive(Default)]
pub(super) struct ResponseActivationContext {
    authority: Option<ResponseActivationEvidence>,
    consumed: bool,
}

/// Retained on the broker's existing exact stroke, never in generation state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ResponseActivationEvidence {
    generation_pid: u32,
    generation_start_ticks: u64,
    epoch: u64,
    input: LocalShellInput,
    expires_at: Instant,
}

impl ResponseActivationEvidence {
    pub(super) fn is_current(
        &self,
        generation: &ObservedProcess,
        epoch: u64,
        unlocked: bool,
        now: Instant,
    ) -> bool {
        let serial = match self.input {
            LocalShellInput::Pointer { sequence } => sequence,
            LocalShellInput::Key { serial } => serial,
        };
        unlocked
            && serial != 0
            && self.generation_pid == generation.pid
            && self.generation_start_ticks == generation.start_ticks
            && self.epoch == epoch
            && now < self.expires_at
    }
}

impl ResponseActivationContext {
    pub(super) fn capture(
        generation: ObservedProcess,
        epoch: u64,
        input: LocalShellInput,
        now: Instant,
    ) -> Self {
        let serial = match input {
            LocalShellInput::Pointer { sequence } => sequence,
            LocalShellInput::Key { serial } => serial,
        };
        Self {
            authority: (serial != 0).then_some(ResponseActivationEvidence {
                generation_pid: generation.pid,
                generation_start_ticks: generation.start_ticks,
                epoch,
                input,
                expires_at: now + XDG_ACTIVATION_TOKEN_TTL,
            }),
            consumed: false,
        }
    }

    /// Whether this response still holds current evidence of the person's
    /// local input, without spending it.
    pub(super) fn holds_current(
        &self,
        generation: &ObservedProcess,
        epoch: u64,
        unlocked: bool,
        now: Instant,
    ) -> bool {
        !self.consumed
            && self
                .authority
                .is_some_and(|source| source.is_current(generation, epoch, unlocked, now))
    }

    pub(super) fn into_evidence(self) -> Option<ResponseActivationEvidence> {
        self.authority
    }

    pub(super) fn admit(&mut self, evidence: ResponseActivationEvidence) {
        if !self.consumed && self.authority.is_none() {
            self.authority = Some(evidence);
        }
    }

    fn take(
        &mut self,
        generation: &ObservedProcess,
        epoch: u64,
        unlocked: bool,
        now: Instant,
    ) -> bool {
        self.take_evidence(generation, epoch, unlocked, now)
            .is_some()
    }

    fn take_evidence(
        &mut self,
        generation: &ObservedProcess,
        epoch: u64,
        unlocked: bool,
        now: Instant,
    ) -> Option<ResponseActivationEvidence> {
        if std::mem::replace(&mut self.consumed, true) {
            return None;
        }
        self.authority
            .take()
            .filter(|source| source.is_current(generation, epoch, unlocked, now))
    }
}

impl Runtime {
    pub(super) fn finish_background_work_retry(
        &mut self,
        new_state: crate::resource_control::BackgroundWorkState,
    ) {
        self.background_work.finish_retry(new_state);
        if let (Some(cpus), Some(process_priority)) =
            (self.background_work.cpus(), self.process_priority.as_ref())
        {
            process_priority.enable_dedications(cpus);
        }
        self.wayland.desktop_background_work_unavailable = self.background_work.unavailable();
        self.dispatch_desktop_event(DesktopEvent::BackgroundWorkChanged);
    }

    fn response_activation_status(&self) -> Option<(ObservedProcess, bool)> {
        let pid = self.wayland.desktop.worker_identity()?;
        let generation = ObservedProcess {
            pid,
            start_ticks: process_start_ticks(pid).ok()?,
        };
        let unlocked = !self.input_suspended
            && self.desktop_generation_askable()
            && !self.wayland.desktop_appearance.lock_screen
            && self.wayland.desktop_appearance.scene_plane != ScenePlane::Exclusive
            && !self.wayland.desktop_power.lock_required;
        Some((generation, unlocked))
    }

    fn retain_desktop_intent(&mut self, request: u64, context: &mut ResponseActivationContext) {
        let intent = (|| {
            let (generation, unlocked) = self.response_activation_status()?;
            let now = crate::clock::behaviour();
            let evidence =
                context.take_evidence(&generation, self.desktop_work.key_epoch, unlocked, now)?;
            if request == 0 {
                return None;
            }
            self.retained_desktop_intents.retain(
                evidence,
                &generation,
                self.desktop_work.key_epoch,
                unlocked,
                now,
            )
        })();
        self.dispatch_desktop_event(DesktopEvent::DesktopIntentRetained { request, intent });
    }

    fn take_desktop_intent(&mut self, intent: DesktopIntentId) -> bool {
        let Some((generation, unlocked)) = self.response_activation_status() else {
            self.retained_desktop_intents.discard(intent);
            return false;
        };
        self.retained_desktop_intents
            .take(
                intent,
                &generation,
                self.desktop_work.key_epoch,
                unlocked,
                crate::clock::behaviour(),
            )
            .is_some()
    }
    pub(super) fn begin_runtime_export_refresh(
        &mut self,
        publication: PathBuf,
        exports: Vec<seeddesk_core::activation_exports::RuntimeExport>,
    ) -> Result<()> {
        let epoch = self.wayland.desktop.runtime_export_epoch();
        let Some(receiver) = self
            .wayland
            .desktop
            .begin_runtime_export_refresh(publication, exports)?
        else {
            return Ok(());
        };
        let source = receiver.as_fd().try_clone_to_owned().and_then(|descriptor| {
            self.loop_handle
                .insert_source(
                    Generic::new(descriptor, Interest::READ, Mode::Level),
                    move |_, _, runtime| {
                        let prepared = match receiver.try_recv() {
                            Ok(prepared) => prepared,
                            Err(mpsc::TryRecvError::Empty) => return Ok(PostAction::Continue),
                            Err(mpsc::TryRecvError::Disconnected) => {
                                Err(anyhow!("runtime export preparation stopped"))
                            }
                        };
                        // Replaced workers and retired epochs cannot publish a
                        // late preparation. The old catalog stays selected until
                        // a complete preparation from the current epoch commits.
                        if runtime.wayland.desktop.runtime_export_epoch() == epoch {
                            if let Err(error) = runtime
                                .wayland
                                .desktop
                                .finish_runtime_export_refresh(prepared)
                            {
                                warn!(event = "runtime_export_refresh_failed", error = %format_args!("{error:#}"));
                            }
                            if let Some((publication, exports)) = runtime
                                .wayland
                                .desktop
                                .take_queued_runtime_export_refresh()
                            {
                                if let Err(error) = runtime
                                    .begin_runtime_export_refresh(publication, exports)
                                {
                                    warn!(event = "runtime_export_refresh_failed", error = %format_args!("{error:#}"));
                                }
                            }
                        }
                        Ok(PostAction::Remove)
                    },
                )
                .map_err(|error| io::Error::other(error.to_string()))
        });
        if let Err(error) = source {
            let _ = self
                .wayland
                .desktop
                .finish_runtime_export_refresh(Err(anyhow!(
                    "runtime export completion unavailable"
                )));
            return Err(error.into());
        }
        Ok(())
    }

    pub(super) fn capture_response_activation(
        &self,
        input: LocalShellInput,
    ) -> ResponseActivationContext {
        let Some(pid) = self.wayland.desktop.worker_identity() else {
            return ResponseActivationContext::default();
        };
        let Ok(start_ticks) = process_start_ticks(pid) else {
            return ResponseActivationContext::default();
        };
        ResponseActivationContext::capture(
            ObservedProcess { pid, start_ticks },
            self.desktop_work.key_epoch,
            input,
            crate::clock::behaviour(),
        )
    }

    /// Only the trusted physical ingress calls this, with the receipt it
    /// admitted. Ordinary and synthetic event dispatch carries no authority.
    pub(super) fn dispatch_local_shell_pointer_event(
        &mut self,
        event: DesktopEvent,
        sequence: u64,
    ) {
        let activation = self.capture_response_activation(LocalShellInput::Pointer { sequence });
        self.queue_desktop_work(DesktopWork::Event(Box::new(QueuedEvent {
            event,
            requester: None,
            receipt: None,
            activation,
        })));
    }

    fn handle_activation_token_request(
        &mut self,
        request: u64,
        target: ActivationTokenTarget,
        context: &mut ResponseActivationContext,
    ) {
        let token = (|| {
            let (generation, unlocked) = self.response_activation_status()?;
            // Consume before inspecting the target so a refused request cannot retry in the same
            // batch.
            if !context.take(
                &generation,
                self.desktop_work.key_epoch,
                unlocked,
                crate::clock::behaviour(),
            ) || request == 0
            {
                return None;
            }
            let uid = self.application_session.uid;
            if !activation_target_process_is_live(target, uid) {
                return None;
            }
            let ActivationTokenTarget::Process { pid, .. } = target;
            let identity = self.application_identity_for_process(pid)?;
            if !activation_target_process_is_live(target, uid) {
                return None;
            }
            Some(
                self.wayland
                    .issue_prepared_activation_token(PreparedActivation::new(
                        ActivationGrantSource::DesktopInteraction {
                            application_id: identity.application_id,
                            application_instance: identity.instance,
                            target,
                            uid,
                            generation,
                        },
                    )),
            )
        })();
        self.dispatch_desktop_event(DesktopEvent::ActivationTokenReady {
            request,
            target,
            token,
        });
    }

    /// Reconciles inlay offers and newly self-opened windows with the generation immediately
    /// instead of waiting for input, replacing placeholder rects before configure/draw and syncing
    /// chrome into the first-buffer frame.
    /// Uses live state reconciliation without retiring current input; focus policy uses a separate
    /// bounded arrival event.
    pub(super) fn place_what_clients_brought(&mut self) {
        self.wayland.refresh_window_lists();
        self.wayland.prune_screen_copiers();
        if self.wayland.windows_changed || self.wayland.inlays_changed {
            self.cancel_dead_input_targets();
        }
        // Skip asking before the generation has restored the desktop at least once; restore itself
        // reconciles anything that arrived earlier.
        if !(self.wayland.inlays_changed
            || self.wayland.windows_changed
            || self.wayland.desktop_tools.changed
            || self.wayland.open_path_links_changed)
            || !self.desktop_restored
            || self.wayland.desktop_error.is_some()
            || self.desktop_work.reconcile_queued()
        {
            return;
        }
        if let Err(error) = self.reconcile_active_desktop_state() {
            let message = format!("{error:#}");
            let shape = describe_desktop_shape(&self.wayland.desktop_snapshot());
            error!(
                event = "desktop_event_failed",
                pid = self.wayland.desktop.pid(),
                build_id = %self.wayland.desktop.manifest.build_id,
                source = "client_surfaces",
                error = %message,
                desktop = %shape,
                "broker resources and clients remain alive; stage a repaired build and press Super+W"
            );
            self.finalize_desktop_failure(message, shape);
        }
    }

    /// Deadline only ever moves earlier so continuous input cannot push a pending wake out of
    /// reach.
    pub(super) fn aim_desktop_wake(&mut self, request: Option<u64>) {
        let now = crate::clock::behaviour();
        match wake_rearm(
            self.desktop_wake.as_ref().map(|pending| pending.deadline),
            request,
            now,
        ) {
            WakeRearm::Keep => {}
            WakeRearm::Cancel => {
                if let Some(pending) = self.desktop_wake.take() {
                    pending.cancel(&self.loop_handle);
                }
                self.desktop_wake_clock = None;
            }
            WakeRearm::Arm(deadline) => {
                if let Some(pending) = self.desktop_wake.take() {
                    pending.cancel(&self.loop_handle);
                }
                match PendingDesktopWake::register(&self.loop_handle, deadline) {
                    Ok(pending) => {
                        self.desktop_wake = Some(pending);
                        // A wake-up run anchors its clock at start, then advances from each
                        // delivered wake-up or caught-up event (catch_up_desktop_wake).
                        self.desktop_wake_clock.get_or_insert(now);
                    }
                    Err(error) => {
                        self.desktop_wake_clock = None;
                        error!(
                            event = "desktop_wake_timer_failed",
                            %error,
                            "the desktop asked to be woken and cannot be, so whatever it was \
                             animating stands still until the next event reaches it"
                        );
                    }
                }
            }
        }
    }

    /// Drops wake-ups and ends the animation run when the session is hidden (VT switched away),
    /// unrestored, or failed, so off-screen time never accumulates as elapsed animation time.
    pub(super) fn deliver_desktop_wake(&mut self) {
        // Doorbell rings inspect completed background work without advancing the animation clock;
        // taking both doorbell and due timer prevents a ring from advancing a pending timer or
        // stranding an already-due one.
        let doorbell = self.take_desktop_doorbell();
        let due = PendingDesktopWake::take_due(&mut self.desktop_wake).is_some();
        if !doorbell && !due {
            return;
        }
        if self.input_suspended || !self.desktop_restored || self.wayland.desktop_error.is_some() {
            if due {
                self.desktop_wake_clock = None;
            }
            return;
        }
        match (due && self.desktop_wake_clock.is_some(), doorbell) {
            (true, true) => self.queue_desktop_work(DesktopWork::WakeOrDoorbell),
            (true, false) => self.queue_desktop_work(DesktopWork::Wake),
            (false, true) => self.queue_desktop_work(DesktopWork::Doorbell),
            (false, false) => {}
        }
    }

    /// Reads elapsed time when actually sent rather than when due, so delayed wake-ups still
    /// advance animations at wall speed.
    pub(super) fn measure_desktop_wake(&mut self) -> Option<DesktopEvent> {
        let _span = performance::span(Phase::DesktopWake);
        let measured_from = self.desktop_wake_clock?;
        if self.input_suspended || !self.desktop_restored || self.wayland.desktop_error.is_some() {
            self.desktop_wake_clock = None;
            return None;
        }
        let now = crate::clock::behaviour();
        self.desktop_wake_clock = Some(now);
        Some(DesktopEvent::Wake {
            elapsed_micros: u64::try_from(now.saturating_duration_since(measured_from).as_micros())
                .unwrap_or(u64::MAX),
        })
    }

    /// Advance wake clock to input arrival (not now) so queued dispatch delay is not counted as
    /// animation or hold time.
    pub(super) fn catch_up_desktop_wake(&mut self, arrived: Instant) -> Option<DesktopEvent> {
        let measured_from = self.desktop_wake_clock?;
        if self.input_suspended || !self.desktop_restored || self.wayland.desktop_error.is_some() {
            return None;
        }
        let behind = arrived.saturating_duration_since(measured_from);
        let finest = self
            .shortest_refresh_period()
            .unwrap_or(Duration::ZERO)
            .max(Duration::from_micros(
                crate::desktop_protocol::MIN_DESKTOP_WAKE_MICROS,
            ));
        if behind < finest {
            return None;
        }
        let _span = performance::span(Phase::DesktopWake);
        performance::recorder().increment(Counter::DesktopWakesCaughtUp);
        self.desktop_wake_clock = Some(arrived);
        Some(DesktopEvent::Wake {
            elapsed_micros: u64::try_from(behind.as_micros()).unwrap_or(u64::MAX),
        })
    }

    /// Sends StateChanged instead of Wake so animations and repeat/portal clocks are not stepped or
    /// clamped against zero elapsed time.
    pub(super) fn measure_desktop_doorbell(&mut self) -> Option<DesktopEvent> {
        let _span = performance::span(Phase::DesktopWake);
        if self.input_suspended || !self.desktop_restored || self.wayland.desktop_error.is_some() {
            return None;
        }
        Some(DesktopEvent::StateChanged)
    }

    /// Hands one event to the generation, behind everything already waiting
    /// for it. The broker goes on at once; the answer is adopted when it
    /// arrives (see `generation/stream.rs`).
    pub(super) fn dispatch_desktop_event(&mut self, event: DesktopEvent) {
        self.dispatch_client_event(None, event);
    }

    /// Hands the generation one event, charged to the connection
    /// `requester` whose request produced it; `None` for the broker's own.
    pub(super) fn dispatch_client_event(
        &mut self,
        requester: Option<ClientId>,
        event: DesktopEvent,
    ) {
        if self.wayland.desktop_error.is_some() {
            self.note_input_generation(false);
            return;
        }
        #[cfg(test)]
        if let Some(events) = &mut self.headless_input_events {
            if let Some(fact) = headless::input_probe::InputAdmission::observe(&event) {
                assert!(
                    events.len() < generation_stream::MAX_QUEUED_DESKTOP_WORK,
                    "headless input-event observation overflowed"
                );
                events.push(fact);
            }
        }
        self.queue_client_event(requester, event);
    }

    pub(super) fn note_input_generation(&mut self, applied: bool) {
        use crate::desktop_observation::ObservedInputGeneration;
        if !applied {
            self.input_generation = ObservedInputGeneration::Failed;
        } else if self.input_generation != ObservedInputGeneration::Failed {
            self.input_generation = ObservedInputGeneration::Applied;
        }
    }

    pub(super) fn dispatch_saved_preferences(&mut self, result: DesktopStoreResult) {
        if self.wayland.desktop_error.is_some() {
            return;
        }
        let event = DesktopEvent::PersistentStateSaved {
            request: result.request,
            state: result.state.clone(),
            error: result.error.clone(),
        };
        let receipt = result.request.is_some().then_some(result);
        self.queue_desktop_work(DesktopWork::Event(Box::new(QueuedEvent {
            event,
            requester: None,
            receipt,
            activation: ResponseActivationContext::default(),
        })));
    }

    pub(super) fn handle_desktop_action_with_resources(
        &mut self,
        action: DesktopAction,
        preferences: &mut PreparedPreferenceWrite,
        executables: &mut PreparedExecutableResponse,
    ) {
        self.handle_desktop_action_in_context(
            action,
            preferences,
            executables,
            &mut ResponseActivationContext {
                consumed: true,
                ..ResponseActivationContext::default()
            },
        );
    }

    pub(super) fn handle_desktop_action_in_context(
        &mut self,
        action: DesktopAction,
        preferences: &mut PreparedPreferenceWrite,
        executables: &mut PreparedExecutableResponse,
        activation: &mut ResponseActivationContext,
    ) {
        match action {
            DesktopAction::RetainDesktopIntent { request } => {
                self.retain_desktop_intent(request, activation)
            }
            DesktopAction::WithDesktopIntent {
                intent,
                operation: action,
            } => {
                if self.take_desktop_intent(intent) && accepts_retained_desktop_intent(&action) {
                    let outer = std::mem::replace(&mut self.redeemed_desktop_intent, true);
                    self.handle_desktop_action_in_context(
                        *action,
                        preferences,
                        executables,
                        activation,
                    );
                    self.redeemed_desktop_intent = outer;
                }
            }
            DesktopAction::RequestActivationToken { request, target } => {
                self.handle_activation_token_request(request, target, activation);
            }
            DesktopAction::None => {}
            DesktopAction::RefreshRuntimeExports => {
                self.queue_desktop_work(DesktopWork::RuntimeExports);
            }
            DesktopAction::ConfigureShellInput { policy } => {
                if let Err(error) = self.configure_shell_input(policy) {
                    self.dispatch_desktop_event(DesktopEvent::OperationalNotice {
                        summary: "The input controls could not be updated.".into(),
                        body: error.to_string(),
                    });
                }
            }
            DesktopAction::TabletInput { input } => {
                if let Err(error) = self.configure_tablet_input(input) {
                    self.dispatch_desktop_event(DesktopEvent::OperationalNotice {
                        summary: "The tablet settings could not be updated.".into(),
                        body: error.to_string(),
                    });
                }
            }
            DesktopAction::InputRouting { input } => {
                let summary = if matches!(
                    input,
                    crate::desktop_protocol::InputRoutingAction::InsertText { .. }
                ) {
                    "The character could not be typed."
                } else {
                    "The key could not be sent."
                };
                if let Err(error) = self.handle_input_routing(input) {
                    self.dispatch_desktop_event(DesktopEvent::OperationalNotice {
                        summary: summary.into(),
                        body: error.to_string(),
                    });
                }
            }
            DesktopAction::FinishPersistentStateRead { .. } => {
                // Committed with the validated response, before its automatic save.
            }
            DesktopAction::RetryPersistentStateRead => {
                let wake = make_ping().ok().and_then(|(ping, source)| {
                    self.wayland
                        .loop_handle
                        .insert_source(source, |(), _, _| {})
                        .ok()
                        .map(|_| ping)
                });
                if let Err(error) = self.desktop_store.retry_read(move || {
                    if let Some(ping) = wake {
                        ping.ping();
                    }
                }) {
                    warn!(event = "desktop_settings_reader_failed", error = %format_args!("{error:#}"), "could not start rereading saved desktop settings");
                }
            }
            DesktopAction::RetryBackgroundWork => {
                if let Err(error) = self.background_work.start_retry() {
                    warn!(
                        event = "background_work_retry_failed",
                        error = %format_args!("{error:#}"),
                        "could not start retrying background-work resource control"
                    );
                }
            }
            DesktopAction::Power { operation } => self.handle_power_operation(operation),
            DesktopAction::SampleResourceAccounting => {
                let _span = performance::span(Phase::NetworkAccounting);
                self.application_network.observe();
                self.process_io.request();
            }
            DesktopAction::SwitchUser => self.switch_user(),
            DesktopAction::Batch { actions }
                if actions.len() <= MAX_DESKTOP_ACTIONS
                    && actions
                        .iter()
                        .all(|action| !matches!(action, DesktopAction::Batch { .. })) =>
            {
                for action in actions {
                    self.handle_desktop_action_in_context(
                        action,
                        preferences,
                        executables,
                        activation,
                    );
                }
            }
            DesktopAction::Batch { .. } => {
                error!(
                    event = "desktop_action_rejected",
                    "generation returned an oversized or nested action batch"
                );
            }
            DesktopAction::PrepareExecutable { request, .. } => {
                if !executables.owns_preparation(request) {
                    warn!(event = "executable_preparation_not_adopted");
                }
                self.synchronize_executable_snapshot();
            }
            DesktopAction::ReleaseExecutable { reference } => {
                if executables.is_adopted() {
                    if let Err(error) = self.executable_leases.release(&reference) {
                        warn!(
                            event = "executable_release_refused",
                            error = %format_args!("{error:#}")
                        );
                    }
                    self.synchronize_executable_snapshot();
                } else {
                    warn!(event = "executable_release_not_adopted");
                }
            }
            DesktopAction::LaunchApplication {
                image_declaration,
                required_executable,
                application_id,
                rectangle,
                launch_context,
                service_context,
                size,
                parameters,
                kept_open_paths,
                activation_target,
                activation_source,
                clipboard_without_focus,
                desktop_tools,
            } if valid_generation_rectangle(rectangle, &self.model.outputs())
                && crate::desktop_protocol::valid_application_service_context(&service_context)
                && crate::desktop_protocol::validate_kept_open_paths(&kept_open_paths).is_ok() =>
            {
                if let Some(reference) = &required_executable {
                    if !executables.is_adopted() {
                        warn!(event = "required_executable_launch_not_adopted");
                        return;
                    }
                    if let Err(error) = self.executable_leases.consume(reference) {
                        warn!(
                            event = "required_executable_launch_refused",
                            error = %format_args!("{error:#}")
                        );
                        self.synchronize_executable_snapshot();
                        return;
                    }
                    self.synchronize_executable_snapshot();
                }
                let desktop_initiated = activation_source == LaunchActivationSource::Desktop;
                // Authorizes if this response answers local input or redeems a retained intent;
                // checking response_activation_status does not consume the input.
                let person_input = self.redeemed_desktop_intent
                    || self
                        .response_activation_status()
                        .is_some_and(|(generation, unlocked)| {
                            activation.holds_current(
                                &generation,
                                self.desktop_work.key_epoch,
                                unlocked,
                                crate::clock::behaviour(),
                            )
                        });
                if let Err(error) = self.spawn_application_with_executable(
                    application_id.clone(),
                    LaunchPlacement {
                        rectangle,
                        size,
                        desktop_initiated,
                        person_input,
                    },
                    parameters,
                    activation_target,
                    activation_source,
                    launch_context,
                    service_context,
                    clipboard_without_focus,
                    desktop_tools,
                    required_executable.clone(),
                    image_declaration,
                    kept_open_paths,
                ) {
                    self.report_application_launch_failure(
                        &application_id,
                        launch_context,
                        required_executable.as_ref(),
                        &error,
                    );
                }
            }
            DesktopAction::LaunchApplication { .. } => {
                error!(
                    event = "desktop_action_rejected",
                    "generation returned an invalid application launch"
                );
            }
            DesktopAction::AnswerOpenPathLink { question, open } => {
                let person_input = self.redeemed_desktop_intent
                    || self
                        .response_activation_status()
                        .is_some_and(|(generation, unlocked)| {
                            activation.holds_current(
                                &generation,
                                self.desktop_work.key_epoch,
                                unlocked,
                                crate::clock::behaviour(),
                            )
                        });
                self.answer_open_path_link(question, open, person_input);
            }
            DesktopAction::SessionDirective { directive } => {
                self.power.automatic.deactivate();
                self.execute_session_directive(directive);
            }
            DesktopAction::SetEndSessionPhase { transaction, phase } => {
                if transaction == 0 {
                    warn!(
                        event = "desktop_action_rejected",
                        "generation returned a zero end-session transaction"
                    );
                } else {
                    self.set_application_end_session_phase(transaction, phase);
                }
            }
            DesktopAction::OrientDisplay {
                request,
                target,
                orientation,
            } => {
                self.orient_display(request, &target, orientation);
            }
            DesktopAction::ConfigureDisplays {
                displays,
                output_colors,
                timeout_seconds,
                persistent_state,
            } => {
                self.power.automatic.deactivate();
                // Refuse upfront when powering down, locked, or display is off so a display-change
                // trial countdown never starts invisibly and expires unanswered.
                if self.wayland.desktop_power.preparing
                    || self.wayland.desktop_power.lock_required
                    || self.wayland.desktop_power.display_power
                        != crate::desktop_protocol::DisplayPower::On
                {
                    warn!(
                        event = "display_configuration_deferred",
                        "wake the displays before configuring them"
                    );
                    return;
                }
                self.begin_display_trial_with_colors(
                    &displays,
                    output_colors.as_deref(),
                    timeout_seconds,
                    persistent_state,
                );
            }
            DesktopAction::ResolveDisplayConfiguration { id, keep } => {
                // Deliberately not power-guarded so a pending display trial can always revert
                // instead of stranding the configuration.
                self.resolve_display_trial(id, keep);
            }
            DesktopAction::SavePersistentState { request } => {
                self.persist_desktop_store_for_response(
                    "requested save",
                    preferences,
                    PreferenceWriteTrigger::Explicit(request),
                );
            }
            DesktopAction::QueryPointerDevices { request } => {
                if let Err(error) = self.input.query_pointer_devices(request) {
                    self.dispatch_desktop_event(DesktopEvent::PointerDevices {
                        request: Some(request),
                        inventory: crate::desktop_protocol::PointerDeviceInventory::default(),
                        error: Some(error.to_string()),
                    });
                }
            }
            DesktopAction::ConfigurePointerDevices {
                request,
                serial,
                configurations,
            } => {
                if let Err(error) =
                    self.input
                        .configure_pointer_devices(request, serial, configurations)
                {
                    self.dispatch_desktop_event(DesktopEvent::PointerDevices {
                        request: Some(request),
                        inventory: crate::desktop_protocol::PointerDeviceInventory::default(),
                        error: Some(error.to_string()),
                    });
                }
            }
            DesktopAction::ConfigureKeyboard { keyboard } => {
                // Uncompilable keyboard configs leave the active session and client keymaps intact,
                // matching display configuration behavior.
                if let Err(error) = self.apply_keyboard(&keyboard) {
                    error!(
                        event = "keyboard_configuration_failed",
                        error = %format_args!("{error:#}"),
                        "the previous keyboard remains in force"
                    );
                } else {
                    self.dispatch_desktop_event(DesktopEvent::KeyboardChanged);
                }
            }
            DesktopAction::SetKeyboardGroup {
                window,
                epoch,
                group,
            } => {
                if !self.wayland.set_keyboard_group(window, epoch, group) {
                    debug!(
                        event = "keyboard_group_refused",
                        "the active keyboard group remains in force"
                    );
                }
                // A refusal is an answer too. Policy observes actual accepted
                // facts and does not keep retrying a rejected focus change.
                self.dispatch_desktop_event(DesktopEvent::KeyboardChanged);
            }
            DesktopAction::SetTextInput { context } => self.wayland.set_local_text_input(context),
            DesktopAction::ConfigureInputMethod { input_method } => {
                if let Err(error) = validate_input_method_policy(&input_method) {
                    error!(
                        event = "input_method_configuration_refused",
                        error = %format_args!("{error:#}"),
                        "the previous input method declaration remains in force"
                    );
                } else {
                    self.wayland.configure_input_method(input_method);
                    self.dispatch_desktop_event(DesktopEvent::KeyboardChanged);
                }
            }
            DesktopAction::RequestWindow { window, request } => match request {
                WindowRequest::Probe { token } => self.probe_window(window, token),
                WindowRequest::ForceQuit { client_connection } => {
                    self.force_quit_window(window, client_connection);
                }
                request => self.wayland.request_window(window, &request),
            },
            DesktopAction::ScrollWindow {
                window,
                horizontal,
                vertical,
            } => {
                self.wayland.scroll_window(window, horizontal, vertical);
            }
            DesktopAction::AcceptKey {
                evdev_code,
                press_serial,
            } => {
                // Admission is independent of Sticky being enabled. Only the
                // exact still-held original stroke may supply its old physical
                // observation; a Wake never manufactures a new source fact.
                if let Some(evidence) = self.take_key_activation_evidence(evdev_code, press_serial)
                {
                    activation.admit(evidence);
                }
                self.accept_key(evdev_code, press_serial);
            }
            DesktopAction::DeliverHeldKey {
                evdev_code,
                press_serial,
            } => {
                self.deliver_held_key(evdev_code, press_serial);
            }
            DesktopAction::MovePointerByKeys { dx, dy } => {
                self.move_pointer_by_keys(dx, dy);
            }
            DesktopAction::PointerButtonByKeys {
                button,
                pressed,
                key_press,
            } => {
                self.pointer_button_by_keys(button, pressed, key_press);
            }
            DesktopAction::AssistPointer { request } => {
                self.wayland.assist_pointer(request);
            }
            DesktopAction::ReturnPointerClick { window, button } => {
                self.wayland.return_pointer_click(window, button);
            }
            DesktopAction::StartDesktopCapture {
                capture,
                application_id,
                parameters,
                source,
                scale_percent,
                frames_per_second,
            } => {
                // Failure to start a capture is a normal refusal: the desktop keeps running and the
                // shell observes from the next state that no stream exists.
                if let Err(_error) = self.start_desktop_capture(
                    capture,
                    application_id,
                    parameters,
                    source,
                    scale_percent,
                    frames_per_second,
                ) {
                    error!(
                        event = "capture_stream_start_failed",
                        capture,
                        failure = "validation_or_resource",
                        "the session and its clients remain alive"
                    );
                    self.refuse_desktop_capture(capture);
                }
            }
            DesktopAction::RevokeKeyboardDelivery { request } => {
                self.wayland.revoke_delivery_request(request);
            }
            DesktopAction::StopDesktopCapture { capture } => {
                self.stop_desktop_capture(capture);
            }
            DesktopAction::AnswerDesktopTool { request, allow } => {
                self.wayland.answer_desktop_tool(request, allow);
            }
            DesktopAction::StopScreenCopy { copier } => {
                self.wayland.stop_screen_copy(copier);
            }
            DesktopAction::StartBackgroundJob {
                job,
                application_id,
                parameters,
                timeout_millis,
            } => {
                if let Err(error) =
                    self.start_background_job(job, application_id, parameters, timeout_millis)
                {
                    error!(
                        event = "background_job_start_failed",
                        job,
                        error = %format_args!("{error:#}"),
                        "the session and its clients remain alive"
                    );
                    self.refuse_background_job(job);
                }
            }
            DesktopAction::StartCaptureStream {
                capture,
                source,
                destination,
                cursor_mode,
                scale_percent,
                frames_per_second,
            } => {
                if self
                    .start_generic_capture(
                        capture,
                        source,
                        destination,
                        cursor_mode,
                        scale_percent,
                        frames_per_second,
                    )
                    .is_err()
                {
                    error!(
                        event = "capture_stream_start_failed",
                        capture,
                        failure = "validation_or_resource",
                        "the service request and session remain bounded"
                    );
                    self.refuse_desktop_capture(capture);
                }
            }
            DesktopAction::CaptureImage {
                capture,
                source,
                request,
                format,
                cursor_mode,
                scale_percent,
            } => {
                self.capture_image_to_service(
                    capture,
                    source,
                    request,
                    format,
                    cursor_mode,
                    scale_percent,
                );
            }
            DesktopAction::CaptureHeldImage {
                capture,
                frame,
                output,
                region,
                request,
                format,
            } => {
                self.capture_held_image_to_service(
                    capture, frame, &output, region, request, format,
                );
            }
            DesktopAction::CaptureHeldRegion {
                capture,
                frame,
                region,
                request,
                format,
            } => {
                self.capture_held_region_to_service(capture, frame, region, request, format);
            }
            DesktopAction::StopDesktopCaptures { captures } => {
                let mut unique = BTreeSet::new();
                for capture in captures {
                    if unique.insert(capture) {
                        self.stop_desktop_capture(capture);
                    }
                }
            }
            DesktopAction::EstablishDesktopServiceSubscription { request, body } => {
                self.establish_desktop_service_subscription(request, body);
            }
            DesktopAction::AdoptServiceSocket {
                request,
                application_instance,
            } => {
                self.adopt_service_socket(request, application_instance);
            }
            DesktopAction::RevokeServiceSockets { leases } => {
                self.revoke_service_sockets(leases);
            }
            DesktopAction::SendDesktopServiceEvent { request, body } => {
                self.send_desktop_service_event(request, body);
            }
            DesktopAction::StartInputStream {
                input,
                request,
                devices,
                required_capture,
                body,
            } => {
                self.start_input_stream(input, request, devices, required_capture, body);
            }
            DesktopAction::StopInputStreams { inputs } => {
                for input in inputs
                    .into_iter()
                    .take(seeddesk_core::input_stream::MAX_STREAMS)
                {
                    self.stop_input_stream(input);
                }
            }
            DesktopAction::InvokeWindow {
                request,
                window,
                body,
            } => {
                self.invoke_window(request, window, &body);
            }
            DesktopAction::AnswerDesktopServiceRequest { request, body } => {
                self.answer_desktop_service_request(request, body);
            }
            DesktopAction::ExportApplicationExecutable {
                request,
                application,
            } => {
                self.export_application_executable(request, &application);
            }
            DesktopAction::CompleteTransferMediation { request, result } => {
                self.complete_transfer_mediation(request, result);
            }
            DesktopAction::ReleaseTransferMediation { request } => {
                self.end_transfer_mediation(
                    request,
                    seeddesk_core::desktop_protocol::TransferMediationEnd::HelperClosed,
                );
            }
            DesktopAction::SessionFilesystem { request, operation } => {
                if let Some(index) = self
                    .desktop_service_requests
                    .iter()
                    .position(|pending| pending.request == request)
                {
                    self.revoke_service_sockets_for_request(request);
                    let pending = self.desktop_service_requests.remove(index);
                    self.session_filesystems.request(
                        operation,
                        pending
                            .descriptor
                            .map(crate::socket_end::EndOnDrop::into_inner),
                        pending.connection.into_inner(),
                    );
                }
            }
            DesktopAction::SetClipboard { contents, remember } => {
                // A selection the broker cannot compose is an ordinary
                // outcome, not a broken desktop: whatever the clipboard
                // already held stays intact and every client keeps running.
                if let Err(error) = self.take_clipboard_selection(&contents, remember) {
                    error!(
                        event = "clipboard_selection_failed",
                        error = %format_args!("{error:#}"),
                        "the previous clipboard selection remains in force"
                    );
                }
            }
            DesktopAction::ConfigureClipboardHistory { policy } => {
                match crate::desktop_protocol::validate_clipboard_history_policy(&policy) {
                    Ok(()) => self.wayland.configure_clipboard_history(policy),
                    Err(error) => warn!(
                        event = "clipboard_history_policy_refused",
                        error = %format_args!("{error:#}"),
                        "the previous clipboard history policy remains in force"
                    ),
                }
            }
            DesktopAction::RestoreClipboardHistory { entry } => {
                self.wayland.restore_clipboard_history(entry);
            }
            DesktopAction::ForgetClipboardHistory { forget } => {
                self.wayland.forget_clipboard_history(forget);
            }
            DesktopAction::ReadClipboard {
                request,
                mime_types,
            } => {
                self.read_clipboard(request, &mime_types);
            }
            DesktopAction::QueryWidget {
                picker,
                query,
                window,
            } => {
                self.wayland.query_widget(picker, query, window);
            }
            DesktopAction::QueryWidgetInventory {
                request,
                query,
                window,
            } => {
                self.wayland.query_widget_inventory(request, query, window);
            }
            DesktopAction::CompleteUiInventory {
                request,
                desktop,
                sources_total,
                sources_complete,
                windows,
            } => {
                self.complete_ui_inventory(
                    request,
                    desktop,
                    sources_total,
                    sources_complete,
                    windows,
                );
            }
            DesktopAction::CompleteWidgetPick { picker, selection } => {
                self.wayland
                    .complete_widget_pick(picker, selection.as_ref());
            }
            DesktopAction::CompleteWindowProcessPick { picker, window } => {
                if !self.wayland.complete_window_session_pick(picker, window) {
                    self.wayland.complete_window_process_pick(picker, window);
                }
            }
            DesktopAction::PressWindowBadge { window } => {
                self.wayland.press_window_badge(window);
            }
            DesktopAction::AuthenticateSession {
                attempt,
                credential,
            } => {
                self.begin_session_authentication(attempt, credential);
            }
            DesktopAction::RespondSession {
                attempt,
                prompt,
                response,
            } => {
                let Some(credential) = self.authentication.credential_of(attempt) else {
                    return;
                };
                let forwarded = if let Some(active) = self
                    .authentication
                    .slot_mut(credential)
                    .active
                    .as_mut()
                    .filter(|active| !active.cancelled)
                {
                    match active
                        .controls
                        .as_ref()
                        .expect("active PAM control channel")
                        .try_send(authentication::Control::Respond {
                            serial: prompt,
                            response,
                        }) {
                        Ok(()) => {
                            if active.pending_question == Some(prompt) {
                                active.pending_question = None;
                                active.answered = true;
                            }
                            true
                        }
                        Err(_) => false,
                    }
                } else {
                    true
                };
                if !forwarded {
                    self.cancel_credential_authentication(credential);
                }
            }
            DesktopAction::CancelSessionAuthentication { attempt } => {
                if let Some(credential) = self.authentication.credential_of(attempt) {
                    self.cancel_credential_authentication(credential);
                }
            }
        }
    }

    fn begin_session_authentication(&mut self, attempt: u64, credential: SessionCredential) {
        if self.authentication.check.protect_process().is_err() {
            self.answer_session_authentication(
                credential,
                attempt,
                AuthenticationOutcome::Faulted {
                    fault: CredentialFault::Unreadable,
                },
            );
            return;
        }
        // An attempt name already out with another credential would make
        // every later response ambiguous; the generation asked for nonsense.
        if self
            .authentication
            .credential_of(attempt)
            .is_some_and(|running| running != credential)
        {
            self.answer_session_authentication(
                credential,
                attempt,
                AuthenticationOutcome::Faulted {
                    fault: CredentialFault::Unreadable,
                },
            );
            return;
        }
        let slot = self.authentication.slot(credential);
        let waiting = if let Some(active) = slot.active.as_ref() {
            // A cancelled password attempt whose answer already reached the
            // helper will raise `rejections` when it ends, so deferring while
            // it unwinds already quotes at least that next floor.
            let rejections = if active.counts_as_refusal(credential) {
                slot.rejections.saturating_add(1)
            } else {
                slot.rejections
            };
            Some(session_authentication_cooldown(rejections))
        } else {
            slot.ready_at
                .and_then(|ready| ready.checked_duration_since(crate::clock::behaviour()))
        };
        if let Some(wait) = waiting {
            self.answer_session_authentication(
                credential,
                attempt,
                AuthenticationOutcome::Deferred {
                    retry_after_micros: micros_of(wait),
                },
            );
            return;
        }
        self.authentication.next_token = self
            .authentication
            .next_token
            .checked_add(1)
            .expect("PAM attempt identity exhausted");
        let token = self.authentication.next_token;
        let sender = self.authentication.sender.clone();
        match self.authentication.check.start(
            self.application_session.uid,
            self.application_session.user.clone(),
            credential,
            move |update| {
                sender
                    .send(FinishedAuthentication {
                        credential,
                        attempt,
                        token: Some(token),
                        update,
                    })
                    .is_ok()
            },
        ) {
            Ok(controls) => {
                self.authentication.slot_mut(credential).active = Some(ActiveAuthentication {
                    attempt,
                    token,
                    controls: Some(controls),
                    pending_question: None,
                    answered: false,
                    cancelled: false,
                })
            }
            Err(error) => {
                error!(event = "unlock_supervisor_start_failed", %error);
                self.answer_session_authentication(
                    credential,
                    attempt,
                    AuthenticationOutcome::Faulted {
                        fault: CredentialFault::HelperFailed,
                    },
                );
            }
        }
    }

    pub(super) fn cancel_session_authentication(&mut self) {
        for credential in SessionCredential::ALL {
            self.cancel_credential_authentication(credential);
        }
    }

    /// Invalidate synchronously but reap asynchronously; blocks new PAM transactions for this
    /// credential until the child exits to prevent parallel guess bypasses.
    pub(super) fn cancel_credential_authentication(&mut self, credential: SessionCredential) {
        if let Some(active) = self.authentication.slot_mut(credential).active.as_mut() {
            if !active.cancelled {
                active.cancelled = true;
                active.pending_question = None;
                active.controls.take();
                let attempt = active.attempt;
                self.answer_session_authentication(
                    credential,
                    attempt,
                    AuthenticationOutcome::Faulted {
                        fault: CredentialFault::Cancelled,
                    },
                );
            }
        }
    }

    pub(super) fn finish_session_authentication(&mut self, finished: FinishedAuthentication) {
        let credential = finished.credential;
        if let Some(token) = finished.token {
            let Some(active) = self
                .authentication
                .slot(credential)
                .active
                .as_ref()
                .filter(|active| active.token == token && active.attempt == finished.attempt)
            else {
                return;
            };
            let cancelled = active.cancelled;
            let count_as_refusal = active.counts_as_refusal(credential);
            match finished.update {
                authentication::Update::Prompt(prompt) => {
                    if !cancelled {
                        let pending_question = matches!(
                            prompt.style,
                            crate::desktop_protocol::SessionPromptStyle::Masked
                                | crate::desktop_protocol::SessionPromptStyle::Visible
                        )
                        .then_some(prompt.serial);
                        if let Some(active) =
                            self.authentication.slot_mut(credential).active.as_mut()
                        {
                            active.pending_question = pending_question;
                        }
                        info!(
                            event = "session_authentication_prompt",
                            credential = credential.name(),
                            style = match prompt.style {
                                crate::desktop_protocol::SessionPromptStyle::Masked => "masked",
                                crate::desktop_protocol::SessionPromptStyle::Visible => "visible",
                                crate::desktop_protocol::SessionPromptStyle::Information =>
                                    "information",
                                crate::desktop_protocol::SessionPromptStyle::Error => "error",
                            }
                        );
                        self.dispatch_desktop_event(DesktopEvent::SessionAuthenticationPrompt {
                            attempt: finished.attempt,
                            prompt,
                        });
                    }
                    return;
                }
                authentication::Update::Finished(_) => {
                    info!(
                        event = "session_authentication_helper_finished",
                        credential = credential.name(),
                        cancelled
                    );
                    let slot = self.authentication.slot_mut(credential);
                    slot.active = None;
                    if count_as_refusal {
                        slot.rejections = slot.rejections.saturating_add(1);
                    }
                    slot.ready_at = Some(
                        crate::clock::behaviour()
                            + session_authentication_cooldown(slot.rejections),
                    );
                    if cancelled {
                        return;
                    }
                }
            }
        }
        let authentication::Update::Finished(mut outcome) = finished.update else {
            return;
        };
        if finished.token.is_some() {
            let slot = self.authentication.slot_mut(credential);
            match outcome {
                AuthenticationOutcome::Accepted => slot.rejections = 0,
                AuthenticationOutcome::Rejected { .. } => {
                    slot.rejections = slot.rejections.saturating_add(1);
                    outcome = AuthenticationOutcome::Rejected {
                        retry_after_micros: micros_of(session_authentication_cooldown(
                            slot.rejections,
                        )),
                    };
                }
                _ => {}
            }
            slot.ready_at =
                Some(crate::clock::behaviour() + session_authentication_cooldown(slot.rejections));
        }
        info!(
            event = "session_authentication_answered",
            credential = credential.name(),
            outcome = session_authentication_outcome_name(outcome)
        );
        self.dispatch_desktop_event(DesktopEvent::SessionAuthenticated {
            attempt: finished.attempt,
            outcome,
        });
    }

    fn answer_session_authentication(
        &self,
        credential: SessionCredential,
        attempt: u64,
        outcome: AuthenticationOutcome,
    ) {
        let _ = self.authentication.sender.send(FinishedAuthentication {
            credential,
            attempt,
            token: None,
            update: authentication::Update::Finished(outcome),
        });
    }

    /// Always replies asynchronously over the channel (never re-entrantly) regardless of
    /// Wayland/X11/broker owner, and even failed reads reply rather than dropping so a waiting
    /// shell paste does not hang forever.
    fn read_clipboard(&mut self, request: u64, mime_types: &[String]) {
        if let Err(error) = validate_clipboard_read(mime_types) {
            warn!(
                event = "clipboard_read_refused",
                error = %format_args!("{error:#}"),
                "the generation asked for a paste it could not be given"
            );
            self.answer_clipboard_read(request, None);
            return;
        }
        // The offer is what the seat is holding out to every pasting client,
        // whoever filled it, so one list answers the question for all three
        // kinds of owner.
        let chosen = self.wayland.clipboard_offer.as_ref().and_then(|offer| {
            mime_types
                .iter()
                .find(|mime_type| offer.mime_types.contains(mime_type))
                .cloned()
        });
        let Some(mime_type) = chosen else {
            info!(
                event = "clipboard_read_unoffered",
                asked = %mime_types.join(" "),
                "the desktop's clipboard holds none of the forms this read takes"
            );
            self.answer_clipboard_read(request, None);
            return;
        };
        let held = current_data_device_selection_userdata(&self.wayland.seat)
            .map(|held| ClipboardSelection::clone(&held));
        // Broker-composed selections are already held in memory, so only X11 or Wayland owners
        // require opening a pipe.
        let x11_owner = match held {
            Some(ClipboardSelection::Composed(contents)) => {
                // Serve broker-composed selections via the worker pipe too because spilled copies
                // require disk I/O.
                let _ = contents;
                self.read_derived_clipboard(request, mime_type);
                return;
            }
            Some(ClipboardSelection::X11(owner, _, _)) => Some(owner),
            // No compositor-held selection means a Wayland client owns it.
            None => None,
        };
        let Some(slot) = ClipboardReadSlot::claim() else {
            warn!(
                event = "clipboard_read_deferred",
                %mime_type,
                limit = MAX_CLIPBOARD_READERS,
                "the desktop is already waiting on that many selections"
            );
            self.answer_clipboard_read(request, None);
            return;
        };
        let (reader, writer) = match clipboard_pipe() {
            Ok(pipe) => pipe,
            Err(error) => {
                error!(
                    event = "clipboard_read_unopenable",
                    error = %format_args!("{error:#}")
                );
                self.answer_clipboard_read(request, None);
                return;
            }
        };
        match x11_owner {
            Some(owner) => {
                self.wayland.read_x11_selection(
                    SelectionTarget::Clipboard,
                    owner,
                    mime_type.clone(),
                    writer,
                );
            }
            None => {
                if let Err(error) = request_data_device_client_selection(
                    &self.wayland.seat,
                    mime_type.clone(),
                    writer,
                ) {
                    warn!(event = "clipboard_read_rejected", %mime_type, %error);
                    self.answer_clipboard_read(request, None);
                    return;
                }
            }
        }
        self.read_clipboard_transfer_off_thread(request, mime_type, reader, slot);
    }

    /// Routes derived media-type conversions through the same pipe and queue as regular app pastes;
    /// timed-out conversions return nothing.
    fn read_derived_clipboard(&mut self, request: u64, mime_type: String) {
        let Some(slot) = ClipboardReadSlot::claim() else {
            warn!(
                event = "clipboard_read_deferred",
                %mime_type,
                limit = MAX_CLIPBOARD_READERS,
                "the desktop is already waiting on that many selections"
            );
            self.answer_clipboard_read(request, None);
            return;
        };
        let (reader, writer) = match clipboard_pipe() {
            Ok(pipe) => pipe,
            Err(error) => {
                error!(
                    event = "clipboard_read_unopenable",
                    error = %format_args!("{error:#}")
                );
                self.answer_clipboard_read(request, None);
                return;
            }
        };
        let contents = match current_data_device_selection_userdata(&self.wayland.seat)
            .map(|held| ClipboardSelection::clone(&held))
        {
            Some(ClipboardSelection::Composed(contents)) => contents,
            _ => {
                self.answer_clipboard_read(request, None);
                return;
            }
        };
        self.wayland
            .serve_owned_clipboard(&contents, mime_type.clone(), writer);
        self.read_clipboard_transfer_off_thread(request, mime_type, reader, slot);
    }

    /// Must wait off the compositor thread: this loop drives the writing client's frame callbacks
    /// and round trips, so blocking here would deadlock the writer.
    fn read_clipboard_transfer_off_thread(
        &self,
        request: u64,
        mime_type: String,
        reader: OwnedFd,
        slot: ClipboardReadSlot,
    ) {
        let sender = self.clipboard_read_sender.clone();
        let started = thread::Builder::new()
            .name("seeddesk-clipboard-read".to_owned())
            .spawn(move || {
                let _slot = slot;
                let content = read_clipboard_transfer(reader, MAX_CLIPBOARD_TEXT_BYTES)
                    .and_then(clipboard_owned_text_of);
                let content = match content {
                    Ok(text) => {
                        info!(
                            event = "clipboard_read_served",
                            %mime_type,
                            bytes = text.len()
                        );
                        Some(ClipboardText { mime_type, text })
                    }
                    // An incomplete write from another process is a normal outcome, not a broker
                    // failure; tell the desktop there is nothing to paste.
                    Err(error) => {
                        warn!(
                            event = "clipboard_read_unfinished",
                            %mime_type,
                            error = %format_args!("{error:#}")
                        );
                        None
                    }
                };
                if sender
                    .send(FinishedClipboardRead { request, content })
                    .is_err()
                {
                    error!(
                        event = "clipboard_read_undeliverable",
                        "the clipboard answer channel is closed"
                    );
                }
            });
        if let Err(error) = started {
            error!(event = "clipboard_read_thread_failed", %error);
            self.answer_clipboard_read(request, None);
        }
    }

    fn answer_clipboard_read(&self, request: u64, content: Option<ClipboardText>) {
        if self
            .clipboard_read_sender
            .send(FinishedClipboardRead { request, content })
            .is_err()
        {
            error!(
                event = "clipboard_read_undeliverable",
                "the clipboard answer channel is closed"
            );
        }
    }

    pub(super) fn finish_clipboard_read(&mut self, finished: FinishedClipboardRead) {
        self.dispatch_desktop_event(DesktopEvent::ClipboardRead {
            request: finished.request,
            content: finished.content,
        });
    }
}

#[cfg(test)]
mod activation_context_tests {
    use super::*;

    #[test]
    fn local_response_activation_is_exact_one_use_and_never_survives_a_boundary() {
        let now = crate::clock::behaviour();
        let generation = ObservedProcess {
            pid: 42,
            start_ticks: 100,
        };
        for input in [
            LocalShellInput::Pointer { sequence: 17 },
            LocalShellInput::Key { serial: 18 },
        ] {
            let capture = || ResponseActivationContext::capture(generation.clone(), 9, input, now);
            let mut context = capture();
            assert!(context.take(&generation, 9, true, now));
            assert!(
                !context.take(&generation, 9, true, now),
                "one response batch cannot mint two tokens"
            );
            let mut context = capture();
            assert!(
                !context.take(
                    &ObservedProcess {
                        pid: 42,
                        start_ticks: 101
                    },
                    9,
                    true,
                    now
                ),
                "a replacement worker cannot inherit authority"
            );
            assert!(
                !context.take(&generation, 9, true, now),
                "refusal consumes authority too"
            );
            assert!(
                !capture().take(&generation, 10, true, now),
                "protection epoch changed"
            );
            assert!(
                !capture().take(&generation, 9, false, now),
                "locked response cannot carry intent"
            );
            assert!(
                !capture().take(&generation, 9, true, now + XDG_ACTIVATION_TOKEN_TTL),
                "delayed response cannot refresh physical intent"
            );
        }
        assert!(
            !ResponseActivationContext::default().take(&generation, 9, true, now),
            "Wake, Clock, catalog, remote and synthetic callbacks have no captured authority"
        );
        assert!(!ResponseActivationContext::capture(
            generation.clone(),
            9,
            LocalShellInput::Key { serial: 0 },
            now
        )
        .take(&generation, 9, true, now));
        let evidence = ResponseActivationContext::capture(
            generation.clone(),
            9,
            LocalShellInput::Key { serial: 19 },
            now,
        )
        .into_evidence()
        .unwrap();
        let mut delayed = ResponseActivationContext::default();
        delayed.admit(evidence);
        assert!(
            delayed.take(&generation, 9, true, now),
            "a validated delayed acceptance recovers only the original evidence"
        );
        delayed.admit(evidence);
        assert!(
            !delayed.take(&generation, 9, true, now),
            "a later ack in the same batch cannot rearm a consumed response"
        );
        let mut refused = ResponseActivationContext::default();
        assert!(!refused.take(&generation, 9, true, now));
        refused.admit(evidence);
        assert!(
            !refused.take(&generation, 9, true, now),
            "requesting before admission closes the response too"
        );
    }
}

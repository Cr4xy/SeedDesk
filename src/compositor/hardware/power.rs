use super::monitor_brightness::MonitorBrightness;
use super::power_controls::PowerControlMonitor;
use super::power_results::PowerResults;
use super::power_service::PowerMonitor;
use super::*;
use crate::desktop_protocol::{
    BrightnessKind, DisplayPower, PowerOperation, PowerOutcome, PowerResult,
};

pub(super) struct PowerRuntime {
    pub(super) automatic: super::automatic_display_runtime::AutomaticDisplayRuntime,
    monitor: PowerMonitor,
    controls: PowerControlMonitor,
    monitors: MonitorBrightness,
    pub(super) direct_results: PowerResults,
    sleep_request: Option<u64>,
    epoch: u64,
    resume: u64,
    wake_guard: WakeGuard,
    lock_frame_grace: Option<Instant>,
    /// The standing lock went up because the machine's services stopped answering. The person is
    /// told once they are back; it outlives a generation replaced behind the lock.
    precautionary_lock: bool,
    /// What the last power poll read of the broker's own state
    /// ([`Runtime::follow_power_inputs`]).
    followed: Option<PowerInputs>,
    /// How long the machine had slept at the broker's last wake
    /// ([`Runtime::lock_after_unseen_sleep`]).
    slept: Option<crate::clock::Slept>,
}

pub(in crate::compositor) const PRECAUTIONARY_LOCK_SUMMARY: &str =
    "The screen was locked as a precaution";
pub(in crate::compositor) const PRECAUTIONARY_LOCK_BODY: &str =
    "A system service stopped answering, so SeedDesk locked the screen to keep your session safe. Nothing was closed, and you can carry on.";

/// Names why the broker locked an unlocked session; the generation names the locks it raises
/// itself in the same words (`LockReason`).
fn log_session_lock(reason: &'static str) {
    info!(event = "session_locked", reason);
}

/// Everything of the broker's own state a power poll reads. The services'
/// observations wake the loop through their publications; a change of any
/// of these is the other reason to poll again.
#[derive(Clone, PartialEq)]
pub(super) struct PowerInputs {
    active: bool,
    capacity_exhausted: bool,
    inhibitor_flags: u32,
    idle_inhibited: bool,
    delivering: bool,
    lock_screen: bool,
    protection_interrupted: bool,
    sleep_request: Option<u64>,
    power: crate::desktop_protocol::PowerState,
    displays: Vec<crate::desktop_protocol::DesktopDisplay>,
}

#[derive(Default)]
struct WakeGuard {
    /// Pointer and touch wake gestures must not activate unseen controls.
    until: Option<Instant>,
    /// System resume also owns keyboard input. Display wake alone leaves
    /// the keyboard live so generation policy can accept a passphrase.
    keyboard_until: Option<Instant>,
    keys: std::collections::BTreeSet<(String, u32)>,
    buttons: std::collections::BTreeSet<u32>,
    touches: usize,
    tablets: std::collections::BTreeSet<(u64, u64)>,
    gesture: bool,
}

impl PowerRuntime {
    pub(super) fn set_active(&self, active: bool) {
        if !active {
            self.automatic.deactivate();
        }
        self.monitor.set_active(active);
        self.controls.set_active(active);
        self.monitors.set_active(active);
    }

    pub(super) fn follow_login(&self, login: &str, greeter_seat: Option<&str>) {
        self.monitor.follow_login(login, greeter_seat);
    }
    /// Uses `HeadlessStart::power_services` (logind/UPower stand-ins, backlight tree, single login,
    /// and optional display-manager seat); without it, headless sessions have no logind or
    /// backlight and never see sleep or lock.
    #[cfg(test)]
    pub(super) fn headless(harness: &super::headless::generations::SessionHarness) -> Self {
        Self {
            automatic: super::automatic_display_runtime::AutomaticDisplayRuntime::inert(),
            monitor: match harness.power_services() {
                Some(services) => {
                    let monitor =
                        PowerMonitor::harnessed(services.bus.clone(), services.backlights.clone());
                    monitor.follow_login(
                        super::headless::power_services::LOGIN_ID,
                        services.greeter_seat.as_deref(),
                    );
                    monitor
                }
                None => PowerMonitor::inert(),
            },
            controls: match harness.power_services() {
                Some(services) => PowerControlMonitor::harnessed(
                    services.bus.clone(),
                    services.keyboard_leds.clone(),
                    super::headless::power_services::LOGIN_ID,
                ),
                None => PowerControlMonitor::inert(),
            },
            monitors: MonitorBrightness::inert(),
            direct_results: PowerResults::default(),
            sleep_request: None,
            epoch: 0,
            resume: 0,
            wake_guard: WakeGuard::default(),
            lock_frame_grace: None,
            precautionary_lock: false,
            followed: None,
            slept: crate::clock::slept(),
        }
    }

    /// What the power-service thread last published, before the loop has
    /// taken it: a headless test waits on it to act while the thread has
    /// seen something the broker has not yet answered.
    #[cfg(test)]
    pub(super) fn service_state(&self) -> crate::desktop_protocol::PowerState {
        self.monitor.snapshot()
    }

    #[cfg(test)]
    pub(super) fn pending_login_requests(&self) -> super::power_service::LoginRequestBatch {
        self.monitor.login_requests.peek()
    }

    #[cfg(test)]
    pub(super) fn service_publications(&self) -> std::sync::Arc<seeddesk_wait::Wake> {
        self.monitor.publications()
    }

    /// Waits until `settled` holds of the power service's queries awaiting an answer.
    #[cfg(test)]
    pub(super) fn wait_until_outstanding(
        &self,
        what: &str,
        guard: &impl seeddesk_wait::Bound,
        settled: impl FnMut(&[&'static str]) -> bool,
    ) {
        self.monitor.wait_until_outstanding(what, guard, settled);
    }

    #[cfg(test)]
    pub(super) fn service_checkpoint(&self) -> super::power_service::ServiceCheckpoint {
        self.monitor.checkpoint()
    }

    pub fn new() -> Self {
        Self {
            automatic: super::automatic_display_runtime::AutomaticDisplayRuntime::new(),
            monitor: PowerMonitor::start(),
            controls: PowerControlMonitor::start(),
            monitors: MonitorBrightness::start(),
            direct_results: PowerResults::default(),
            sleep_request: None,
            epoch: 0,
            resume: 0,
            wake_guard: WakeGuard::default(),
            lock_frame_grace: None,
            precautionary_lock: false,
            followed: None,
            slept: crate::clock::slept(),
        }
    }
}

impl Runtime {
    fn power_inputs(&self) -> PowerInputs {
        let control = &self.wayland.desktop_application_session_control;
        PowerInputs {
            active: self.session.is_active() && !self.input_suspended,
            capacity_exhausted: control.capacity_exhausted,
            inhibitor_flags: control
                .inhibitors
                .iter()
                .fold(0, |flags, inhibitor| flags | inhibitor.flags),
            idle_inhibited: !self.wayland.idle_inhibitors().is_empty(),
            delivering: self.desktop_restored && self.wayland.desktop_error.is_none(),
            lock_screen: self.wayland.desktop_appearance.lock_screen,
            protection_interrupted: self.wayland.desktop.protection_interrupted,
            sleep_request: self.power.sleep_request,
            power: self.wayland.desktop_power.clone(),
            displays: self.display_inventory(),
        }
    }

    /// Polls power again when the broker's own state it reads has changed
    /// since the last poll, so the session loop needs no power timer.
    pub(super) fn follow_power_inputs(&mut self) {
        let inputs = self.power_inputs();
        if self.power.followed.as_ref() != Some(&inputs) {
            self.poll_power();
        }
    }

    pub(super) fn power_deadline(&self) -> Option<Instant> {
        self.has_pending_lock_frames()
            .then_some(self.power.lock_frame_grace)
            .flatten()
    }

    fn has_pending_lock_frames(&self) -> bool {
        let kms = self.devices.values().any(|device| {
            device
                .surfaces
                .values()
                .any(|surface| surface.pending_lock_frame)
        });
        #[cfg(test)]
        let virtual_pending = self
            .virtual_outputs
            .values()
            .any(|surface| surface.pending_lock_frame);
        #[cfg(not(test))]
        let virtual_pending = false;
        kms || virtual_pending
    }

    fn pending_lock_frame_keys(&self) -> Vec<OutputKey> {
        self.sorted_surface_keys()
            .into_iter()
            .filter(|key| {
                self.surface(*key)
                    .is_some_and(|surface| surface.pending_lock_frame)
            })
            .collect()
    }

    fn arm_pending_lock_frames(&mut self) -> bool {
        let mut armed = false;
        for device in self.devices.values_mut() {
            for surface in device.surfaces.values_mut() {
                surface.pending_lock_frame = true;
                armed = true;
            }
        }
        #[cfg(test)]
        for surface in self.virtual_outputs.values_mut() {
            surface.pending_lock_frame = true;
            armed = true;
        }
        armed
    }

    fn clear_all_pending_lock_frames(&mut self) {
        self.power.lock_frame_grace = None;
        for device in self.devices.values_mut() {
            for surface in device.surfaces.values_mut() {
                surface.pending_lock_frame = false;
            }
        }
        #[cfg(test)]
        for surface in self.virtual_outputs.values_mut() {
            surface.pending_lock_frame = false;
        }
    }

    pub(super) fn clear_lock_frame_grace_if_satisfied(&mut self) {
        if !self.has_pending_lock_frames() {
            self.power.lock_frame_grace = None;
        }
    }

    /// These sources wake the loop for a power poll whenever a power service
    /// publishes an observation, a result or a login request; what the
    /// broker itself changes is followed by [`Runtime::follow_power_inputs`].
    pub(super) fn register_power_publications(&self) -> Result<()> {
        for wake in [
            self.power.monitor.publications(),
            self.power.controls.publications(),
            self.power.monitors.publications(),
        ]
        .into_iter()
        .chain(self.power.automatic.publications())
        {
            let clear = Arc::clone(&wake);
            self.loop_handle
                .insert_source(
                    Generic::new(wake, Interest::READ, Mode::Level),
                    move |_, _, runtime| {
                        clear.clear()?;
                        runtime.poll_power();
                        Ok(PostAction::Continue)
                    },
                )
                .map_err(|error| anyhow!("insert power-control publication: {error}"))?;
        }
        Ok(())
    }

    pub(super) fn poll_power(&mut self) {
        self.poll_power_once();
        // An event this poll handed the generation can have yielded to protection raised after the
        // poll read the power services. The observation naming that boundary is published before
        // protection is raised, so polling again secures and settles it; restoring first would
        // meet the protection still pending and give the desktop up.
        if self.wayland.desktop.protection_interrupted
            && super::power_service::SESSION_PROTECTION.is_pending()
        {
            self.poll_power_once();
        }
        self.restore_after_protection();
        self.power.followed = Some(self.power_inputs());
    }

    /// Replaces a generation whose exchange yielded to session protection once that protection
    /// stands. Protection raised again since then waits for the poll its publication wakes.
    fn restore_after_protection(&mut self) {
        if !self.wayland.desktop.protection_interrupted
            || super::power_service::SESSION_PROTECTION.is_pending()
        {
            return;
        }
        // One recovery attempt for this interrupted exchange. Failure keeps the protected curtain
        // and the ordinary reload escape.
        self.wayland.desktop.protection_interrupted = false;
        match self.restore_interrupted_desktop() {
            Ok(()) => {}
            Err(error) if super::generation_worker::yielded_to_session_protection(&error) => {
                // A newer boundary interrupted the restore itself: the poll that protects it
                // tries again.
                self.wayland.desktop.protection_interrupted = true;
                info!(event = "power_desktop_restore_yielded");
            }
            Err(error) => {
                self.clear_failed_locked_restore();
                error!(event = "power_desktop_restore_failed", error = %error);
            }
        }
    }

    fn poll_power_once(&mut self) {
        let active = self.session.is_active() && !self.input_suspended;
        let control = &self.wayland.desktop_application_session_control;
        self.power.monitor.set_active(active);
        self.power.monitor.desired.set_sleep_inhibited(
            control.capacity_exhausted
                || control
                    .inhibitors
                    .iter()
                    .any(|i| i.flags & crate::session_control::INHIBIT_SUSPEND != 0),
        );
        self.power.monitor.desired.set_idle_inhibited(
            control.capacity_exhausted
                || control
                    .inhibitors
                    .iter()
                    .any(|i| i.flags & crate::session_control::INHIBIT_IDLE != 0)
                || !self.wayland.idle_inhibitors().is_empty(),
        );
        let previous = self.wayland.desktop_power.clone();
        let mut state = self.power.monitor.snapshot();
        let mut results = Vec::new();
        if self.desktop_restored && self.wayland.desktop_error.is_none() {
            results.extend(self.power.monitor.take_results());
            results.extend(self.power.controls.take_results());
            results.extend(self.power.monitors.take_results());
            results.extend(self.power.direct_results.drain());
            results.extend(self.power.automatic.results());
        }
        if state.sleep_epoch != self.power.epoch
            || state.resume_serial != self.power.resume
            || results
                .iter()
                .any(|result| Some(result.request) == self.power.sleep_request)
        {
            self.power.sleep_request = None;
        }
        let awake = active
            && !state.preparing
            && state.sleep_epoch == self.power.epoch
            && self.power.sleep_request.is_none();
        self.power.controls.set_active(awake);
        self.power
            .monitors
            .set_active(awake && previous.display_power == DisplayPower::On);
        self.power
            .monitors
            .update_outputs(&self.display_inventory());
        self.refresh_automatic_display_resources(
            awake && previous.display_power == DisplayPower::On,
        );
        let controls = self.power.controls.snapshot();
        let monitors = self.power.monitors.snapshot();
        state.power_profiles = controls.profiles;
        state.brightness_controls = controls.keyboard_controls;
        state.brightness_controls.extend(monitors.controls);
        state.sensors = self.power.automatic.sensor_state();
        state.panel_backlights = self.power.automatic.panel_state();
        for backlight in &mut state.backlights {
            if let Some(panel) = state
                .panel_backlights
                .iter()
                .find(|panel| panel.legacy_id == backlight.id)
            {
                backlight.percent = ((u64::from(panel.level) * 100 + u64::from(panel.maximum) / 2)
                    / u64::from(panel.maximum)) as u8;
            }
        }
        state.session_active = active;
        state.display_power = previous.display_power;
        state.lock_required = previous.lock_required;
        state.unlock_requested = previous.unlock_requested;
        state.switch_user_available =
            self.power.monitor.greeter_available() && !self.user_switch_inhibited();
        state.last_result = [
            previous.last_result,
            state.last_result,
            controls.last_result,
            monitors.last_result,
        ]
        .into_iter()
        .flatten()
        .chain(results.iter().copied())
        .max_by_key(|result| result.request);
        let preparation = state.sleep_epoch != self.power.epoch;
        let resume = state.resume_serial != self.power.resume;
        self.power.epoch = state.sleep_epoch;
        self.power.resume = state.resume_serial;
        self.wayland.desktop_power = state;
        self.answer_login_requests();
        if preparation || resume {
            let disturbed = preparation && self.power.monitor.disturbed(self.power.epoch);
            let locked = self.session_locked();
            let secured = self.protect_power_transition();
            info!(
                event = "power_sleep_boundary",
                epoch = self.power.epoch,
                preparing = preparation && !disturbed,
                disturbed,
                resumed = resume,
                secured
            );
            if !locked {
                self.power.precautionary_lock = disturbed;
                log_session_lock(match (disturbed, preparation) {
                    (true, _) => "disturbance",
                    (false, true) => "sleep",
                    (false, false) => "resume",
                });
            }
            if preparation && secured {
                // The hardware curtain and capture revocation stand before
                // the descriptor can be dropped, without waiting for a worker.
                self.power.monitor.desired.prepare(self.power.epoch);
            }
            super::power_service::SESSION_PROTECTION.settle();
            if resume {
                self.power.wake_guard.until =
                    Some(crate::clock::behaviour() + Duration::from_millis(500));
                self.power.wake_guard.keyboard_until = self.power.wake_guard.until;
                if let Err(error) = self.set_output_power(DisplayPower::On) {
                    error!(event = "power_resume_display_failed", error = %error);
                }
            }
        }
        if previous != self.wayland.desktop_power && self.desktop_restored {
            #[cfg(test)]
            if let Some(harness) = self.application_session.harness.as_deref() {
                harness.before_power_changed();
            }
            self.dispatch_desktop_event(DesktopEvent::PowerChanged);
        }
        for result in results {
            self.dispatch_desktop_event(DesktopEvent::PowerCompleted { result });
        }
        self.tell_precautionary_lock();
    }

    /// Whether the lock screen, or the protection that raises it, stands.
    fn session_locked(&self) -> bool {
        self.wayland.desktop_appearance.lock_screen || self.wayland.desktop_power.lock_required
    }

    /// Tells the person, once they unlocked, that nobody locked the screen: a lock they did not
    /// ask for otherwise looks like a crash or an intruder.
    fn tell_precautionary_lock(&mut self) {
        if !self.power.precautionary_lock
            || self.session_locked()
            || !self.desktop_restored
            || self.wayland.desktop_error.is_some()
        {
            return;
        }
        self.power.precautionary_lock = false;
        self.dispatch_desktop_event(DesktopEvent::OperationalNotice {
            summary: PRECAUTIONARY_LOCK_SUMMARY.to_owned(),
            body: PRECAUTIONARY_LOCK_BODY.to_owned(),
        });
    }

    /// Fallback lock on resume when [`crate::clock::slept`] grew without a prior power-service
    /// sleep (e.g. refused bus, stalled/restarted logind, inhibitor override, or direct kernel
    /// sleep).
    /// Must run first after every wake, before dispatching input, so post-resume input never
    /// reaches an unlocked session.
    pub(in crate::compositor) fn lock_after_unseen_sleep(&mut self) {
        let slept = crate::clock::slept();
        let previous = std::mem::replace(&mut self.power.slept, slept);
        let Some(asleep) = slept
            .zip(previous)
            .and_then(|(slept, previous)| slept.since(previous))
        else {
            return;
        };
        if self.wayland.desktop_appearance.lock_screen || self.wayland.desktop_power.lock_required {
            return;
        }
        info!(event = "unseen_sleep_locked", slept_ms = asleep.as_millis());
        self.protect_session_for_lock();
        log_session_lock("unseen_sleep");
        // The generation raises its lock screen on the protection it is
        // shown, as for a lock the machine asked for.
        if self.desktop_restored && self.wayland.desktop_error.is_none() {
            self.dispatch_desktop_event(DesktopEvent::PowerChanged);
        }
    }

    /// Applies pending logind lock/unlock requests and reports whether the lock screen stands; a
    /// lock protects the session with displays left on until the generation draws its lock screen.
    /// An unlock is forwarded to the generation only while the lock screen stands and retired once
    /// gone; the generation decides whether it lifts the lock.
    fn answer_login_requests(&mut self) {
        let lock_screen = self.wayland.desktop_appearance.lock_screen;
        let pending = self.power.monitor.login_requests.take();
        let lock_seen = pending.lock_seen();
        let trailing_unlock = pending.trailing_unlock();
        if lock_seen {
            info!(event = "login_lock_requested", lock_screen);
            let unlock_pending =
                std::mem::replace(&mut self.wayland.desktop_power.unlock_requested, false);
            if !self.wayland.desktop_power.lock_required {
                if !lock_screen {
                    self.protect_session_for_lock();
                    log_session_lock("login_request");
                } else if unlock_pending && !trailing_unlock {
                    // Cancel in-flight unlock without arming lock-frame clear grace over the
                    // standing lock picture.
                    self.protect_session(false);
                }
            }
        }
        if trailing_unlock {
            info!(event = "login_unlock_requested", lock_screen);
            if lock_screen && !self.wayland.desktop_power.lock_required {
                self.wayland.desktop_power.unlock_requested = true;
            }
        }
        if !lock_screen {
            self.wayland.desktop_power.unlock_requested = false;
        }
        let previous = self.power.monitor.desired.set_locked(lock_screen);
        if previous != lock_screen {
            self.publish_application_session_status(lock_screen);
        }
    }

    /// Asks the display manager for its greeter; refused when the desktop is unlocked so an
    /// unlocked session is never left behind the greeter.
    pub(super) fn switch_user(&mut self) {
        if self.user_switch_inhibited() {
            warn!(
                event = "switch_user_refused",
                "an application is holding this login for work that needs its active user"
            );
            return;
        }
        if !self.power.monitor.greeter_available() {
            warn!(
                event = "switch_user_refused",
                "no display manager that offers a greeter opened this login"
            );
            return;
        }
        if !self.wayland.desktop_appearance.lock_screen {
            warn!(
                event = "switch_user_refused",
                "the greeter is shown only from behind the lock screen"
            );
            return;
        }
        info!(event = "switch_user_requested");
        self.power.monitor.request_greeter();
    }

    fn user_switch_inhibited(&self) -> bool {
        self.wayland
            .desktop_application_session_control
            .capacity_exhausted
            || self
                .wayland
                .desktop_application_session_control
                .inhibitors
                .iter()
                .any(|inhibitor| inhibitor.flags & crate::session_control::INHIBIT_USER_SWITCH != 0)
    }

    fn protect_power_transition(&mut self) -> bool {
        self.protect_session(true)
    }

    /// Applies pre-sleep curtain, capture revocation, and input reset for a machine-requested lock
    /// while leaving displays on for the lock screen.
    fn protect_session_for_lock(&mut self) {
        self.arm_lock_frame_grace();
        self.protect_session(false);
    }

    /// Gives every lit display 500 ms on any lock (machine- or desktop-initiated) to queue its
    /// first lock frame.
    /// Displays that miss the deadline have scanout cleared (`maintain_lock_frame_grace`) so
    /// pre-lock contents never remain visible.
    pub(in crate::compositor) fn arm_lock_frame_grace(&mut self) {
        self.power.lock_frame_grace = self
            .arm_pending_lock_frames()
            .then(|| crate::clock::behaviour() + Duration::from_millis(500));
    }

    /// Preserves lock protection across a generation replacement when the last adopted scene showed
    /// the lock screen, since lock state is private to the generation and canonical restore alone
    /// would boot unlocked.
    /// Requires password unlock on the replacement while keeping the existing on-screen lock image
    /// without arming scanout-clear grace.
    pub(in crate::compositor) fn keep_session_locked(&mut self) {
        if !self.wayland.desktop_appearance.lock_screen || self.wayland.desktop_power.lock_required
        {
            return;
        }
        let secured = self.protect_session(false);
        info!(event = "session_lock_kept", secured);
    }

    /// Preserves a desktop-initiated lock (Super+L, menu, lid, idle) when the generation reply
    /// carrying it is refused, stale, or failed.
    /// Raises lock protection on an unlocked desktop so windows clear immediately and the next
    /// generation request brings the lock curtain; no-op if already locked.
    pub(in crate::compositor) fn keep_proposed_lock(&mut self, reason: &'static str) -> bool {
        if self.wayland.desktop_appearance.lock_screen || self.wayland.desktop_power.lock_required {
            return false;
        }
        self.protect_session_for_lock();
        info!(event = "session_lock_kept", reason);
        true
    }

    /// Checked after this turn's drawing. A same-turn submission clears that
    /// surface's pending flag first, so no timer or stale page-flip completion
    /// can clear a surface that already queued its lock frame.
    pub(super) fn maintain_lock_frame_grace(&mut self) {
        if !(self.wayland.desktop_power.lock_required
            || self.wayland.desktop_appearance.lock_screen)
        {
            self.clear_all_pending_lock_frames();
            return;
        }
        let pending = self.pending_lock_frame_keys();
        if pending.is_empty() {
            self.power.lock_frame_grace = None;
            return;
        }
        if self
            .power
            .lock_frame_grace
            .is_some_and(|due| crate::clock::behaviour() >= due)
        {
            self.power.lock_frame_grace = None;
            self.clear_pending_lock_surfaces(&pending);
        }
    }

    pub(super) fn clear_failed_locked_restore(&mut self) {
        self.clear_all_pending_lock_frames();
        let keys = self.sorted_surface_keys();
        self.clear_lock_surfaces(&keys);
    }

    fn clear_pending_lock_surfaces(&mut self, keys: &[OutputKey]) {
        for &key in keys {
            if let Some(surface) = self.surface_mut(key) {
                surface.pending_lock_frame = false;
            }
        }
        self.clear_lock_surfaces(keys);
    }

    fn clear_lock_surfaces(&mut self, keys: &[OutputKey]) {
        if let Err(error) = self.clear_owned_scanout_for(keys) {
            error!(event = "power_curtain_failed", %error);
        }
        if !keys.is_empty()
            && self.session.is_active()
            && !self.input_suspended
            && self.wayland.desktop_power.display_power != DisplayPower::Off
        {
            // Security clear retires frame era; recover renderer custody only without talking to a
            // worker.
            if let Err(error) = self.restore_power_output_color_resources_for(keys) {
                warn!(event = "lock_color_recovery_unavailable", %error);
            }
        }
        // Full damage prevents unchanged lock content from being suppressed after scanout clear.
        for &key in keys {
            if let Some(surface) = self.surface_mut(key) {
                surface.flip.damaged();
            }
        }
        self.draw_damaged_outputs();
    }

    /// Raises the curtain over the session and ends everything that must not
    /// reach behind it, powering the displays off first when `darken` says the
    /// machine is about to stop. Returns whether the session is secured.
    fn protect_session(&mut self, darken: bool) -> bool {
        self.recovery_lock.set_locked(true);
        self.wayland.desktop_power.lock_required = true;
        self.sync_private_input();
        self.wayland.desktop_power.unlock_requested = false;
        // Typing that was waiting for the generation is never delivered
        // behind the curtain, and a request the generation is still answering
        // is given up on: the curtain cannot wait for it.
        self.wayland.stop_keyboard_delivery(true, true);
        self.drop_queued_keys();
        self.drop_queued_world_voices();
        self.withhold_world_pointer();
        self.interrupt_desktop_work_for_protection();
        self.wayland
            .discard_keyboard_hold(keyboard_hold::HoldDiscard::SessionProtected);
        self.wayland.release_pointer_hold();
        self.wayland.retire_assisted_pointer();
        self.wayland.clear_retained_input();
        let keyboard = self.wayland.keyboard.clone();
        keyboard.set_focus(&mut self.wayland, None, SERIAL_COUNTER.next_serial());
        self.revoke_all_service_sockets();
        self.wayland.desktop_appearance.scene_plane = ScenePlane::Exclusive;
        self.close_capture_sources_before(
            CAPTURE_FINALIZATION.deadline(Duration::from_millis(100)),
        );
        self.stop_all_service_captures();
        // Sleep clears scanout synchronously. An awake machine lock allows
        // its lock frame to arrive first, with the one-shot grace above.
        if darken {
            self.clear_all_pending_lock_frames();
        }
        if darken {
            if let Err(error) = self.set_output_power(DisplayPower::Off) {
                error!(event = "power_curtain_failed", error = %error);
                // Keep sleep delay held if scanout off fails; logind's max delay bounds it.
                return false;
            }
        }
        self.input_routing.physical.clear();
        self.input_routing.clear_native();
        let held = std::mem::take(&mut self.pressed_keys);
        for keys in held.into_values() {
            for key in keys {
                keyboard.input(
                    &mut self.wayland,
                    key,
                    KeyState::Released,
                    SERIAL_COUNTER.next_serial(),
                    0,
                    |_, _, _| FilterResult::Intercept(()),
                );
            }
        }
        self.wayland.intercepted_keys.clear();
        let pointer = self.wayland.pointer.clone();
        pointer.unset_grab(&mut self.wayland, SERIAL_COUNTER.next_serial(), 0);
        let location = self.model.pointer();
        pointer.motion(
            &mut self.wayland,
            None,
            &SeatMotionEvent {
                location: SmithayPoint::from((location.x, location.y)),
                serial: SERIAL_COUNTER.next_serial(),
                time: 0,
            },
        );
        self.wayland.held_pointer_presses.clear();
        for button in std::mem::take(&mut self.wayland.pressed_pointer_buttons) {
            pointer.button(
                &mut self.wayland,
                &SeatButtonEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: 0,
                    button,
                    state: ButtonState::Released,
                },
            );
        }
        // A swipe the desktop was following ends with the curtain, given up,
        // so that nothing it was moving is left standing half way.
        if std::mem::take(&mut self.wayland.desktop_swipe) {
            self.dispatch_touchpad_swipe(
                crate::desktop_protocol::TouchpadSwipeStage::End { cancelled: true },
                0,
            );
        }
        if let Some(time) = self.wayland.pointer_swipe_routed.take() {
            pointer.gesture_swipe_end(
                &mut self.wayland,
                &SeatGestureSwipeEndEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    cancelled: true,
                },
            );
        }
        if let Some(time) = self.wayland.pointer_pinch_routed.take() {
            pointer.gesture_pinch_end(
                &mut self.wayland,
                &SeatGesturePinchEndEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                    cancelled: true,
                },
            );
        }
        pointer.frame(&mut self.wayland);
        self.wayland.pressed_pointer_origin = None;
        self.wayland.modal_pointer_buttons.clear();
        self.wayland.triggered_pointer_buttons.clear();
        self.wayland.touch.clone().cancel(&mut self.wayland);
        true
    }

    fn restore_interrupted_desktop(&mut self) -> Result<()> {
        self.finish_outstanding_desktop_work();
        self.close_active_desktop_service_requests();
        self.update_desktop_environment();
        // The interrupted generation's own state stays with it: the
        // replacement raises the curtain from the canonical desktop alone.
        let before = self.wayland.desktop_snapshot_for_generation();
        let mut worker = DesktopWorker::start(
            &self.wayland.desktop.path,
            &self.application_session,
            self.broker_mount_namespace.as_raw_fd(),
            self.login_session
                .as_ref()
                .map(LoginSession::generation_cgroup_procs),
        )?;
        if worker.manifest != self.wayland.desktop.manifest {
            bail!("the retained desktop executable changed");
        }
        worker.expect_runtime_export_epoch(self.wayland.desktop.runtime_export_epoch());
        let restored = worker.restore(&before, &self.repository_catalog)?;
        let restored = Self::validated_migration(&before, restored)?;
        if restored.appearance.scene_plane != ScenePlane::Exclusive
            || restored.focused_window.is_some()
        {
            bail!("restored desktop did not establish the required lock curtain");
        }
        self.apply_keyboard_if_changed(worker.keyboard_after_restore())?;
        if let Err(error) =
            worker.commit_runtime_exports(self.wayland.desktop.runtime_export_epoch())
        {
            self.apply_keyboard_if_changed(&self.wayland.desktop.keyboard_after_restore().clone())?;
            return Err(error);
        }
        self.apply_desktop_state(&restored);
        self.desktop_store.generation_restored();
        let mut previous = std::mem::replace(&mut self.wayland.desktop, worker);
        previous.stop();
        self.wayland.desktop_error = None;
        self.wayland.desktop_failure_shape = None;
        self.desktop_generation_recovered_externally();
        info!(
            event = "power_desktop_restored",
            windows = self.wayland.windows.len()
        );
        Ok(())
    }

    pub(super) fn handle_power_operation(&mut self, operation: PowerOperation) {
        if crate::desktop_protocol::validate_power_operation(&operation).is_err() {
            return;
        }
        let request = match operation.request() {
            None => {
                match operation {
                    PowerOperation::Sensors { subscription } => {
                        self.subscribe_display_sensors(subscription)
                    }
                    PowerOperation::AskSleepModes => self.power.monitor.desired.ask_sleep_modes(),
                    PowerOperation::ClaimLid { enabled } => {
                        self.power.monitor.desired.set_claim_lid(enabled)
                    }
                    _ => {}
                }
                return;
            }
            Some(request) => request,
        };
        if !self.power.direct_results.reserve(request) {
            let result = PowerResult {
                request,
                outcome: PowerOutcome::Busy,
            };
            self.wayland.desktop_power.last_result = Some(result);
            self.dispatch_desktop_event(DesktopEvent::PowerCompleted { result });
            return;
        }
        let outcome = match &operation {
            PowerOperation::Display { power, .. } => {
                if *power != DisplayPower::On
                    && (self.wayland.desktop_appearance.scene_plane != ScenePlane::Exclusive
                        || self.wayland.focused_window.is_some())
                {
                    PowerOutcome::Failed
                } else if self.set_output_power(*power).is_ok() {
                    PowerOutcome::Accepted
                } else {
                    PowerOutcome::Failed
                }
            }
            PowerOperation::Suspend { .. } | PowerOperation::Sleep { .. }
                if self.wayland.desktop_appearance.scene_plane != ScenePlane::Exclusive
                    || self.wayland.focused_window.is_some() =>
            {
                PowerOutcome::Failed
            }
            PowerOperation::Suspend { .. } | PowerOperation::Sleep { .. } => {
                self.power.automatic.deactivate();
                self.power.controls.set_active(false);
                self.power.monitors.set_active(false);
                self.close_capture_sources_before_exclusive();
                self.revoke_all_service_sockets();
                self.stop_all_service_captures();
                if self.power.monitor.submit(operation) {
                    self.power.sleep_request = Some(request);
                    self.power.direct_results.discard(request);
                    return;
                }
                PowerOutcome::Busy
            }
            PowerOperation::Brightness { .. } | PowerOperation::ChargeThreshold { .. } => {
                if matches!(&operation, PowerOperation::Brightness { .. })
                    && self.power.automatic.submit_panel(&operation)
                {
                    self.power.direct_results.discard(request);
                    return;
                }
                if self.power.monitor.submit(operation) {
                    self.power.direct_results.discard(request);
                    return;
                }
                PowerOutcome::Busy
            }
            PowerOperation::DeviceBrightness { device, .. } => {
                if device.starts_with("panel:") {
                    if self.power.automatic.submit_panel(&operation) {
                        self.power.direct_results.discard(request);
                        return;
                    }
                    PowerOutcome::DeviceChanged
                } else {
                    let kind = self
                        .wayland
                        .desktop_power
                        .brightness_controls
                        .iter()
                        .find(|control| control.id == *device)
                        .map(|control| control.kind);
                    let submitted = match kind {
                        Some(BrightnessKind::Keyboard) => self.power.controls.submit(operation),
                        Some(BrightnessKind::Monitor) => self.power.monitors.submit(operation),
                        None => false,
                    };
                    if submitted {
                        self.power.direct_results.discard(request);
                        return;
                    }
                    if kind.is_none() {
                        PowerOutcome::DeviceChanged
                    } else {
                        PowerOutcome::Busy
                    }
                }
            }
            PowerOperation::PanelBrightness { target, .. } => {
                let usable = self.session.is_active()
                    && !self.input_suspended
                    && !self.wayland.desktop_power.preparing
                    && self.wayland.desktop_power.display_power == DisplayPower::On
                    && self.wayland.desktop_appearance.scene_plane
                        != crate::desktop_protocol::ScenePlane::Exclusive
                    && self.display_trial.is_none()
                    && self.display_save.is_none()
                    && self
                        .display_inventory()
                        .iter()
                        .any(|display| target.matches_display(display));
                if usable && self.power.automatic.submit_panel(&operation) {
                    self.power.direct_results.discard(request);
                    return;
                }
                PowerOutcome::Unavailable
            }
            PowerOperation::RefreshBrightness {
                kind: BrightnessKind::Monitor,
                ..
            } => {
                if self.power.monitors.refresh(request) {
                    self.power.direct_results.discard(request);
                    return;
                }
                PowerOutcome::Busy
            }
            PowerOperation::RefreshBrightness {
                kind: BrightnessKind::Keyboard,
                ..
            }
            | PowerOperation::Profile { .. } => {
                if self.power.controls.submit(operation) {
                    self.power.direct_results.discard(request);
                    return;
                }
                PowerOutcome::Busy
            }
            PowerOperation::ClaimLid { .. }
            | PowerOperation::Sensors { .. }
            | PowerOperation::AskSleepModes => unreachable!(),
        };
        let result = PowerResult { request, outcome };
        self.wayland.desktop_power.last_result = Some(result);
        self.power.direct_results.complete(result);
        // Defer reply to next poll to avoid recursive generation exchange mid-batch.
    }

    fn set_output_power(&mut self, power: DisplayPower) -> Result<()> {
        if power != DisplayPower::On {
            self.power.automatic.deactivate();
            self.power.monitors.set_active(false);
        }
        if !self.session.is_active() || self.input_suspended {
            // Remember the requested state without touching another VT's KMS.
            self.wayland.desktop_power.display_power = power;
            return Ok(());
        }
        if power == DisplayPower::Off {
            self.clear_owned_scanout()?;
        } else if self.wayland.desktop_power.display_power == DisplayPower::Off {
            self.remember_output_color_inventory();
            for device in self.devices.values_mut() {
                for surface in device.surfaces.values_mut() {
                    surface.managed().reset_buffers();
                    abandon_surface_frame(surface);
                }
            }
            self.damage_all_outputs();
        }
        #[cfg(test)]
        if power != DisplayPower::Off
            && self.wayland.desktop_power.display_power == DisplayPower::Off
        {
            // Virtual readbacks have the same render lifetime boundary as the
            // physical clear/reset above, including Off followed by On before
            // the test chooses to complete its outstanding submission.
            for surface in self.virtual_outputs.values_mut() {
                surface.frame_observation.invalidate();
                surface.displayed_client_buffers.clear();
            }
        }
        if power != DisplayPower::Off
            && (self.wayland.desktop_power.display_power == DisplayPower::Off
                || self.sorted_surface_keys().into_iter().any(|key| {
                    self.surface(key)
                        .is_some_and(|surface| surface.color_resume_inventory.is_some())
                }))
        {
            // Clearing/resetting retires physical color proof together with
            // the frame era. Restore accepted resources before the first draw.
            self.restore_power_output_color_resources()?;
        }
        self.wayland.desktop_power.display_power = power;
        info!(event = "power_display_changed", power = ?power);
        Ok(())
    }

    /// Clear every owned output while this VT is active, attempting the
    /// remaining surfaces after a failure. This does not change logical power.
    fn clear_owned_scanout(&mut self) -> Result<()> {
        let keys = self.sorted_surface_keys();
        let result = self.clear_owned_scanout_for(&keys);
        self.clear_lock_frame_grace_if_satisfied();
        result
    }

    fn clear_owned_scanout_for(&mut self, keys: &[OutputKey]) -> Result<()> {
        if !self.session.is_active() || self.input_suspended || keys.is_empty() {
            return Ok(());
        }
        // Every scanout clear retires physical color custody, including a
        // lock fallback that deliberately leaves logical display power On.
        self.remember_output_color_inventory_for(keys);
        #[cfg(test)]
        if let Some(harness) = self.application_session.harness.as_deref() {
            harness.before_output_clear(&self.wayland);
        }
        let mut failure = None;
        for &key in keys {
            match key {
                OutputKey::Kms(node, crtc) => {
                    if let Some(surface) = self
                        .devices
                        .get_mut(&node)
                        .and_then(|device| device.surfaces.get_mut(&crtc))
                    {
                        if let Err(error) = surface
                            .managed()
                            .with_compositor(|compositor| compositor.clear())
                        {
                            if failure.is_none() {
                                failure = Some(error);
                            }
                        }
                        abandon_surface_frame(surface);
                        surface.pending_lock_frame = false;
                        surface.flip.damaged();
                    }
                }
                #[cfg(test)]
                OutputKey::Virtual(index) => {
                    if let Some(surface) = self.virtual_outputs.get_mut(&index) {
                        surface.frame_observation.invalidate();
                        surface.displayed_client_buffers.clear();
                        surface.pending_lock_frame = false;
                        surface.flip.damaged();
                    }
                }
            }
        }
        match failure {
            Some(error) => Err(error.into()),
            None => Ok(()),
        }
    }

    pub(super) fn power_input(&mut self, message: &InputMessage) -> bool {
        if let InputMessage::TouchSource { input, .. } = message {
            return self.power_input(input);
        }
        if let InputMessage::DeviceRemoved { device, .. } = message {
            self.power
                .wake_guard
                .keys
                .retain(|(held, _)| held != device);
            // Pointer/touch are seat-wide, so an unplugged device may drop its release; clear
            // active sequences.
            let guard = &mut self.power.wake_guard;
            if !guard.buttons.is_empty() || guard.touches != 0 || guard.gesture {
                guard.buttons.clear();
                guard.touches = 0;
                guard.gesture = false;
                guard.until = Some(crate::clock::behaviour() + Duration::from_millis(500));
            }
        }
        if let InputMessage::InputDeviceRemoved { device } = message {
            self.power
                .wake_guard
                .tablets
                .retain(|(source, _)| source != device);
        }
        if matches!(
            message,
            InputMessage::DeviceRemoved { .. }
                | InputMessage::DevicePolicyFailed { .. }
                | InputMessage::PointerDevices { .. }
                | InputMessage::InputDeviceRemoved { .. }
                | InputMessage::TabletDevices { .. }
        ) {
            return false;
        }
        let activity = wakes_output(message);
        if activity
            && self.wayland.desktop_power.display_power != DisplayPower::On
            && !self.wayland.desktop_power.preparing
        {
            let _ = self.set_output_power(DisplayPower::On);
            self.power.wake_guard.until =
                Some(crate::clock::behaviour() + Duration::from_millis(500));
            self.dispatch_desktop_event(DesktopEvent::PowerChanged);
        }
        let guard = &mut self.power.wake_guard;
        if !guard.consume(
            message,
            crate::clock::behaviour(),
            self.wayland.desktop_power.preparing || self.wayland.desktop_power.lock_required,
        ) {
            return false;
        }
        let escape = if let InputMessage::Key { key, state, .. } = message {
            let held = |codes: &[u32]| {
                guard
                    .keys
                    .iter()
                    .any(|(_, key)| codes.iter().any(|code| *key == code + 8))
            };
            let modifiers = ModifiersState {
                ctrl: held(&[29, 97]),
                alt: held(&[56, 100]),
                logo: held(&[125, 126]),
                ..Default::default()
            };
            broker_keyboard_action(&modifiers, key.raw(), *state)
        } else {
            None
        };
        self.execute_broker_keyboard_action(escape);
        true
    }
}

fn wakes_output(message: &InputMessage) -> bool {
    if let InputMessage::TouchSource { input, .. } = message {
        return wakes_output(input);
    }
    if let InputMessage::TabletTool { input, .. } = message {
        return matches!(
            input.change,
            crate::desktop_protocol::DesktopTabletChange::ProximityIn { .. }
                | crate::desktop_protocol::DesktopTabletChange::Axes { .. }
                | crate::desktop_protocol::DesktopTabletChange::Tip { down: true }
                | crate::desktop_protocol::DesktopTabletChange::Button {
                    state: crate::desktop_protocol::DesktopPointerButtonState::Pressed,
                    ..
                }
        );
    }
    matches!(
        message,
        InputMessage::Key {
            state: KeyState::Pressed,
            ..
        } | InputMessage::PointerButton {
            state: ButtonState::Pressed,
            ..
        } | InputMessage::PointerMoved { .. }
            | InputMessage::PointerAxis { .. }
            | InputMessage::TouchDown { .. }
            | InputMessage::TouchMotion { .. }
            | InputMessage::GestureSwipeBegin { .. }
            | InputMessage::GestureSwipeUpdate { .. }
            | InputMessage::GesturePinchBegin { .. }
            | InputMessage::GesturePinchUpdate { .. }
    )
}

impl WakeGuard {
    fn consume(&mut self, message: &InputMessage, now: Instant, required: bool) -> bool {
        if let InputMessage::TouchSource { input, .. } = message {
            return self.consume(input, now, required);
        }
        let blocked = required
            || if matches!(message, InputMessage::Key { .. }) {
                self.keyboard_until.is_some() || !self.keys.is_empty()
            } else {
                self.until.is_some()
                    || !self.buttons.is_empty()
                    || self.touches != 0
                    || !self.tablets.is_empty()
                    || self.gesture
            };
        if !blocked {
            self.expire(now);
            return false;
        }
        match message {
            InputMessage::TabletTool { input, .. } => {
                let source = (input.device, input.tool);
                if matches!(
                    input.change,
                    crate::desktop_protocol::DesktopTabletChange::ProximityOut
                        | crate::desktop_protocol::DesktopTabletChange::Cancel { .. }
                        | crate::desktop_protocol::DesktopTabletChange::Removed
                ) {
                    self.tablets.remove(&source);
                } else if !matches!(
                    input.change,
                    crate::desktop_protocol::DesktopTabletChange::Frame
                ) {
                    self.tablets.insert(source);
                }
            }
            InputMessage::Key {
                device, key, state, ..
            } => {
                let id = (device.clone(), key.raw());
                if *state == KeyState::Pressed {
                    self.keys.insert(id);
                } else {
                    self.keys.remove(&id);
                }
            }
            InputMessage::PointerButton { button, state, .. } => {
                if *state == ButtonState::Pressed {
                    self.buttons.insert(*button);
                } else {
                    self.buttons.remove(button);
                }
            }
            InputMessage::TouchDown { .. } => self.touches = self.touches.saturating_add(1),
            InputMessage::TouchUp { .. } => self.touches = self.touches.saturating_sub(1),
            InputMessage::TouchCancel => self.touches = 0,
            InputMessage::GestureSwipeBegin { .. } | InputMessage::GesturePinchBegin { .. } => {
                self.gesture = true
            }
            InputMessage::GestureSwipeEnd { .. } | InputMessage::GesturePinchEnd { .. } => {
                self.gesture = false
            }
            _ => {}
        }
        self.expire(now);
        true
    }

    fn expire(&mut self, now: Instant) {
        if self.keyboard_until.is_some_and(|until| now >= until) && self.keys.is_empty() {
            self.keyboard_until = None;
        }
        if self.until.is_some_and(|until| now >= until)
            && self.buttons.is_empty()
            && self.touches == 0
            && self.tablets.is_empty()
            && !self.gesture
        {
            self.until = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(state: KeyState) -> InputMessage {
        InputMessage::Key {
            device: "keyboard".into(),
            key: 38_u32.into(),
            state,
            time: 0,
            press_sequence: 0,
        }
    }

    #[test]
    fn wake_input_consumes_a_whole_held_sequence_and_never_forwards_its_release() {
        let now = crate::clock::behaviour();
        let mut guard = WakeGuard {
            keyboard_until: Some(now + Duration::from_millis(500)),
            ..Default::default()
        };
        assert!(guard.consume(&key(KeyState::Pressed), now, false));
        assert!(guard.consume(&key(KeyState::Pressed), now + Duration::from_secs(2), false));
        assert!(guard.consume(
            &key(KeyState::Released),
            now + Duration::from_secs(3),
            false
        ));
        assert!(!guard.consume(&key(KeyState::Pressed), now + Duration::from_secs(4), false));
        assert!(guard.consume(&key(KeyState::Pressed), now + Duration::from_secs(5), true));
        // Recovery from a lost service can remove the protection requirement
        // without a resume timer. Its swallowed press still owns the release.
        assert!(guard.consume(
            &key(KeyState::Released),
            now + Duration::from_secs(6),
            false
        ));
        assert!(!guard.consume(&key(KeyState::Pressed), now + Duration::from_secs(7), false));
    }

    #[test]
    fn display_wake_keeps_typing_live_even_while_a_pointer_wake_is_held() {
        let now = crate::clock::behaviour();
        let mut guard = WakeGuard {
            until: Some(now + Duration::from_millis(500)),
            buttons: [272].into_iter().collect(),
            ..Default::default()
        };
        assert!(!guard.consume(&key(KeyState::Pressed), now, false));
        assert!(!guard.consume(&key(KeyState::Released), now, false));
        assert!(guard.keys.is_empty());
        assert!(guard.until.is_some());
        // A protection boundary still takes the keyboard, even if it arrives
        // during a display wake. Its held sequence remains owned afterwards.
        assert!(guard.consume(&key(KeyState::Pressed), now, true));
        assert!(guard.consume(&key(KeyState::Released), now, false));
        assert!(!guard.consume(&key(KeyState::Pressed), now, false));
    }

    #[test]
    fn wake_pointer_and_touch_sequences_remain_owned_until_every_contact_ends() {
        let now = crate::clock::behaviour();
        let later = now + Duration::from_secs(1);
        let mut guard = WakeGuard {
            until: Some(now),
            ..Default::default()
        };
        let button = |state| InputMessage::PointerButton {
            origin: crate::desktop_protocol::PointerButtonOrigin::Native,
            position: crate::model::Point { x: 0.0, y: 0.0 },
            button: 272,
            state,
            time: 0,
            source_time: crate::desktop_protocol::InputTime {
                epoch: 1,
                micros: 0,
            },
            press_sequence: 1,
        };
        assert!(guard.consume(&button(ButtonState::Pressed), now, false));
        assert!(guard.consume(
            &InputMessage::GestureSwipeBegin {
                fingers: 3,
                time: 0
            },
            now,
            false
        ));
        assert!(guard.consume(&button(ButtonState::Released), later, false));
        assert!(guard.until.is_some());
        assert!(guard.consume(
            &InputMessage::GestureSwipeEnd {
                cancelled: false,
                time: 0
            },
            later,
            false
        ));
        assert!(guard.until.is_none());
        assert!(!wakes_output(&InputMessage::TouchFrame));
        assert!(!wakes_output(&key(KeyState::Released)));
        assert!(!wakes_output(&button(ButtonState::Released)));
        assert!(wakes_output(&key(KeyState::Pressed)));
    }
    #[test]
    fn waking_pen_sequences_stay_consumed_until_every_tool_leaves_and_frames_cannot_reopen_them() {
        use crate::desktop_protocol::{
            DesktopTabletChange as Change, DesktopTabletEvent, InputTime,
        };
        let now = crate::clock::behaviour();
        let later = now + Duration::from_secs(1);
        let mut guard = WakeGuard {
            until: Some(now),
            ..Default::default()
        };
        let event = |tool, change| InputMessage::TabletTool {
            input: DesktopTabletEvent {
                device: 7,
                tool,
                time: InputTime {
                    epoch: 1,
                    micros: 0,
                },
                change,
                press_sequence: None,
            },
            output: None,
        };
        let enter = |tool| {
            event(
                tool,
                Change::ProximityIn {
                    axes: Default::default(),
                },
            )
        };
        assert!(wakes_output(&enter(1)));
        assert!(guard.consume(&enter(1), now, false));
        assert!(guard.consume(&enter(2), now, false));
        assert!(guard.consume(&event(1, Change::Tip { down: true }), later, false));
        assert!(guard.consume(&event(1, Change::ProximityOut), later, false));
        assert!(guard.consume(&event(1, Change::Frame), later, false));
        assert_eq!(guard.tablets.iter().copied().collect::<Vec<_>>(), [(7, 2)]);
        assert!(guard.consume(&event(2, Change::ProximityOut), later, false));
        assert!(guard.tablets.is_empty());
        assert!(guard.until.is_none());
        assert!(!guard.consume(&event(2, Change::Frame), later, false));
        assert!(!guard.consume(&enter(1), later, false));
        assert!(!wakes_output(&event(1, Change::Frame)));
        assert!(!wakes_output(&event(1, Change::Tip { down: false })));
    }
}

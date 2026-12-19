//! What the input thread does with the devices libinput hands it.
//!
//! Libinput reports devices arriving and leaving and carries out whatever
//! configuration it is asked for; everything SeedDesk decides about those
//! devices is here, written against [`SeatDevice`] rather than against
//! libinput's handle: which devices are pointers and of what kind, the
//! generation's acceleration policy applied to each one and rolled back
//! exactly when a reload is refused, a person's per-device choices applied
//! and read back ([`super::devices`]), and the seat's keyboard lights written
//! to every keyboard, again whenever one arrives.
//!
//! A live session's input thread keeps libinput's own devices in its
//! [`Seat`]. A headless session keeps virtual ones (`virtual_seat`, in a
//! test build only), whose configuration and lights the test reads, so the
//! policy the broker runs for a person's mouse is the policy the test runs.

use super::*;
use smithay::reexports::input::DeviceConfigResult;

/// One bounded arrival-restoration schedule. A new arrival replaces it;
/// suspension cancels it. Timers carry its serial, so a callback from an old
/// device lifetime cannot consume the new lifetime's retries.
#[derive(Default)]
struct LedRestoration {
    serial: u64,
    due: std::collections::VecDeque<Instant>,
}

impl LedRestoration {
    fn arm(&mut self, now: Instant, delays: &[Duration]) {
        self.cancel();
        self.due.extend(delays.iter().map(|delay| now + *delay));
    }

    fn cancel(&mut self) {
        self.serial = self
            .serial
            .checked_add(1)
            .expect("LED restoration serial exhausted");
        self.due.clear();
    }

    fn next(&self) -> Option<(u64, Instant)> {
        self.due.front().map(|due| (self.serial, *due))
    }

    fn take_due(&mut self, serial: u64, now: Instant) -> bool {
        if serial != self.serial {
            return false;
        }
        let mut due = false;
        while self.due.front().is_some_and(|deadline| *deadline <= now) {
            self.due.pop_front();
            due = true;
        }
        due
    }
}

/// Methods mirror libinput calls of the same name and meaning, except `udev_property` and
/// `udev_attribute`, which read via the device's udev handle.
pub(super) trait SeatDevice {
    fn has_capability(&self, capability: LibinputDeviceCapability) -> bool;
    fn name(&self) -> String;
    fn size_mm(&self) -> Option<Point> {
        None
    }
    fn id_vendor(&self) -> u32;
    fn id_product(&self) -> u32;
    fn udev_property(&self, key: &str) -> Option<String>;
    /// The first nonempty text value of the udev attribute `key` on the
    /// device or on one of its five nearest ancestors.
    fn udev_attribute(&self, key: &str) -> Option<String>;
    fn config_send_events_modes(&self) -> SendEventsMode;
    fn config_send_events_mode(&self) -> SendEventsMode;
    fn config_send_events_set_mode(&mut self, mode: SendEventsMode) -> DeviceConfigResult;
    fn config_accel_is_available(&self) -> bool;
    fn config_accel_speed(&self) -> f64;
    fn config_accel_default_speed(&self) -> f64;
    fn config_accel_set_speed(&mut self, speed: f64) -> DeviceConfigResult;
    fn config_accel_profile(&self) -> Option<AccelProfile>;
    fn config_accel_default_profile(&self) -> Option<AccelProfile>;
    fn config_accel_profiles(&self) -> Vec<AccelProfile>;
    fn config_accel_set_profile(&mut self, profile: AccelProfile) -> DeviceConfigResult;
    fn config_left_handed_is_available(&self) -> bool;
    fn config_left_handed(&self) -> bool;
    fn config_left_handed_set(&mut self, enabled: bool) -> DeviceConfigResult;
    fn config_scroll_has_natural_scroll(&self) -> bool;
    fn config_scroll_natural_scroll_enabled(&self) -> bool;
    fn config_scroll_set_natural_scroll_enabled(&mut self, enabled: bool) -> DeviceConfigResult;
    fn config_tap_finger_count(&self) -> u32;
    fn config_tap_enabled(&self) -> bool;
    fn config_tap_set_enabled(&mut self, enabled: bool) -> DeviceConfigResult;
    fn config_dwt_is_available(&self) -> bool;
    fn config_dwt_enabled(&self) -> bool;
    fn config_dwt_set_enabled(&mut self, enabled: bool) -> DeviceConfigResult;
    fn led_update(&mut self, leds: Led);
}

impl SeatDevice for LibinputDevice {
    fn size_mm(&self) -> Option<Point> {
        self.size()
            .filter(|(x, y)| x.is_finite() && y.is_finite() && *x > 0.0 && *y > 0.0)
            .map(|(x, y)| Point { x, y })
    }
    fn has_capability(&self, capability: LibinputDeviceCapability) -> bool {
        LibinputDevice::has_capability(self, capability)
    }
    fn name(&self) -> String {
        LibinputDevice::name(self).into_owned()
    }
    fn id_vendor(&self) -> u32 {
        LibinputDevice::id_vendor(self)
    }
    fn id_product(&self) -> u32 {
        LibinputDevice::id_product(self)
    }
    fn udev_property(&self, key: &str) -> Option<String> {
        // SAFETY: called only on the libinput-owning thread. The returned
        // udev handle is dropped here and never transferred to another thread.
        let udev = unsafe { self.udev_device() }?;
        udev.property_value(key)
            .and_then(|value| value.to_str())
            .map(str::to_owned)
    }
    fn udev_attribute(&self, key: &str) -> Option<String> {
        // SAFETY: as for `udev_property`.
        let mut node = unsafe { self.udev_device() };
        for _ in 0..6 {
            let device = node?;
            if let Some(value) = device
                .attribute_value(key)
                .and_then(|value| value.to_str())
                .filter(|value| !value.is_empty())
            {
                return Some(value.to_owned());
            }
            node = device.parent();
        }
        None
    }
    fn config_send_events_modes(&self) -> SendEventsMode {
        LibinputDevice::config_send_events_modes(self)
    }
    fn config_send_events_mode(&self) -> SendEventsMode {
        LibinputDevice::config_send_events_mode(self)
    }
    fn config_send_events_set_mode(&mut self, mode: SendEventsMode) -> DeviceConfigResult {
        LibinputDevice::config_send_events_set_mode(self, mode)
    }
    fn config_accel_is_available(&self) -> bool {
        LibinputDevice::config_accel_is_available(self)
    }
    fn config_accel_speed(&self) -> f64 {
        LibinputDevice::config_accel_speed(self)
    }
    fn config_accel_default_speed(&self) -> f64 {
        LibinputDevice::config_accel_default_speed(self)
    }
    fn config_accel_set_speed(&mut self, speed: f64) -> DeviceConfigResult {
        LibinputDevice::config_accel_set_speed(self, speed)
    }
    fn config_accel_profile(&self) -> Option<AccelProfile> {
        LibinputDevice::config_accel_profile(self)
    }
    fn config_accel_default_profile(&self) -> Option<AccelProfile> {
        LibinputDevice::config_accel_default_profile(self)
    }
    fn config_accel_profiles(&self) -> Vec<AccelProfile> {
        LibinputDevice::config_accel_profiles(self)
    }
    fn config_accel_set_profile(&mut self, profile: AccelProfile) -> DeviceConfigResult {
        LibinputDevice::config_accel_set_profile(self, profile)
    }
    fn config_left_handed_is_available(&self) -> bool {
        LibinputDevice::config_left_handed_is_available(self)
    }
    fn config_left_handed(&self) -> bool {
        LibinputDevice::config_left_handed(self)
    }
    fn config_left_handed_set(&mut self, enabled: bool) -> DeviceConfigResult {
        LibinputDevice::config_left_handed_set(self, enabled)
    }
    fn config_scroll_has_natural_scroll(&self) -> bool {
        LibinputDevice::config_scroll_has_natural_scroll(self)
    }
    fn config_scroll_natural_scroll_enabled(&self) -> bool {
        LibinputDevice::config_scroll_natural_scroll_enabled(self)
    }
    fn config_scroll_set_natural_scroll_enabled(&mut self, enabled: bool) -> DeviceConfigResult {
        LibinputDevice::config_scroll_set_natural_scroll_enabled(self, enabled)
    }
    fn config_tap_finger_count(&self) -> u32 {
        LibinputDevice::config_tap_finger_count(self)
    }
    fn config_tap_enabled(&self) -> bool {
        LibinputDevice::config_tap_enabled(self)
    }
    fn config_tap_set_enabled(&mut self, enabled: bool) -> DeviceConfigResult {
        LibinputDevice::config_tap_set_enabled(self, enabled)
    }
    fn config_dwt_is_available(&self) -> bool {
        LibinputDevice::config_dwt_is_available(self)
    }
    fn config_dwt_enabled(&self) -> bool {
        LibinputDevice::config_dwt_enabled(self)
    }
    fn config_dwt_set_enabled(&mut self, enabled: bool) -> DeviceConfigResult {
        LibinputDevice::config_dwt_set_enabled(self, enabled)
    }
    fn led_update(&mut self, leds: Led) {
        LibinputDevice::led_update(self, leds);
    }
}

pub(super) struct Seat<D> {
    pub(super) devices: HashMap<String, D>,
    /// Already mapped logical codes, owned by physical connection. A duplicate
    /// press from a device is not another holder.
    pointer_buttons: BTreeMap<String, std::collections::BTreeSet<u32>>,
    pointer_position: Point,
    pointer_epoch: u64,
    pointer_press_sequence: u64,
    pub(super) configurations: devices::Devices,
    pub(super) tablets: tablet::Tablets,
    pub(super) keyboard_leds: Led,
    led_restoration: LedRestoration,
    /// Whether the session has given its devices up, as it does while
    /// another VT is in front: a light written then reaches no device.
    pub(super) suspended: bool,
    pub(super) policy: PointerPolicy,
}

impl<D: SeatDevice> Seat<D> {
    pub(super) fn new(keyboard_leds: Led, policy: PointerPolicy) -> Self {
        Self {
            devices: HashMap::new(),
            pointer_buttons: BTreeMap::new(),
            pointer_position: Point { x: 0.0, y: 0.0 },
            pointer_epoch: 1,
            pointer_press_sequence: 0,
            configurations: devices::Devices::default(),
            tablets: tablet::Tablets::default(),
            keyboard_leds,
            led_restoration: LedRestoration::default(),
            suspended: false,
            policy,
        }
    }

    pub(super) fn synchronize_pointer(&mut self, position: Point, epoch: u64, sequence: u64) {
        self.pointer_position = position;
        self.pointer_epoch = epoch;
        self.pointer_press_sequence = sequence;
    }

    pub(super) fn pointer_enabled(&self, id: &str) -> bool {
        self.devices.get(id).is_some_and(|device| {
            !device
                .config_send_events_mode()
                .contains(SendEventsMode::DISABLED)
        })
    }

    /// First physical holder presses, final holder releases. Unknown, disabled
    /// and duplicate reports cannot create or release a logical hold.
    pub(super) fn pointer_button(
        &mut self,
        id: &str,
        message: InputMessage,
    ) -> Option<InputMessage> {
        let InputMessage::PointerButton {
            position,
            button,
            state,
            source_time,
            press_sequence,
            ..
        } = &message
        else {
            unreachable!("pointer button payload");
        };
        self.synchronize_pointer(*position, source_time.epoch, *press_sequence);
        if !self.pointer_enabled(id) {
            return None;
        }
        let before = self
            .pointer_buttons
            .values()
            .any(|buttons| buttons.contains(button));
        match state {
            ButtonState::Pressed => {
                if !self
                    .pointer_buttons
                    .entry(id.to_owned())
                    .or_default()
                    .insert(*button)
                {
                    return None;
                }
                (!before).then_some(message)
            }
            ButtonState::Released => {
                let buttons = self.pointer_buttons.get_mut(id)?;
                if !buttons.remove(button) {
                    return None;
                }
                if buttons.is_empty() {
                    self.pointer_buttons.remove(id);
                }
                (!self
                    .pointer_buttons
                    .values()
                    .any(|buttons| buttons.contains(button)))
                .then_some(message)
            }
        }
    }

    fn retire_pointer_buttons(&mut self, id: &str, out: &mut Vec<InputMessage>) {
        let Some(buttons) = self.pointer_buttons.remove(id) else {
            return;
        };
        let now = crate::clock::behaviour_monotonic();
        for button in buttons {
            if self
                .pointer_buttons
                .values()
                .any(|buttons| buttons.contains(&button))
            {
                continue;
            }
            out.push(InputMessage::PointerButton {
                origin: crate::desktop_protocol::PointerButtonOrigin::NativeRetirement,
                position: self.pointer_position,
                button,
                state: ButtonState::Released,
                time: now.as_millis() as u32,
                source_time: InputTime {
                    epoch: self.pointer_epoch,
                    micros: now.as_micros() as u64,
                },
                press_sequence: self.pointer_press_sequence,
            });
        }
    }

    fn retire_disabled_pointer_buttons(&mut self, out: &mut Vec<InputMessage>) {
        let disabled = self
            .pointer_buttons
            .keys()
            .filter(|id| !self.pointer_enabled(id))
            .cloned()
            .collect::<Vec<_>>();
        for id in disabled {
            self.retire_pointer_buttons(&id, out);
        }
    }

    pub(super) fn added(&mut self, id: String, mut device: D, out: &mut Vec<InputMessage>) -> bool {
        if let Err(error) = apply_pointer_device(&id, &mut device, &self.policy) {
            out.push(InputMessage::DevicePolicyFailed {
                device: id,
                error: format!("{error:#}"),
            });
            return false;
        }
        let name = device.name();
        self.configurations.added(&id, &device);
        if device.has_capability(LibinputDeviceCapability::TabletTool) {
            self.tablets.added(
                self.configurations.connection(&id).expect("new connection"),
                &device,
            );
            out.push(self.tablets.report(None, None, None));
        }
        self.devices.insert(id.clone(), device);
        out.push(self.report_devices(None, None));
        // Reassert LEDs on all keyboards because device arrival or VT return can reset existing
        // ones.
        self.apply_keyboard_leds();
        self.led_restoration.arm(
            crate::clock::behaviour(),
            led_restore_delays(self.keyboard_leds, self.suspended),
        );
        info!(
            event = "input_device_added",
            id = %id,
            name = %name,
            leds = ?self.keyboard_leds
        );
        true
    }

    pub(super) fn removed(&mut self, id: String, device: &D, out: &mut Vec<InputMessage>) {
        self.retire_pointer_buttons(&id, out);
        if let Some(device) = self.configurations.connection(&id) {
            out.push(InputMessage::InputDeviceRemoved { device });
            if self.tablets.removed(device) {
                out.push(self.tablets.report(None, None, None));
            }
        }
        self.devices.remove(&id);
        if self.devices.is_empty() {
            self.led_restoration.cancel();
        }
        self.configurations.removed(&id);
        out.push(self.report_devices(None, None));
        info!(event = "input_device_removed", id = %id, name = %device.name());
        out.push(InputMessage::DeviceRemoved {
            keyboard: device.has_capability(LibinputDeviceCapability::Keyboard),
            device: id,
        });
    }

    pub(super) fn command(
        &mut self,
        command: SeatCommand,
        out: &mut Vec<InputMessage>,
    ) -> Option<CommandOutcome> {
        match command {
            SeatCommand::QueryTabletDevices(request) => {
                out.push(self.tablets.report(Some(request), None, None));
                None
            }
            SeatCommand::ConfigureTabletDevices {
                request,
                serial,
                configurations,
            } => {
                out.push(self.tablets.configure(request, serial, &configurations));
                None
            }
            SeatCommand::QueryPointerDevices(request) => {
                out.push(self.report_devices(Some(request), None));
                None
            }
            SeatCommand::ConfigurePointerDevices {
                request,
                serial,
                configurations,
            } => {
                let error = self
                    .configurations
                    .configure(&mut self.devices, serial, &configurations)
                    .err()
                    .map(|error| format!("{error:#}"));
                self.retire_disabled_pointer_buttons(out);
                out.push(self.report_devices(Some(request), error));
                None
            }
            SeatCommand::SetKeyboardLeds(leds) => {
                self.keyboard_leds = leds;
                self.apply_keyboard_leds();
                // This asynchronous notification must never satisfy a waiter
                // for a later lifecycle or transactional policy command.
                None
            }
            SeatCommand::ValidatePointerPolicy(policy) => Some(CommandOutcome::Completed(
                self.validate_pointer_policy(&policy),
            )),
            SeatCommand::ApplyPointerPolicyTransactionally(policy) => {
                let outcome = self.apply_pointer_policy_transactionally(policy);
                self.configurations.changed();
                out.push(self.report_devices(None, None));
                Some(CommandOutcome::Settings(outcome))
            }
            SeatCommand::RestorePointerDeviceSettings { settings, policy } => {
                self.policy = policy;
                let outcome = self.restore_pointer_device_settings(&settings);
                self.configurations.changed();
                out.push(self.report_devices(None, None));
                Some(CommandOutcome::Completed(outcome))
            }
        }
    }

    pub(super) fn report_devices(
        &self,
        request: Option<u64>,
        error: Option<String>,
    ) -> InputMessage {
        InputMessage::PointerDevices {
            request,
            inventory: self.configurations.inventory(&self.devices),
            error,
        }
    }

    pub(super) fn apply_keyboard_leds(&mut self) {
        if self.suspended {
            return;
        }
        for device in self.devices.values_mut() {
            device.led_update(self.keyboard_leds);
        }
        // What every device was just told, so a light that later disagrees
        // is known to have been changed behind this thread's back.
        info!(
            event = "keyboard_leds_applied",
            leds = ?self.keyboard_leds,
            devices = self.devices.len()
        );
    }

    /// The next behaviour-clock wake and the arrival lifetime it belongs to.
    /// Both the physical timer and the headless seat dispatch this schedule.
    pub(super) fn keyboard_led_restoration(&self) -> Option<(u64, Instant)> {
        self.led_restoration.next()
    }

    /// Reassert today's desired state on today's devices. Several callbacks
    /// delivered late produce one write, not a burst of old values. The next
    /// future deadline stays anchored to the arrival rather than to delivery.
    pub(super) fn restore_keyboard_leds_due(&mut self, serial: u64) -> Option<Instant> {
        if self.led_restoration.serial != serial {
            return None;
        }
        if self
            .led_restoration
            .take_due(serial, crate::clock::behaviour())
        {
            self.apply_keyboard_leds();
        }
        self.led_restoration.next().map(|(_, due)| due)
    }

    pub(super) fn suspend(&mut self) {
        self.suspended = true;
        self.led_restoration.cancel();
    }

    fn validate_pointer_policy(&self, policy: &PointerPolicy) -> Result<()> {
        for (id, device) in &self.devices {
            validate_pointer_device(id, device, policy)?;
        }
        Ok(())
    }

    fn pointer_device_settings(&self) -> BTreeMap<String, PointerDeviceSettings> {
        self.devices
            .iter()
            .filter(|(_, device)| device.has_capability(LibinputDeviceCapability::Pointer))
            .map(|(id, device)| {
                (
                    id.clone(),
                    PointerDeviceSettings {
                        profile: device.config_accel_profile(),
                        settings: devices::read(device),
                        defaults: self.configurations.defaults(id),
                        connection: self.configurations.connection(id),
                    },
                )
            })
            .collect()
    }

    fn validate_pointer_policy_is_reversible(
        &self,
        policy: &PointerPolicy,
        before: &BTreeMap<String, PointerDeviceSettings>,
    ) -> Result<()> {
        for (id, settings) in before {
            let device = &self.devices[id];
            if !device.config_accel_is_available() {
                continue;
            }
            let requested_profile = match policy {
                PointerPolicy::DeviceDefaults => device.config_accel_default_profile(),
                PointerPolicy::Configured { profile, .. } => Some(match profile {
                    PointerAccelerationProfile::Adaptive => AccelProfile::Adaptive,
                    PointerAccelerationProfile::Flat => AccelProfile::Flat,
                }),
            };
            if settings.profile.is_none() && requested_profile.is_some() {
                bail!(
                    "pointer device {id:?} has no restorable current acceleration profile; refusing a transactional profile change"
                );
            }
        }
        Ok(())
    }

    fn restore_pointer_device_settings(
        &mut self,
        settings: &BTreeMap<String, PointerDeviceSettings>,
    ) -> Result<()> {
        let mut failures = Vec::new();
        for (id, expected) in settings {
            if expected.connection != self.configurations.connection(id) {
                failures.push(format!(
                    "pointer device {id:?} disconnected or was replaced during rollback"
                ));
                continue;
            }
            let Some(device) = self.devices.get_mut(id) else {
                failures.push(format!("pointer device {id:?} disappeared during rollback"));
                continue;
            };
            if let Some(profile) = expected.profile {
                if let Err(error) = device.config_accel_set_profile(profile) {
                    failures.push(format!(
                        "restore pointer device {id:?} profile {profile:?}: {error:?}"
                    ));
                }
            }
            if let Err(error) = self.configurations.restore(device, &expected.settings) {
                failures.push(error.to_string());
            }
            self.configurations
                .restore_defaults(id, expected.defaults.clone());
            if device.config_accel_profile() != expected.profile
                || devices::read(device) != expected.settings
            {
                self.configurations.recovery_failed(id);
                failures.push(format!("pointer device {id:?} did not report its exact pre-reload settings after rollback"));
            }
        }
        // A connection which arrived between the policy switch and rollback
        // has no old snapshot. Give it the restored session policy; never copy
        // the removed connection's settings onto its replacement.
        for (id, device) in &mut self.devices {
            if settings
                .get(id)
                .is_some_and(|before| before.connection == self.configurations.connection(id))
            {
                continue;
            }
            if let Err(error) = apply_pointer_device(id, device, &self.policy)
                .and_then(|()| self.configurations.reapply(id, device))
            {
                self.configurations.recovery_failed(id);
                failures.push(format!(
                    "restore the session policy for a newly connected device: {error:#}"
                ));
            }
        }
        if failures.is_empty() {
            Ok(())
        } else {
            bail!("pointer policy rollback failed: {}", failures.join("; "))
        }
    }

    fn apply_pointer_policy_transactionally(
        &mut self,
        policy: PointerPolicy,
    ) -> Result<BTreeMap<String, PointerDeviceSettings>> {
        let before = self.pointer_device_settings();
        self.validate_pointer_policy_is_reversible(&policy, &before)?;
        if let Err(error) = self.apply_pointer_policy(policy) {
            return match self.restore_pointer_device_settings(&before) {
                Ok(()) => Err(error).context(
                    "candidate pointer policy failed; exact pre-reload settings were restored",
                ),
                Err(rollback) => Err(error).context(format!(
                    "candidate pointer policy failed and exact rollback also failed: {rollback:#}"
                )),
            };
        }
        Ok(before)
    }

    fn apply_pointer_policy(&mut self, policy: PointerPolicy) -> Result<()> {
        for (id, device) in &mut self.devices {
            apply_pointer_device(id, device, &policy)?;
            self.configurations.reapply(id, device)?;
        }
        info!(
            event = "pointer_policy_applied",
            devices = self.devices.len(),
            policy = ?policy
        );
        // Adopted only once every device present accepted it, so a device
        // arriving after a refused policy is configured like the ones that are
        // already here rather than like the policy that was turned down.
        self.policy = policy;
        Ok(())
    }
}

fn validate_pointer_device<D: SeatDevice>(
    id: &str,
    device: &D,
    policy: &PointerPolicy,
) -> Result<()> {
    if !device.has_capability(LibinputDeviceCapability::Pointer) {
        return Ok(());
    }
    let PointerPolicy::Configured { profile, speed } = policy else {
        return Ok(());
    };
    if !speed.is_finite() || !(-1.0..=1.0).contains(speed) {
        bail!("pointer speed for device {id:?} is outside libinput's exact range");
    }
    // Absolute pointers have no acceleration config; treat every policy as valid for them.
    if !device.config_accel_is_available() {
        return Ok(());
    }
    let requested = match profile {
        PointerAccelerationProfile::Adaptive => AccelProfile::Adaptive,
        PointerAccelerationProfile::Flat => AccelProfile::Flat,
    };
    if !device.config_accel_profiles().contains(&requested) {
        bail!("pointer device {id:?} does not expose requested acceleration profile {profile:?}");
    }
    Ok(())
}

fn apply_pointer_device<D: SeatDevice>(
    id: &str,
    device: &mut D,
    policy: &PointerPolicy,
) -> Result<()> {
    if !device.has_capability(LibinputDeviceCapability::Pointer)
        || !device.config_accel_is_available()
    {
        return Ok(());
    }
    let (profile, speed) = match policy {
        PointerPolicy::DeviceDefaults => (
            device.config_accel_default_profile(),
            device.config_accel_default_speed(),
        ),
        PointerPolicy::Configured { profile, speed } => (
            Some(match profile {
                PointerAccelerationProfile::Adaptive => AccelProfile::Adaptive,
                PointerAccelerationProfile::Flat => AccelProfile::Flat,
            }),
            *speed,
        ),
    };
    if let Some(profile) = profile {
        device
            .config_accel_set_profile(profile)
            .map_err(|error| anyhow!("set pointer device {id:?} profile: {error:?}"))?;
    }
    device
        .config_accel_set_speed(speed)
        .map_err(|error| anyhow!("set pointer device {id:?} speed: {error:?}"))?;
    Ok(())
}

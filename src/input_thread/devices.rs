//! Per-connection configuration on the one thread which owns libinput.
use super::seat::SeatDevice;
use super::*;
use crate::desktop_protocol::{
    validate_pointer_configurations, PointerAccelerationProfile, PointerDevice,
    PointerDeviceConfiguration, PointerDeviceIdentity, PointerDeviceInventory, PointerDeviceKind,
    PointerSettings, MAX_POINTER_DEVICES,
};

/// Maps only Flat/Adaptive; other libinput profiles (e.g. custom curves) read as None so `resolve`
/// refuses overrides instead of silently switching profiles.
fn acceleration_of(profile: AccelProfile) -> Option<PointerAccelerationProfile> {
    match profile {
        AccelProfile::Flat => Some(PointerAccelerationProfile::Flat),
        AccelProfile::Adaptive => Some(PointerAccelerationProfile::Adaptive),
        _ => None,
    }
}

const fn libinput_profile(profile: PointerAccelerationProfile) -> AccelProfile {
    match profile {
        PointerAccelerationProfile::Flat => AccelProfile::Flat,
        PointerAccelerationProfile::Adaptive => AccelProfile::Adaptive,
    }
}

/// Retained separately from libinput handles, never matched by enumeration name.
#[derive(Default)]
pub(super) struct Devices {
    next: u64,
    serial: u64,
    entries: BTreeMap<String, PointerDevice>,
    /// Fractional v120 units, owned by an exact live connection and axis.
    wheel_remainders: BTreeMap<u64, [f64; 2]>,
    connections: BTreeMap<String, u64>,
}

pub(super) fn bounded(value: &str) -> String {
    let mut result = String::new();
    for character in value.chars().filter(|c| !c.is_control()) {
        if result.len() + character.len_utf8() > 128 {
            break;
        }
        result.push(character);
    }
    result
}

/// Advertise only manual touchpad modes we can restore exactly. Automatic
/// external-mouse modes are a different policy and are never flattened to On.
fn read_enabled<D: SeatDevice>(device: &D) -> Option<bool> {
    let touchpad = device.udev_property("ID_INPUT_TOUCHPAD").as_deref() == Some("1")
        || device.config_tap_finger_count() > 0;
    if !touchpad
        || !device
            .config_send_events_modes()
            .contains(SendEventsMode::DISABLED)
    {
        return None;
    }
    match device.config_send_events_mode() {
        mode if mode == SendEventsMode::ENABLED => Some(true),
        mode if mode == SendEventsMode::DISABLED => Some(false),
        _ => None,
    }
}

pub(super) fn identity<D: SeatDevice>(device: &D) -> PointerDeviceIdentity {
    let usable = |value: &String| value.len() <= 128 && !value.chars().any(char::is_control);
    let property = |key| device.udev_property(key).filter(usable).unwrap_or_default();
    // The nearest nonempty value is the answer, and one that is too long
    // or carries a control character answers nothing rather than handing
    // the question on to an ancestor.
    let attribute = |key| {
        device
            .udev_attribute(key)
            .filter(usable)
            .unwrap_or_default()
    };
    let serial = property("ID_SERIAL_SHORT");
    let serial = if serial.is_empty() {
        attribute("uniq")
    } else {
        serial
    };
    let port = property("ID_PATH");
    let port = if port.is_empty() {
        attribute("phys")
    } else {
        port
    };
    PointerDeviceIdentity {
        vendor: device.id_vendor(),
        product: device.id_product(),
        bus: property("ID_BUS"),
        serial,
        port,
        interface: property("ID_USB_INTERFACE_NUM"),
    }
}

pub(super) fn read<D: SeatDevice>(device: &D) -> PointerSettings {
    PointerSettings {
        enabled: read_enabled(device),
        // Libinput has no wheel factor. Devices adds compositor readback.
        wheel_scroll_factor: None,
        speed: device
            .config_accel_is_available()
            .then(|| device.config_accel_speed()),
        acceleration: device
            .config_accel_profile()
            .filter(|_| device.config_accel_is_available())
            .and_then(acceleration_of),
        left_handed: device
            .config_left_handed_is_available()
            .then(|| device.config_left_handed()),
        natural_scroll: device
            .config_scroll_has_natural_scroll()
            .then(|| device.config_scroll_natural_scroll_enabled()),
        tap: (device.config_tap_finger_count() > 0).then(|| device.config_tap_enabled()),
        disable_while_typing: device
            .config_dwt_is_available()
            .then(|| device.config_dwt_enabled()),
    }
}

trait Configurable {
    fn reading(&self) -> PointerSettings;
    fn write(&mut self, settings: &PointerSettings) -> Result<()>;
}

impl<D: SeatDevice> Configurable for D {
    fn reading(&self) -> PointerSettings {
        read(self)
    }
    fn write(&mut self, settings: &PointerSettings) -> Result<()> {
        let mut settings = settings.clone();
        settings.wheel_scroll_factor = None;
        let current = read(self);
        // Skip no-op setters so libinput does not reset deferred button state while a button is
        // held; set profile before speed.
        if settings.acceleration != current.acceleration {
            if let Some(value) = settings.acceleration {
                self.config_accel_set_profile(libinput_profile(value))
                    .map_err(|_| {
                        anyhow!("The device refused the requested pointer acceleration setting.")
                    })?;
            }
        }
        if settings.speed != current.speed {
            if let Some(value) = settings.speed {
                self.config_accel_set_speed(value).map_err(|_| {
                    anyhow!("The device refused the requested pointer speed setting.")
                })?;
            }
        }
        if settings.left_handed != current.left_handed {
            if let Some(value) = settings.left_handed {
                self.config_left_handed_set(value).map_err(|_| {
                    anyhow!("The device refused the requested primary button setting.")
                })?;
            }
        }
        if settings.natural_scroll != current.natural_scroll {
            if let Some(value) = settings.natural_scroll {
                self.config_scroll_set_natural_scroll_enabled(value)
                    .map_err(|_| {
                        anyhow!("The device refused the requested scroll direction setting.")
                    })?;
            }
        }
        if settings.tap != current.tap {
            if let Some(value) = settings.tap {
                self.config_tap_set_enabled(value).map_err(|_| {
                    anyhow!("The device refused the requested tap to click setting.")
                })?;
            }
        }
        if settings.disable_while_typing != current.disable_while_typing {
            if let Some(value) = settings.disable_while_typing {
                self.config_dwt_set_enabled(value).map_err(|_| {
                    anyhow!("The device refused the requested disable while typing setting.")
                })?;
            }
        }
        // Change event delivery last, after the other setters succeeded.
        if settings.enabled != current.enabled {
            if let Some(enabled) = settings.enabled {
                self.config_send_events_set_mode(if enabled {
                    SendEventsMode::ENABLED
                } else {
                    SendEventsMode::DISABLED
                })
                .map_err(|_| anyhow!("The touchpad refused the requested enabled setting."))?;
            }
        }
        if read(self) != settings {
            bail!("The device did not confirm the requested settings. Release its buttons and try again.");
        }
        Ok(())
    }
}

fn transaction<D: Configurable>(
    devices: &mut HashMap<String, D>,
    changes: &[(String, PointerSettings)],
) -> Result<()> {
    let before = changes
        .iter()
        .map(|(id, _)| {
            devices
                .get(id)
                .map(|device| (id.clone(), device.reading()))
                .ok_or_else(|| anyhow!("A device was disconnected. Refresh the device list."))
        })
        .collect::<Result<Vec<_>>>()?;
    for (id, desired) in changes {
        if let Err(error) = devices
            .get_mut(id)
            .expect("validated connections on the input thread")
            .write(desired)
        {
            let mut failures = Vec::new();
            // A setter may have partially succeeded, so restore every changed
            // field, including on the device which returned the error.
            for (id, original) in &before {
                match devices.get_mut(id) {
                    Some(device) => {
                        if let Err(error) = device.write(original) {
                            failures.push(error.to_string());
                        }
                        if device.reading() != *original {
                            failures.push("A device still reports different settings.".to_owned());
                        }
                    }
                    None => failures.push("A device disconnected during recovery.".to_owned()),
                }
            }
            if failures.is_empty() {
                bail!("{error} Previous settings were restored.");
            }
            bail!("The change failed: {error}. Restoring previous settings also failed: {} Reconnect the device and refresh before trying again.", failures.join(" "));
        }
    }
    Ok(())
}

impl Devices {
    pub(super) fn connection(&self, id: &str) -> Option<u64> {
        self.connections.get(id).copied()
    }

    pub(super) fn added<D: SeatDevice>(&mut self, id: &str, device: &D) {
        self.next = self
            .next
            .checked_add(1)
            .expect("connection identity exhausted");
        self.connections.insert(id.to_owned(), self.next);
        if !device.has_capability(LibinputDeviceCapability::Pointer)
            || device.has_capability(LibinputDeviceCapability::TabletTool)
        {
            return;
        }
        let property = |key| device.udev_property(key).unwrap_or_default();
        let touchpad = property("ID_INPUT_TOUCHPAD") == "1" || device.config_tap_finger_count() > 0;
        self.serial += 1;
        let mut current = read(device);
        current.wheel_scroll_factor = Some(1.0);
        if let Some(previous) = self.entries.get(id) {
            self.wheel_remainders.remove(&previous.device);
        }
        self.entries.insert(
            id.to_owned(),
            PointerDevice {
                device: self.next,
                name: bounded(&device.name()),
                motion_observed: false,
                kind: if touchpad {
                    PointerDeviceKind::Touchpad
                } else {
                    PointerDeviceKind::Mouse
                },
                identity: identity(device),
                defaults: current.clone(),
                current,
                configured: PointerSettings::default(),
                problem: None,
            },
        );
    }

    pub(super) fn removed(&mut self, id: &str) {
        self.connections.remove(id);
        if let Some(entry) = self.entries.remove(id) {
            self.wheel_remainders.remove(&entry.device);
            self.serial += 1;
        }
    }

    pub(super) fn motion(&mut self, id: &str) {
        if let Some(entry) = self.entries.get_mut(id) {
            entry.motion_observed = true;
        }
        // This observation changes neither topology nor settings. In-flight
        // configuration requests remain valid, and queries read the new fact.
    }

    pub(super) fn inventory<D: SeatDevice>(
        &self,
        devices: &HashMap<String, D>,
    ) -> PointerDeviceInventory {
        PointerDeviceInventory {
            serial: self.serial,
            devices: self
                .entries
                .iter()
                .take(MAX_POINTER_DEVICES)
                .map(|(id, entry)| {
                    let mut entry = entry.clone();
                    if let Some(device) = devices.get(id) {
                        entry.current = read(device);
                        entry.current.wheel_scroll_factor =
                            self.entries[id].current.wheel_scroll_factor;
                    }
                    entry
                })
                .collect(),
            truncated: self.entries.len() > MAX_POINTER_DEVICES,
        }
    }

    pub(super) fn configure<D: SeatDevice>(
        &mut self,
        devices: &mut HashMap<String, D>,
        serial: u64,
        configurations: &[PointerDeviceConfiguration],
    ) -> Result<()> {
        validate_pointer_configurations(configurations)?;
        if serial != self.serial {
            bail!("The device list or settings changed. Refresh and try again.");
        }
        let mut changes = Vec::new();
        for configuration in configurations {
            let (id, entry) = self
                .entries
                .iter()
                .find(|(_, entry)| entry.device == configuration.device)
                .ok_or_else(|| {
                    anyhow!("The selected device was disconnected. Refresh the device list.")
                })?;
            if entry.problem.is_some() {
                bail!("This device needs recovery. Reconnect it, then refresh the device list.");
            }
            changes.push((id.clone(), configuration.settings.resolve(&entry.defaults)?));
        }
        let before = changes
            .iter()
            .map(|(id, _)| (id.clone(), read(&devices[id])))
            .collect::<BTreeMap<_, _>>();
        self.serial += 1;
        if let Err(error) = transaction(devices, &changes) {
            for (id, _) in &changes {
                if let Some(entry) = self.entries.get_mut(id) {
                    if devices
                        .get(id)
                        .is_none_or(|device| read(device) != before[id])
                    {
                        entry.problem = Some(
                            "Settings could not be restored. Reconnect this device.".to_owned(),
                        );
                    }
                }
            }
            return Err(error);
        }
        for (configuration, (id, resolved)) in configurations.iter().zip(changes) {
            let entry = self.entries.get_mut(&id).expect("validated connection");
            if entry.current.wheel_scroll_factor != resolved.wheel_scroll_factor {
                self.wheel_remainders.remove(&entry.device);
            }
            entry.configured = configuration.settings.clone();
            entry.current = read(&devices[&id]);
            entry.current.wheel_scroll_factor = resolved.wheel_scroll_factor;
        }
        Ok(())
    }

    /// Re-reads device defaults after policy reload so un-overridden connections inherit the new
    /// generation's speed and profile instead of a stale baseline, while preserving explicit
    /// overrides.
    pub(super) fn reapply<D: SeatDevice>(&mut self, id: &str, device: &mut D) -> Result<()> {
        if let Some(entry) = self.entries.get_mut(id) {
            let mut baseline = entry.defaults.clone();
            let applied = read(device);
            baseline.speed = applied.speed;
            baseline.acceleration = applied.acceleration;
            device.write(&entry.configured.resolve(&baseline)?)?;
            entry.defaults = baseline;
            let factor = entry.current.wheel_scroll_factor;
            entry.current = read(device);
            entry.current.wheel_scroll_factor = factor;
        }
        Ok(())
    }

    /// Convert the existing input delivery's values, without changing source,
    /// direction, time, absent axes or finger stop markers. There is no motion
    /// budget: only the integer v120 representation limits a delivered value.
    pub(super) fn wheel_axis(
        &mut self,
        id: &str,
        source: BackendAxisSource,
        axis: BackendAxis,
        amount: Option<f64>,
        v120: Option<f64>,
    ) -> (Option<f64>, Option<i32>) {
        let Some(entry) = self.entries.get(id) else {
            return (amount, v120.map(|value| value.round() as i32));
        };
        let factor = entry.current.wheel_scroll_factor.unwrap_or(1.0);
        let connection = entry.device;
        if factor == 1.0
            || !matches!(
                source,
                BackendAxisSource::Wheel | BackendAxisSource::WheelTilt
            )
        {
            return (amount, v120.map(|value| value.round() as i32));
        }
        let amount = amount.map(|value| {
            // Keep overflow at the numeric representation's limit, never an
            // arbitrary per-event input cap or an unbounded deferred backlog.
            (value * factor).clamp(-f64::MAX, f64::MAX)
        });
        let v120 = v120.map(|value| {
            let remainder = &mut self.wheel_remainders.entry(connection).or_default()[match axis {
                BackendAxis::Horizontal => 0,
                BackendAxis::Vertical => 1,
            }];
            let scaled = value * factor + *remainder;
            // Truncate toward zero: rounding half away from zero would leave
            // +/-0.5 and alternate phantom units on later zero packets.
            let whole = scaled.trunc();
            let delivered = whole as i32;
            *remainder = if (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&whole) {
                scaled - whole
            } else {
                0.0
            };
            delivered
        });
        (amount, v120)
    }

    pub(super) fn changed(&mut self) {
        self.serial += 1;
    }

    pub(super) fn recovery_failed(&mut self, id: &str) {
        if let Some(entry) = self.entries.get_mut(id) {
            entry.problem =
                Some("Settings could not be restored. Reconnect this device.".to_owned());
        }
    }

    pub(super) fn defaults(&self, id: &str) -> Option<PointerSettings> {
        self.entries.get(id).map(|entry| entry.defaults.clone())
    }

    pub(super) fn restore_defaults(&mut self, id: &str, defaults: Option<PointerSettings>) {
        if let (Some(entry), Some(defaults)) = (self.entries.get_mut(id), defaults) {
            entry.defaults = defaults;
        }
    }

    pub(super) fn restore<D: SeatDevice>(
        &self,
        device: &mut D,
        settings: &PointerSettings,
    ) -> Result<()> {
        device.write(settings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wheel_devices() -> (Devices, HashMap<String, super::super::VirtualDevice>) {
        let hardware: HashMap<String, _> = HashMap::from([
            ("mouse".into(), super::super::VirtualDevice::mouse("Mouse")),
            ("other".into(), super::super::VirtualDevice::mouse("Other")),
        ]);
        let mut devices = Devices::default();
        for (id, device) in &hardware {
            devices.added(id, device);
        }
        (devices, hardware)
    }

    fn wheel_choice(
        devices: &mut Devices,
        hardware: &mut HashMap<String, super::super::VirtualDevice>,
        factor: Option<f64>,
    ) -> Result<()> {
        devices.configure(
            hardware,
            devices.serial,
            &[PointerDeviceConfiguration {
                device: devices.connection("mouse").unwrap(),
                settings: PointerSettings {
                    wheel_scroll_factor: factor,
                    ..PointerSettings::default()
                },
            }],
        )
    }

    #[test]
    fn wheel_factor_is_compositor_state_and_only_changes_the_exact_connection() {
        seeddesk_test_seal::seal_test!();
        let (mut devices, mut hardware) = wheel_devices();
        assert_eq!(read(&hardware["mouse"]).wheel_scroll_factor, None);
        let neutral = devices.inventory(&hardware);
        assert!(neutral
            .devices
            .iter()
            .all(|device| device.current.wheel_scroll_factor == Some(1.0)));
        for factor in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 0.0, -1.0] {
            assert!(wheel_choice(&mut devices, &mut hardware, Some(factor)).is_err());
        }
        wheel_choice(&mut devices, &mut hardware, Some(0.25)).unwrap();
        assert!(
            hardware["mouse"].setting_writes().is_empty(),
            "no native scroll-factor setter exists"
        );
        let current = devices.inventory(&hardware);
        let mouse = current
            .devices
            .iter()
            .find(|entry| entry.name == "Mouse")
            .unwrap();
        assert_eq!(mouse.current.wheel_scroll_factor, Some(0.25));
        assert_eq!(mouse.defaults.wheel_scroll_factor, Some(1.0));
        assert_eq!(mouse.configured.wheel_scroll_factor, Some(0.25));
        assert_eq!(
            current
                .devices
                .iter()
                .find(|entry| entry.name == "Other")
                .unwrap()
                .current
                .wheel_scroll_factor,
            Some(1.0)
        );
        let serial = devices.serial;
        for _ in 0..2 {
            assert_eq!(
                devices.wheel_axis(
                    "mouse",
                    BackendAxisSource::Wheel,
                    BackendAxis::Vertical,
                    Some(15.0),
                    Some(120.0)
                ),
                (Some(3.75), Some(30))
            );
        }
        assert_eq!(
            devices.serial, serial,
            "input never changes the preference revision"
        );
        wheel_choice(&mut devices, &mut hardware, None).unwrap();
        assert_eq!(
            devices.entries["mouse"].current.wheel_scroll_factor,
            Some(1.0)
        );
        assert_eq!(
            devices.entries["mouse"].configured.wheel_scroll_factor,
            None
        );
        assert!(hardware["mouse"].setting_writes().is_empty());
    }

    #[test]
    fn wheel_fractional_units_keep_direction_and_axis_and_retire_with_the_connection() {
        seeddesk_test_seal::seal_test!();
        let (mut devices, mut hardware) = wheel_devices();
        wheel_choice(&mut devices, &mut hardware, Some(0.25)).unwrap();
        let mut vertical = 0;
        for _ in 0..4 {
            let (amount, v120) = devices.wheel_axis(
                "mouse",
                BackendAxisSource::Wheel,
                BackendAxis::Vertical,
                Some(0.5),
                Some(1.0),
            );
            assert_eq!(amount, Some(0.125));
            vertical += v120.unwrap();
        }
        assert_eq!(vertical, 1, "sub-v120 motion is retained across packets");
        let mut horizontal = 0;
        for _ in 0..4 {
            horizontal += devices
                .wheel_axis(
                    "mouse",
                    BackendAxisSource::WheelTilt,
                    BackendAxis::Horizontal,
                    Some(-0.5),
                    Some(-1.0),
                )
                .1
                .unwrap();
        }
        assert_eq!(horizontal, -1);
        devices.wheel_axis(
            "mouse",
            BackendAxisSource::Wheel,
            BackendAxis::Vertical,
            Some(0.5),
            Some(2.0),
        );
        for _ in 0..3 {
            assert_eq!(
                devices.wheel_axis(
                    "mouse",
                    BackendAxisSource::Wheel,
                    BackendAxis::Vertical,
                    Some(0.0),
                    Some(0.0)
                ),
                (Some(0.0), Some(0)),
                "stationary packets cannot deliver a fractional half-unit"
            );
        }
        for source in [BackendAxisSource::Finger, BackendAxisSource::Continuous] {
            assert_eq!(
                devices.wheel_axis("mouse", source, BackendAxis::Vertical, Some(0.5), None),
                (Some(0.5), None)
            );
            assert_eq!(
                devices.wheel_axis("mouse", source, BackendAxis::Vertical, Some(0.0), None),
                (Some(0.0), None),
                "stop remains a stop"
            );
        }
        assert_eq!(
            devices.wheel_axis(
                "mouse",
                BackendAxisSource::Wheel,
                BackendAxis::Vertical,
                None,
                None
            ),
            (None, None)
        );
        assert_eq!(
            devices.wheel_axis(
                "other",
                BackendAxisSource::Wheel,
                BackendAxis::Vertical,
                Some(15.0),
                Some(120.0)
            ),
            (Some(15.0), Some(120))
        );
        devices.wheel_axis(
            "mouse",
            BackendAxisSource::Wheel,
            BackendAxis::Vertical,
            Some(0.5),
            Some(1.0),
        );
        let before = devices.wheel_remainders.clone();
        wheel_choice(&mut devices, &mut hardware, Some(0.25)).unwrap();
        assert_eq!(
            devices.wheel_remainders, before,
            "save retry does not disturb fractional motion"
        );
        wheel_choice(&mut devices, &mut hardware, Some(0.5)).unwrap();
        assert!(
            devices.wheel_remainders.is_empty(),
            "a new explicit factor begins a fresh fraction"
        );
        devices.wheel_axis(
            "mouse",
            BackendAxisSource::Wheel,
            BackendAxis::Vertical,
            Some(0.5),
            Some(1.0),
        );
        let connection = devices.connection("mouse");
        devices.removed("mouse");
        devices.added("mouse", &hardware["mouse"]);
        assert_ne!(devices.connection("mouse"), connection);
        assert!(devices.wheel_remainders.is_empty());
        assert_eq!(
            devices.entries["mouse"].current.wheel_scroll_factor,
            Some(1.0)
        );
    }

    #[test]
    fn refused_hardware_change_cannot_publish_a_new_wheel_factor() {
        seeddesk_test_seal::seal_test!();
        let (mut devices, mut hardware) = wheel_devices();
        wheel_choice(&mut devices, &mut hardware, Some(0.25)).unwrap();
        devices.wheel_axis(
            "mouse",
            BackendAxisSource::Wheel,
            BackendAxis::Vertical,
            Some(0.5),
            Some(1.0),
        );
        let remainder = devices.wheel_remainders.clone();
        hardware.insert(
            "mouse".into(),
            hardware["mouse"]
                .clone()
                .not_keeping(super::super::VirtualSetting::Speed),
        );
        let request = PointerDeviceConfiguration {
            device: devices.connection("mouse").unwrap(),
            settings: PointerSettings {
                speed: Some(0.8),
                wheel_scroll_factor: Some(2.0),
                ..PointerSettings::default()
            },
        };
        assert!(devices
            .configure(&mut hardware, devices.serial, &[request])
            .is_err());
        assert_eq!(
            devices.entries["mouse"].current.wheel_scroll_factor,
            Some(0.25)
        );
        assert_eq!(devices.wheel_remainders, remainder);
        devices
            .reapply("mouse", hardware.get_mut("mouse").unwrap())
            .unwrap();
        assert_eq!(
            devices
                .inventory(&hardware)
                .devices
                .iter()
                .find(|entry| entry.name == "Mouse")
                .unwrap()
                .current
                .wheel_scroll_factor,
            Some(0.25),
            "generation pointer policy retains the independent wheel preference"
        );
    }

    #[test]
    fn motion_is_a_connection_observation_not_a_settings_revision() {
        let entry: PointerDevice = serde_json::from_value(serde_json::json!({
            "device": 7, "name": "Composite input", "kind": "mouse", "motion_observed": false,
            "identity": {"vendor": 1, "product": 2, "bus": "usb", "serial": "", "port": "port", "interface": "0"},
            "defaults": {}, "current": {}, "configured": {}, "problem": null
        })).unwrap();
        let mut devices = Devices {
            serial: 4,
            ..Devices::default()
        };
        devices.entries.insert("mouse".into(), entry.clone());
        devices.entries.insert("extra".into(), entry.clone());
        devices.motion("unknown");
        devices.motion("mouse");
        devices.motion("mouse");
        assert!(devices.entries["mouse"].motion_observed);
        assert!(!devices.entries["extra"].motion_observed);
        assert_eq!(devices.serial, 4);
        devices.removed("mouse");
        devices.entries.insert("mouse".into(), entry);
        assert!(
            !devices.entries["mouse"].motion_observed,
            "a new connection starts unobserved"
        );
    }

    struct Fixture {
        current: PointerSettings,
        writes: usize,
        refuse: Vec<usize>,
    }
    impl Configurable for Fixture {
        fn reading(&self) -> PointerSettings {
            self.current.clone()
        }
        fn write(&mut self, settings: &PointerSettings) -> Result<()> {
            self.writes += 1;
            // Simulate a setter which changed an early field before a later
            // field failed, including an independently failing rollback.
            self.current.speed = settings.speed;
            if self.refuse.contains(&self.writes) {
                bail!("fixture refused a setter");
            }
            self.current = settings.clone();
            Ok(())
        }
    }
    fn defaults(tap: bool) -> PointerSettings {
        PointerSettings {
            enabled: Some(true),
            wheel_scroll_factor: None,
            speed: Some(0.0),
            acceleration: Some(PointerAccelerationProfile::Flat),
            left_handed: Some(false),
            natural_scroll: Some(false),
            tap: Some(tap),
            disable_while_typing: Some(true),
        }
    }
    fn fixture(settings: PointerSettings, refuse: Vec<usize>) -> Fixture {
        Fixture {
            current: settings,
            writes: 0,
            refuse,
        }
    }

    #[test]
    fn untouched_fields_use_each_connections_effective_defaults() {
        for tap in [true, false] {
            let baseline = defaults(tap);
            assert_eq!(
                PointerSettings::default().resolve(&baseline).unwrap(),
                baseline
            );
            let choice = PointerSettings {
                speed: Some(0.4),
                ..PointerSettings::default()
            };
            let resolved = choice.resolve(&baseline).unwrap();
            assert_eq!(resolved.tap, Some(tap));
            assert_eq!(resolved.disable_while_typing, Some(true));
            assert_eq!(resolved.speed, Some(0.4));
            assert_eq!(
                resolved.acceleration,
                Some(PointerAccelerationProfile::Flat),
                "a chosen speed inherits the generation's own profile rather than clearing it"
            );
        }
    }

    /// The profile is the one field whose setter changes what every later
    /// reading of the speed beside it means, so it is written first and both
    /// halves land in the same transaction.
    #[test]
    fn choosing_acceleration_writes_the_profile_with_the_speed_it_scales() {
        let original = defaults(true);
        let mut devices = HashMap::from([("a".into(), fixture(original.clone(), vec![]))]);
        let chosen = PointerSettings {
            acceleration: Some(PointerAccelerationProfile::Adaptive),
            speed: Some(0.5),
            ..PointerSettings::default()
        }
        .resolve(&original)
        .unwrap();
        transaction(&mut devices, &[("a".into(), chosen.clone())]).unwrap();
        assert_eq!(devices["a"].current, chosen);
        assert_eq!(
            devices["a"].current.acceleration,
            Some(PointerAccelerationProfile::Adaptive)
        );
        transaction(&mut devices, &[("a".into(), original.clone())]).unwrap();
        assert_eq!(devices["a"].current, original);
    }

    #[test]
    fn a_device_on_an_unnamed_profile_is_refused_rather_than_moved_onto_a_named_one() {
        let unnamed = PointerSettings {
            acceleration: None,
            ..defaults(true)
        };
        assert!(PointerSettings {
            acceleration: Some(PointerAccelerationProfile::Adaptive),
            ..PointerSettings::default()
        }
        .resolve(&unnamed)
        .is_err());
        assert_eq!(
            PointerSettings::default().resolve(&unnamed).unwrap(),
            unnamed,
            "and inheriting it unchanged remains possible"
        );
    }

    #[test]
    fn unsupported_fields_and_invalid_speeds_are_refused_before_writing() {
        let unsupported = PointerSettings {
            speed: Some(0.0),
            ..PointerSettings::default()
        };
        assert!(PointerSettings {
            tap: Some(false),
            ..PointerSettings::default()
        }
        .resolve(&unsupported)
        .is_err());
        for speed in [f64::NAN, f64::INFINITY, -1.1, 1.1] {
            assert!(PointerSettings {
                speed: Some(speed),
                ..PointerSettings::default()
            }
            .resolve(&unsupported)
            .is_err());
        }
    }

    #[test]
    fn changes_and_reset_are_isolated_to_the_named_connection() {
        let original = defaults(true);
        let mut devices = HashMap::from([
            ("a".into(), fixture(original.clone(), vec![])),
            ("b".into(), fixture(defaults(false), vec![])),
        ]);
        let mut changed = original.clone();
        changed.left_handed = Some(true);
        changed.natural_scroll = Some(true);
        transaction(&mut devices, &[("a".into(), changed.clone())]).unwrap();
        assert_eq!(devices["a"].current, changed);
        assert_eq!(devices["b"].writes, 0);
        transaction(&mut devices, &[("a".into(), original.clone())]).unwrap();
        assert_eq!(devices["a"].current, original);
        assert_eq!(devices["b"].writes, 0);
    }

    #[test]
    fn a_missing_connection_is_refused_before_any_device_changes() {
        let mut devices = HashMap::from([("a".into(), fixture(defaults(true), vec![]))]);
        assert!(transaction(
            &mut devices,
            &[
                ("a".into(), defaults(false)),
                ("removed".into(), defaults(false))
            ]
        )
        .is_err());
        assert_eq!(devices["a"].writes, 0);
    }

    #[test]
    fn partial_failure_restores_every_field_on_every_affected_device() {
        let original = defaults(true);
        let mut devices = HashMap::from([
            ("a".into(), fixture(original.clone(), vec![])),
            ("b".into(), fixture(original.clone(), vec![1])),
        ]);
        let changed = PointerSettings {
            speed: Some(0.8),
            tap: Some(false),
            ..original.clone()
        };
        let error = transaction(
            &mut devices,
            &[("a".into(), changed.clone()), ("b".into(), changed)],
        )
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("Previous settings were restored"));
        assert_eq!(devices["a"].current, original);
        assert_eq!(devices["b"].current, original);
    }

    #[test]
    fn rollback_failure_is_reported_instead_of_claiming_success() {
        let original = defaults(true);
        let mut devices = HashMap::from([
            ("a".into(), fixture(original.clone(), vec![2])),
            ("b".into(), fixture(original.clone(), vec![1])),
        ]);
        let changed = PointerSettings {
            tap: Some(false),
            ..original
        };
        let error = transaction(
            &mut devices,
            &[("a".into(), changed.clone()), ("b".into(), changed)],
        )
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("Restoring previous settings also failed"));
    }
}

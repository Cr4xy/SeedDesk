use super::*;

pub const MAX_POINTER_DEVICES: usize = 64;

/// `None` means inherit in config, unsupported in a reading; `speed` and `acceleration` are
/// reported unsupported together.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PointerSettings {
    /// Manual touchpad event delivery. None inherits the connection baseline;
    /// in a reading it means manual enabling is unsupported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Compositor-owned wheel travel multiplier, independent of cursor speed.
    /// None inherits the neutral 1.0 baseline. This is not a libinput setting;
    /// finger and continuous scroll sources are unaffected.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wheel_scroll_factor: Option<f64>,
    pub speed: Option<f64>,
    pub acceleration: Option<PointerAccelerationProfile>,
    pub left_handed: Option<bool>,
    pub natural_scroll: Option<bool>,
    pub tap: Option<bool>,
    pub disable_while_typing: Option<bool>,
}

impl PointerSettings {
    pub fn validate(&self) -> Result<()> {
        if self
            .wheel_scroll_factor
            .is_some_and(|factor| !factor.is_finite() || factor <= 0.0)
        {
            bail!("Wheel scroll amount must be a finite number greater than zero.");
        }
        if self
            .speed
            .is_some_and(|speed| !speed.is_finite() || !(-1.0..=1.0).contains(&speed))
        {
            bail!("Pointer speed must be between the slowest and fastest values.");
        }
        Ok(())
    }

    pub fn resolve(&self, defaults: &Self) -> Result<Self> {
        self.validate()?;
        if (self.enabled.is_some() && defaults.enabled.is_none())
            || (self.wheel_scroll_factor.is_some() && defaults.wheel_scroll_factor.is_none())
            || (self.speed.is_some() && defaults.speed.is_none())
            || (self.acceleration.is_some() && defaults.acceleration.is_none())
            || (self.left_handed.is_some() && defaults.left_handed.is_none())
            || (self.natural_scroll.is_some() && defaults.natural_scroll.is_none())
            || (self.tap.is_some() && defaults.tap.is_none())
            || (self.disable_while_typing.is_some() && defaults.disable_while_typing.is_none())
        {
            bail!("This device does not support one of those settings. Refresh the device list.");
        }
        Ok(Self {
            enabled: self.enabled.or(defaults.enabled),
            wheel_scroll_factor: self.wheel_scroll_factor.or(defaults.wheel_scroll_factor),
            speed: self.speed.or(defaults.speed),
            acceleration: self.acceleration.or(defaults.acceleration),
            left_handed: self.left_handed.or(defaults.left_handed),
            natural_scroll: self.natural_scroll.or(defaults.natural_scroll),
            tap: self.tap.or(defaults.tap),
            disable_while_typing: self.disable_while_typing.or(defaults.disable_while_typing),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PointerDeviceKind {
    Mouse,
    Touchpad,
}

/// Bounded kernel/udev identity facts. Enumeration nodes and presentation
/// names are deliberately absent. Matching policy belongs to the generation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PointerDeviceIdentity {
    pub vendor: u32,
    pub product: u32,
    pub bus: String,
    pub serial: String,
    pub port: String,
    pub interface: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PointerDevice {
    /// Monotonically allocated connection identity; never an event-node number.
    pub device: u64,
    pub name: String,
    /// This connection has delivered pointer motion since it was added.
    /// An observation, not a capability claim or a remembered preference.
    pub motion_observed: bool,
    pub kind: PointerDeviceKind,
    pub identity: PointerDeviceIdentity,
    pub defaults: PointerSettings,
    pub current: PointerSettings,
    pub configured: PointerSettings,
    pub problem: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PointerDeviceInventory {
    pub serial: u64,
    pub devices: Vec<PointerDevice>,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PointerDeviceConfiguration {
    pub device: u64,
    pub settings: PointerSettings,
}

pub fn validate_pointer_configurations(
    configurations: &[PointerDeviceConfiguration],
) -> Result<()> {
    if configurations.len() > MAX_POINTER_DEVICES {
        bail!("Too many pointing devices were requested at once.");
    }
    let mut devices = BTreeSet::new();
    for configuration in configurations {
        if configuration.device == 0 || !devices.insert(configuration.device) {
            bail!("The device list changed. Refresh it and try again.");
        }
        configuration.settings.validate()?;
    }
    Ok(())
}

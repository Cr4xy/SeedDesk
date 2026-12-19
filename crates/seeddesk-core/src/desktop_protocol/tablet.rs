//! Pen-tool transport and per-connection configuration. Pads are not tools.

use super::*;
use anyhow::ensure;

pub const MAX_TABLET_DEVICES: usize = 64;
pub const MAX_TABLET_TOOLS: usize = 128;
pub const MAX_TABLET_BUTTON_BINDINGS: usize = 32;

/// None inherits defaults in overrides, but means unsupported in defaults/current readings.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TabletSettings {
    pub output: Option<TabletOutput>,
    pub active_area: Option<TabletArea>,
    pub preserve_aspect: Option<bool>,
    pub pressure_curve: Option<TabletPressureCurve>,
    /// Empty means identity mapping; a binding to None disables that button.
    pub buttons: Option<Vec<TabletButtonBinding>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TabletOutput {
    /// Use the device's existing connector association, or the whole desktop.
    #[default]
    Automatic,
    Desktop,
    /// A physical connector, including a mirror. Its existing display map
    /// supplies orientation and letterbox geometry; no second map is invented.
    Display {
        name: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TabletArea {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Default for TabletArea {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            width: 1.0,
            height: 1.0,
        }
    }
}

impl TabletArea {
    pub fn validate(self) -> Result<()> {
        ensure!(
            [self.x, self.y, self.width, self.height]
                .iter()
                .all(|v| v.is_finite())
                && self.x >= 0.0
                && self.y >= 0.0
                && self.width > 0.0
                && self.height > 0.0
                && self.x + self.width <= 1.0
                && self.y + self.height <= 1.0,
            "the active tablet area must fit inside the tablet"
        );
        Ok(())
    }

    /// Crop the chosen physical area centrally to the destination's aspect.
    /// Destination dimensions are measured in the tablet's native orientation;
    /// the existing output map then rotates and places the normalized sample.
    pub fn with_aspect(self, tablet_mm: Point, destination: Point) -> Result<Self> {
        self.validate()?;
        ensure!(
            [tablet_mm.x, tablet_mm.y, destination.x, destination.y]
                .iter()
                .all(|value| value.is_finite() && *value > 0.0),
            "tablet and output sizes are unavailable"
        );
        let ratio = destination.x / destination.y;
        let width = self.width * tablet_mm.x;
        let height = self.height * tablet_mm.y;
        let mut area = self;
        if width / height > ratio {
            area.width = height * ratio / tablet_mm.x;
            area.x += (self.width - area.width) / 2.0;
        } else {
            area.height = width / ratio / tablet_mm.y;
            area.y += (self.height - area.height) / 2.0;
        }
        area.validate()?;
        Ok(area)
    }

    /// Navigation clamps at the active area's edge rather than retaining a
    /// stale interior position. Output letterboxes remain the output map's job.
    pub fn normalize(self, position: Point) -> Result<Point> {
        self.validate()?;
        ensure!(
            position.x.is_finite() && position.y.is_finite(),
            "invalid tablet position"
        );
        Ok(Point {
            x: ((position.x - self.x) / self.width).clamp(0.0, 1.0),
            y: ((position.y - self.y) / self.height).clamp(0.0, 1.0),
        })
    }

    /// Rejects out-of-area stroke samples instead of clamping (never draw along the border);
    /// out-of-bounds ends the stroke and suppresses reentry until tip-up.
    pub fn normalize_stroke(self, position: Point) -> Result<Option<Point>> {
        self.validate()?;
        ensure!(
            position.x.is_finite() && position.y.is_finite(),
            "invalid tablet position"
        );
        if !(0.0..=1.0).contains(&position.x)
            || !(0.0..=1.0).contains(&position.y)
            || position.x < self.x
            || position.y < self.y
            || position.x > self.x + self.width
            || position.y > self.y + self.height
        {
            return Ok(None);
        }
        self.normalize(position).map(Some)
    }
}

/// A monotonic pressure adjustment with fixed endpoints, applied once before
/// delivery. It affects no proximity, tip state or unsupported pressure axis.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TabletPressureCurve {
    pub gamma: f64,
}

impl Default for TabletPressureCurve {
    fn default() -> Self {
        Self { gamma: 1.0 }
    }
}

impl TabletPressureCurve {
    pub fn validate(self) -> Result<()> {
        ensure!(
            self.gamma.is_finite() && (0.1..=10.0).contains(&self.gamma),
            "pressure adjustment is outside the supported range"
        );
        Ok(())
    }

    pub fn apply(self, pressure: f64) -> Result<f64> {
        self.validate()?;
        ensure!(
            pressure.is_finite() && (0.0..=1.0).contains(&pressure),
            "invalid tablet pressure"
        );
        Ok(pressure.powf(self.gamma))
    }
}

/// Evdev button to evdev button, never an injected keyboard shortcut. The
/// native tablet path and pointer compatibility path use the same mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TabletButtonBinding {
    pub from: u32,
    pub to: Option<u32>,
}

fn is_button(code: u32) -> bool {
    // 0x160 is KEY_OK; higher evdev codes are keys and must not become button mappings.
    (0x100..=0x15f).contains(&code)
}

impl TabletSettings {
    pub fn validate(&self) -> Result<()> {
        if let Some(TabletOutput::Display { name }) = &self.output {
            ensure!(
                !name.is_empty() && name.len() <= 128 && !name.chars().any(char::is_control),
                "invalid tablet output name"
            );
        }
        if let Some(area) = self.active_area {
            area.validate()?;
        }
        if let Some(curve) = self.pressure_curve {
            curve.validate()?;
        }
        if let Some(buttons) = &self.buttons {
            ensure!(
                buttons.len() <= MAX_TABLET_BUTTON_BINDINGS,
                "too many pen button bindings"
            );
            let mut seen = BTreeSet::new();
            for button in buttons {
                ensure!(
                    is_button(button.from)
                        && button.to.is_none_or(is_button)
                        && seen.insert(button.from),
                    "invalid or duplicate pen button binding"
                );
            }
        }
        Ok(())
    }

    /// Resolve a whole candidate before applying any setting. Unsupported
    /// overrides are refused rather than silently replaced with defaults.
    pub fn resolve(&self, defaults: &Self) -> Result<Self> {
        self.validate()?;
        defaults.validate()?;
        ensure!(
            !((self.output.is_some() && defaults.output.is_none())
                || (self.active_area.is_some() && defaults.active_area.is_none())
                || (self.preserve_aspect.is_some() && defaults.preserve_aspect.is_none())
                || (self.pressure_curve.is_some() && defaults.pressure_curve.is_none())
                || (self.buttons.is_some() && defaults.buttons.is_none())),
            "this tablet does not support one of those settings"
        );
        Ok(Self {
            output: self.output.clone().or_else(|| defaults.output.clone()),
            active_area: self.active_area.or(defaults.active_area),
            preserve_aspect: self.preserve_aspect.or(defaults.preserve_aspect),
            pressure_curve: self.pressure_curve.or(defaults.pressure_curve),
            buttons: self.buttons.clone().or_else(|| defaults.buttons.clone()),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TabletDevice {
    /// Same monotonic connection-identity allocator as the input inventory.
    pub device: u64,
    pub name: String,
    pub identity: PointerDeviceIdentity,
    pub size_mm: Option<Point>,
    pub defaults: TabletSettings,
    pub current: TabletSettings,
    pub configured: TabletSettings,
    /// Includes an explicit readback/rollback problem; never claims success
    /// from a setter alone.
    pub problem: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TabletDeviceInventory {
    pub serial: u64,
    pub devices: Vec<TabletDevice>,
    pub tools: Vec<DesktopTabletTool>,
    pub truncated: bool,
}

impl TabletDeviceInventory {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.devices.len() <= MAX_TABLET_DEVICES && self.tools.len() <= MAX_TABLET_TOOLS,
            "tablet inventory is too large"
        );
        ensure!(
            self.serial != 0 || (self.devices.is_empty() && self.tools.is_empty()),
            "tablet inventory has no lifetime"
        );
        let mut devices = BTreeSet::new();
        for device in &self.devices {
            ensure!(
                device.device != 0 && devices.insert(device.device),
                "invalid or duplicate tablet connection"
            );
            let identity = &device.identity;
            for text in [
                &device.name,
                &identity.bus,
                &identity.serial,
                &identity.port,
                &identity.interface,
            ] {
                ensure!(
                    text.len() <= 128 && !text.chars().any(char::is_control),
                    "invalid tablet identity text"
                );
            }
            ensure!(
                device
                    .problem
                    .as_ref()
                    .is_none_or(|text| text.len() <= 1024),
                "tablet problem is too long"
            );
            if let Some(size) = device.size_mm {
                ensure!(
                    size.x.is_finite() && size.y.is_finite() && size.x > 0.0 && size.y > 0.0,
                    "invalid tablet dimensions"
                );
            }
            device.defaults.validate()?;
            device.current.validate()?;
            device.configured.resolve(&device.defaults)?;
        }
        let mut tools = BTreeSet::new();
        for tool in &self.tools {
            ensure!(
                devices.contains(&tool.device) && tool.tool != 0 && tools.insert(tool.tool),
                "invalid or duplicate tablet tool connection"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TabletDeviceConfiguration {
    pub device: u64,
    pub settings: TabletSettings,
}

/// Validate and resolve every candidate against one exact inventory before
/// the owning thread performs a write. Readback and rollback use that same
/// retained snapshot; a newer hotplug serial invalidates the whole batch.
pub fn resolve_tablet_configurations(
    inventory: &TabletDeviceInventory,
    serial: u64,
    configurations: &[TabletDeviceConfiguration],
) -> Result<Vec<TabletDeviceConfiguration>> {
    inventory.validate()?;
    ensure!(
        serial != 0 && serial == inventory.serial,
        "the tablet list changed; refresh it and try again"
    );
    ensure!(
        configurations.len() <= MAX_TABLET_DEVICES,
        "too many tablet configurations"
    );
    let mut seen = BTreeSet::new();
    configurations
        .iter()
        .map(|configuration| {
            ensure!(
                configuration.device != 0 && seen.insert(configuration.device),
                "invalid or duplicate tablet connection"
            );
            let device = inventory
                .devices
                .iter()
                .find(|device| device.device == configuration.device)
                .context("the tablet was disconnected")?;
            Ok(TabletDeviceConfiguration {
                device: configuration.device,
                settings: configuration.settings.resolve(&device.defaults)?,
            })
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopTabletToolKind {
    Pen,
    Eraser,
    Brush,
    Pencil,
    Airbrush,
    Mouse,
    Lens,
    Totem,
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopTabletToolCapabilities {
    pub pressure: bool,
    pub distance: bool,
    pub tilt: bool,
    pub rotation: bool,
    pub slider: bool,
    pub wheel: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopTabletTool {
    pub device: u64,
    /// Broker-allocated ID; distinct across devices even when hardware_serial and hardware_id are
    /// 0.
    pub tool: u64,
    pub kind: DesktopTabletToolKind,
    pub hardware_serial: u64,
    pub hardware_id: u64,
    pub unique: bool,
    pub capabilities: DesktopTabletToolCapabilities,
}

/// None means this axis did not change, including each independent tilt
/// component. A zero value is an actual changed sample, never a missing axis.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TabletToolAxes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<Point>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<Point>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pressure: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distance: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tilt_x: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tilt_y: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotation: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slider: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wheel: Option<TabletToolWheel>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TabletToolWheel {
    pub degrees: f64,
    pub clicks: i32,
}

impl TabletToolAxes {
    pub fn validate(self) -> Result<()> {
        for point in [self.position, self.delta].into_iter().flatten() {
            ensure!(
                point.x.is_finite() && point.y.is_finite(),
                "invalid tablet coordinates"
            );
        }
        for value in [self.pressure, self.distance].into_iter().flatten() {
            ensure!(
                value.is_finite() && (0.0..=1.0).contains(&value),
                "invalid normalized tablet axis"
            );
        }
        for value in [self.tilt_x, self.tilt_y].into_iter().flatten() {
            ensure!(
                value.is_finite() && (-90.0..=90.0).contains(&value),
                "invalid tablet tilt"
            );
        }
        if let Some(value) = self.rotation {
            ensure!(
                value.is_finite() && (0.0..360.0).contains(&value),
                "invalid tablet rotation"
            );
        }
        if let Some(value) = self.slider {
            ensure!(
                value.is_finite() && (-1.0..=1.0).contains(&value),
                "invalid tablet slider"
            );
        }
        if let Some(wheel) = self.wheel {
            ensure!(wheel.degrees.is_finite(), "invalid tablet wheel");
        }
        Ok(())
    }
}

/// Axis/button/tip changes stay in observed order, followed by Frame. A
/// native tablet-aware surface receives these through tablet-v2 alone; only
/// an unaware surface receives the broker's single pointer navigation path.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopTabletEvent {
    pub device: u64,
    pub tool: u64,
    pub time: InputTime,
    pub change: DesktopTabletChange,
    /// The broker's number of this physical press, from the count
    /// `DesktopEvent::PointerButton`'s `press_sequence` uses; present only on
    /// a tip-down or button press the broker received from a device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub press_sequence: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DesktopTabletChange {
    ProximityIn {
        axes: TabletToolAxes,
    },
    Axes {
        axes: TabletToolAxes,
    },
    Tip {
        down: bool,
    },
    Button {
        button: u32,
        state: DesktopPointerButtonState,
    },
    ProximityOut,
    Cancel {
        reason: InputCancelReason,
    },
    Removed,
    Frame,
}

impl DesktopTabletEvent {
    pub fn validate(self) -> Result<()> {
        ensure!(
            self.device != 0 && self.tool != 0 && self.time.epoch != 0,
            "tablet source is unavailable"
        );
        match self.change {
            DesktopTabletChange::ProximityIn { axes } | DesktopTabletChange::Axes { axes } => {
                axes.validate()?
            }
            DesktopTabletChange::Button { button, .. } => {
                ensure!(is_button(button), "invalid pen button")
            }
            _ => {}
        }
        Ok(())
    }

    pub fn validate_for(self, tool: &DesktopTabletTool) -> Result<()> {
        self.validate()?;
        ensure!(
            self.device == tool.device && self.tool == tool.tool,
            "tablet tool changed"
        );
        if let DesktopTabletChange::ProximityIn { axes } | DesktopTabletChange::Axes { axes } =
            self.change
        {
            let supported = tool.capabilities;
            ensure!(
                (axes.pressure.is_none() || supported.pressure)
                    && (axes.distance.is_none() || supported.distance)
                    && ((axes.tilt_x.is_none() && axes.tilt_y.is_none()) || supported.tilt)
                    && (axes.rotation.is_none() || supported.rotation)
                    && (axes.slider.is_none() || supported.slider)
                    && (axes.wheel.is_none() || supported.wheel),
                "tablet axis is unsupported"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum TabletInputAction {
    Query {
        request: u64,
    },
    Configure {
        request: u64,
        serial: u64,
        configurations: Vec<TabletDeviceConfiguration>,
    },
}

impl TabletInputAction {
    pub fn validate(&self) -> Result<()> {
        let request = match self {
            Self::Query { request } => *request,
            Self::Configure {
                request,
                serial,
                configurations,
            } => {
                ensure!(
                    *serial != 0 && configurations.len() <= MAX_TABLET_DEVICES,
                    "invalid tablet configuration inventory"
                );
                let mut seen = BTreeSet::new();
                for configuration in configurations {
                    ensure!(
                        configuration.device != 0 && seen.insert(configuration.device),
                        "invalid or duplicate tablet connection"
                    );
                    configuration.settings.validate()?;
                }
                *request
            }
        };
        ensure!(request != 0, "tablet operation needs a request identity");
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TabletConfigurationOutcome {
    Applied,
    StaleInventory,
    UnsupportedSetting,
    InvalidConfiguration,
    DeviceRemoved,
    ApplyFailed,
    RollbackFailed,
    Busy,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TabletDevicesEvent {
    pub request: Option<u64>,
    pub inventory: TabletDeviceInventory,
    /// None for inventory observations and successful queries. Some for an
    /// explicit configuration result or a failed explicit request.
    pub outcome: Option<TabletConfigurationOutcome>,
    pub error: Option<String>,
}

impl TabletDevicesEvent {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.request != Some(0),
            "tablet reply has no request identity"
        );
        ensure!(
            self.outcome.is_none() || self.request.is_some(),
            "tablet configuration reply has no request"
        );
        ensure!(
            self.error.as_ref().is_none_or(|text| text.len() <= 1024),
            "tablet error is too long"
        );
        self.inventory.validate()
    }
}

#[cfg(test)]
#[path = "tablet_tests.rs"]
mod tests;

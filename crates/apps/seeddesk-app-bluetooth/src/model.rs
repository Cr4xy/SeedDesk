//! Pure UI state snapshot of adapters and devices, decoupled from D-Bus so `crate::bluez` builds it
//! from bus replies and tests construct it directly.

use seeddesk_app_services::obex_protocol::{DeviceId, ProviderId};

/// Device category mapped from BlueZ's class-derived freedesktop icon name into a user-facing kind.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Headphones,
    Speaker,
    Microphone,
    Phone,
    Computer,
    Mouse,
    Keyboard,
    Gamepad,
    Tablet,
    Printer,
    Camera,
    Display,
    Watch,
    Car,
    #[default]
    Unknown,
}

impl Kind {
    #[must_use]
    pub fn from_icon(icon: &str) -> Self {
        match icon {
            "audio-headset" | "audio-headphones" => Self::Headphones,
            "audio-speakers" | "audio-card" => Self::Speaker,
            "audio-input-microphone" => Self::Microphone,
            "phone" => Self::Phone,
            "computer" | "network-wireless" => Self::Computer,
            "input-mouse" => Self::Mouse,
            "input-keyboard" => Self::Keyboard,
            "input-gaming" => Self::Gamepad,
            "input-tablet" => Self::Tablet,
            "printer" => Self::Printer,
            "camera-photo" | "camera-video" => Self::Camera,
            "video-display" | "tv" => Self::Display,
            "watch" => Self::Watch,
            "multimedia-player" => Self::Speaker,
            "car" => Self::Car,
            _ => Self::Unknown,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Adapter {
    pub path: String,
    pub name: String,
    pub address: String,
    pub powered: bool,
    pub discovering: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Device {
    /// The bus object this device is, which is what every request names and
    /// what a selection is remembered by. It outlives one refresh; a row
    /// index does not.
    pub path: String,
    /// The adapter that can see it, which is what has to be asked to forget
    /// it.
    pub adapter: String,
    pub address: String,
    pub name: String,
    /// Whether that name is the device's own or made up out of its address.
    pub named: bool,
    pub kind: Kind,
    pub paired: bool,
    pub trusted: bool,
    pub connected: bool,
    /// How strong the last advertisement was, in dBm, when one was heard
    /// during this search. A remembered device that is not advertising has
    /// none.
    pub signal: Option<i16>,
    pub battery: Option<u8>,
}

impl Device {
    #[must_use]
    pub const fn state(&self) -> State {
        if self.connected {
            State::Connected
        } else if self.paired {
            State::Remembered
        } else {
            State::Nearby
        }
    }

    /// Maps dBm signal strength to presenter signal bars (−50 dBm or stronger is next to the
    /// machine; −90 dBm is barely detectable).
    #[must_use]
    pub fn bars(&self) -> Option<i32> {
        let signal = self.signal?;
        Some(match signal {
            -55..=i16::MAX => 4,
            -67..=-56 => 3,
            -78..=-68 => 2,
            -89..=-79 => 1,
            _ => 0,
        })
    }
}

/// The three runs a device list falls into, which are also its headings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    Connected,
    Remembered,
    Nearby,
}

impl State {}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// The authenticated BlueZ owner, even without a cross-connection binding.
    pub owner: String,
    /// The actual bus and service owner from which these facts were read.
    /// Unknown binding keeps ordinary radio controls usable but cannot admit
    /// an OBEX operation on a separate connection.
    pub binding: Option<ServiceBinding>,
    /// Correlation label stamped by the backend for this observed binding
    /// incarnation. The helper still verifies GUID, owner and current objects.
    pub provider: Option<ProviderId>,
    pub adapters: Vec<Adapter>,
    pub devices: Vec<Device>,
}

/// Facts captured by the existing Bluetooth connection, not a live connection
/// capability. A helper must compare both values with its authenticated bus
/// before admitting the selected device; a local epoch alone cannot do that.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceBinding {
    pub bus_id: String,
    pub owner: String,
}

impl ServiceBinding {
    pub fn new(bus_id: String, owner: String) -> Option<Self> {
        let value = Self { bus_id, owner };
        value.valid().then_some(value)
    }

    pub fn valid(&self) -> bool {
        let Some(unique) = self.owner.strip_prefix(':') else {
            return false;
        };
        self.bus_id.len() == 32
            && self.bus_id.bytes().all(|byte| byte.is_ascii_hexdigit())
            && unique.contains('.')
            && unique.split('.').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
            })
    }
}

impl Snapshot {
    /// Both observations must come from this same backend snapshot. Neither
    /// a local epoch nor a deserialized binding is a connection capability.
    pub fn exchange_context(&self) -> Option<(ProviderId, ServiceBinding)> {
        let provider = self.provider.as_ref()?;
        let binding = self.binding.as_ref()?;
        (provider.valid() && binding.valid() && provider.unique_owner == binding.owner)
            .then(|| (provider.clone(), binding.clone()))
    }

    /// Preserve actual object paths from the selected snapshot. Never derive
    /// an adapter or device path from a Bluetooth address or display row.
    pub fn exchange_device(&self, path: &str) -> Option<(DeviceId, ServiceBinding)> {
        let (bluez, binding) = self.exchange_context()?;
        let device = self.devices.iter().find(|device| device.path == path)?;
        if !self
            .adapters
            .iter()
            .any(|adapter| adapter.path == device.adapter)
        {
            return None;
        }
        let identity = DeviceId {
            bluez,
            adapter_path: device.adapter.clone(),
            device_path: device.path.clone(),
            address: device.address.clone(),
        };
        identity.valid().then_some((identity, binding))
    }

    /// How many devices on one adapter have been heard during this search,
    /// named or not. BlueZ reports a signal only for a device it heard while
    /// searching, so none at all is a search nothing has answered.
    #[must_use]
    pub fn answered(&self, adapter: &str) -> usize {
        self.devices
            .iter()
            .filter(|device| device.adapter == adapter && device.signal.is_some())
            .count()
    }

    #[must_use]
    pub fn device(&self, path: &str) -> Option<&Device> {
        self.devices.iter().find(|device| device.path == path)
    }
}

//! Bus-agnostic networking model shared by UI, painter, inspection, and worker so tests can
//! construct Machine values without a running NetworkManager.

/// What one device is for. The numbers are NetworkManager's own device types;
/// only the ones this window has something particular to say about are named.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Ethernet,
    Wireless,
    Modem,
    Bridge,
    Bond,
    Vlan,
    Tunnel,
    Loopback,
    #[default]
    Other,
}

impl Kind {
    /// Whether the user can manually connect/disconnect this device; excludes loopback and
    /// externally managed tunnels.
    #[must_use]
    pub const fn is_controllable(self) -> bool {
        matches!(
            self,
            Self::Ethernet | Self::Wireless | Self::Modem | Self::Bridge | Self::Bond | Self::Vlan
        )
    }
}

/// Where one device has got to. These follow NetworkManager's own ladder, cut
/// down to the steps a person can tell apart by looking.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Unknown,
    Unmanaged,
    Unavailable,
    Disconnected,
    Connecting,
    NeedsAuthentication,
    Connected,
    Disconnecting,
    Failed,
}

impl State {
    #[must_use]
    pub const fn is_up(self) -> bool {
        matches!(self, Self::Connected)
    }

    /// Whether the machine is part-way through bringing this device up or
    /// taking it down, which is when the window keeps asking more often.
    #[must_use]
    pub const fn is_settling(self) -> bool {
        matches!(
            self,
            Self::Connecting | Self::NeedsAuthentication | Self::Disconnecting
        )
    }

    #[must_use]
    pub const fn can_connect(self) -> bool {
        matches!(self, Self::Disconnected | Self::Failed | Self::Unknown)
    }

    #[must_use]
    pub const fn can_disconnect(self) -> bool {
        matches!(
            self,
            Self::Connected | Self::Connecting | Self::NeedsAuthentication
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reach {
    #[default]
    Unknown,
    None,
    Portal,
    Limited,
    Full,
}

impl Reach {}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Security {
    #[default]
    Open,
    Owe,
    /// The broken old one. Still on the air in places, and worth naming as the
    /// thing it is rather than as "secured".
    Wep,
    Wpa,
    Wpa2,
    Wpa3,
    /// A network authenticated through 802.1X.
    Enterprise,
}

impl Security {
    /// Whether joining this network means typing a passphrase into this
    /// window. An open network needs none, and an enterprise one needs more
    /// than one line of text.
    #[must_use]
    pub const fn wants_passphrase(self) -> bool {
        matches!(self, Self::Wep | Self::Wpa | Self::Wpa2 | Self::Wpa3)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Address {
    pub address: String,
    pub prefix: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Addressing {
    pub addresses: Vec<Address>,
    pub gateway: String,
    pub nameservers: Vec<String>,
    pub domains: Vec<String>,
}

impl Addressing {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.addresses.is_empty()
            && self.gateway.is_empty()
            && self.nameservers.is_empty()
            && self.domains.is_empty()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Network {
    /// The bus object, which is what a scan result is asked to join by.
    pub path: String,
    /// The name as it is meant to be read. A network whose name is not text at
    /// all is still shown, because it is still a network somebody may know.
    pub name: String,
    /// The name exactly as it is on the air, which is what a new connection
    /// has to be built out of.
    pub raw_name: Vec<u8>,
    /// Nought to a hundred, as the radio reports it.
    pub strength: u8,
    /// Megahertz, which is what says whether this is the crowded band or not.
    pub frequency: u32,
    pub security: Security,
    pub enterprise_suite_b_only: bool,
    pub active: bool,
    pub saved: Option<Saved>,
}

impl Network {
    #[must_use]
    pub fn is_hidden(&self) -> bool {
        self.raw_name.is_empty()
    }
}

/// What a stored wireless profile makes of its radio. NetworkManager reads an
/// absent mode as infrastructure, so that is the default here too.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WirelessMode {
    #[default]
    Infrastructure,
    AccessPoint,
    /// Ad-hoc, mesh, or a mode this window does not know.
    Other,
}

impl WirelessMode {
    /// NetworkManager's `802-11-wireless.mode`, where empty means absent.
    #[must_use]
    pub fn of(mode: &str) -> Self {
        match mode {
            "" | "infrastructure" => Self::Infrastructure,
            "ap" => Self::AccessPoint,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Saved {
    pub path: String,
    /// The profile's own identity, which a path alone is not: a restarted
    /// manager may give the same path to another profile.
    pub uuid: String,
    pub id: String,
    /// NetworkManager's own connection type, for example `802-11-wireless`.
    pub kind: String,
    pub ssid: Vec<u8>,
    pub interface: String,
    pub autoconnect: bool,
    pub key_management: String,
    pub mode: WirelessMode,
}

impl Saved {
    /// Whether this profile joins an ordinary Wi-Fi network, which is the only
    /// kind a wireless row or a radio's Connect may bring up. A hotspot this
    /// machine offers has its own guarded start.
    #[must_use]
    pub fn is_infrastructure(&self) -> bool {
        self.kind == "802-11-wireless" && self.mode == WirelessMode::Infrastructure
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Active {
    pub path: String,
    pub id: String,
    pub kind: String,
    pub default4: bool,
    pub default6: bool,
}

/// How many bytes one interface has carried since the machine started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub received: u64,
    pub sent: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Device {
    pub path: String,
    pub interface: String,
    pub kind: Kind,
    pub state: State,
    pub reason: Option<&'static str>,
    pub managed: bool,
    pub driver: String,
    pub hardware_address: String,
    pub mtu: u32,
    /// A wired device's negotiated speed in megabits, and a wireless device's
    /// in kilobits. Both are nought when the machine does not know.
    pub speed: u32,
    pub carrier: Option<bool>,
    pub ipv4: Addressing,
    pub ipv6: Addressing,
    pub active: Option<Active>,
    /// Every wireless network this device can see, strongest first.
    pub networks: Vec<Network>,
    pub available: Vec<Saved>,
    pub counters: Counters,
}

impl Device {
    #[must_use]
    pub fn is_default_route(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|active| active.default4 || active.default6)
    }

    #[must_use]
    pub fn joined(&self) -> Option<&Network> {
        self.networks.iter().find(|network| network.active)
    }

    /// The stored connection this window would bring up if the person pressed
    /// Connect: the one already chosen for this device, strongest network
    /// first for a radio, and otherwise simply the first one there is.
    #[must_use]
    pub fn best_saved(&self) -> Option<&Saved> {
        if self.kind == Kind::Wireless {
            // A radio's rows only ever carry ordinary Wi-Fi profiles; one not
            // on the air, such as a hidden network, must be one too.
            return self
                .networks
                .iter()
                .find_map(|network| network.saved.as_ref())
                .or_else(|| {
                    self.available
                        .iter()
                        .find(|saved| saved.is_infrastructure())
                });
        }
        self.available.first()
    }

    #[must_use]
    pub fn network_of_saved(&self, path: &str) -> Option<&Network> {
        self.networks.iter().find(|network| {
            network
                .saved
                .as_ref()
                .is_some_and(|saved| saved.path == path)
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Machine {
    /// The unique bus owner whose snapshot this is, for deliberate pinned actions.
    pub manager_owner: String,
    pub manager_version: String,
    pub networking: bool,
    /// Whether the wireless radio is switched on, and whether a switch on the
    /// machine itself has it off — which no button in this window can undo.
    pub wireless: bool,
    pub wireless_hardware: bool,
    pub has_wireless: bool,
    pub reach: Reach,
    pub captive: super::captive::Status,
    /// NM-only facts from the existing network refresh. A deliberate Radios(Read)
    /// produces the full NM+BlueZ snapshot without adding a background poll.
    pub radios: super::radio::Snapshot,
    pub devices: Vec<Device>,
    /// Every connection attempt the manager still holds, by its object path.
    /// One missing here has ended, however it ended.
    pub activations: Vec<String>,
}

impl Machine {
    /// The device with this interface name, when there is one. Nothing in the
    /// window looks a device up by name — it holds the one it is showing — so
    /// this exists for the tests that state a machine and then ask about it.
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn device(&self, interface: &str) -> Option<&Device> {
        self.devices
            .iter()
            .find(|device| device.interface == interface)
    }

    #[must_use]
    pub fn default_route(&self) -> Option<&Device> {
        self.devices.iter().find(|device| device.is_default_route())
    }

    #[must_use]
    pub fn is_online(&self) -> bool {
        self.devices
            .iter()
            .any(|device| device.state.is_up() && device.kind.is_controllable())
    }

    #[must_use]
    pub fn is_settling(&self) -> bool {
        self.devices.iter().any(|device| device.state.is_settling())
    }
}

//! WPA2-only hotspots. NetworkManager owns sharing, DHCP, NAT and firewall.
use super::vpn::{validate_interface, validate_name, CreationDraft, Form};
use super::{
    flag, number, object, text, Objects, ACTIVE_INTERFACE, DEVICE_INTERFACE, MANAGER_INTERFACE,
    MANAGER_PATH, WIRELESS_INTERFACE,
};
use crate::dbus_util;
use crate::enterprise::{replace, strings, Secret};
use crate::model::Security;
use seeddesk_app_services::dbus::Value;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Draft {
    pub name: String,
    pub interface: String,
    /// UTF-8 bytes exactly as entered, not trimmed before use on the air.
    pub ssid: String,
    pub passphrase: Secret,
}
impl CreationDraft for Draft {
    fn clear_secrets(&mut self) {
        self.passphrase.0.clear();
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub device: String,
    pub interface: String,
    pub managed: bool,
    pub available: bool,
    pub radio_enabled: bool,
    pub hardware_enabled: bool,
    pub ap: Option<bool>,
    pub wpa2: Option<bool>,
    /// A radio already in use can lose its uplink when switched to AP mode.
    pub disruption: Disruption,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Disruption {
    #[default]
    None,
    /// Concurrency cannot be proven by NetworkManager's AP capability flag.
    MayDisconnect { connection: String },
}
impl Capabilities {
    pub fn from_objects(objects: &Objects, device: &str) -> Self {
        let Some(properties) = objects.properties(device, DEVICE_INTERFACE) else {
            return Self::default();
        };
        let Some(wireless) = objects.properties(device, WIRELESS_INTERFACE) else {
            return Self::default();
        };
        let bits = wireless
            .entry("WirelessCapabilities")
            .and_then(Value::as_u64);
        let manager = objects.properties(MANAGER_PATH, MANAGER_INTERFACE);
        let active = object(properties, "ActiveConnection");
        let disruption = active
            .map(|path| Disruption::MayDisconnect {
                connection: objects
                    .properties(&path, ACTIVE_INTERFACE)
                    .map(|p| text(p, "Id"))
                    .unwrap_or_default(),
            })
            .unwrap_or_default();
        Self {
            device: device.into(),
            interface: text(properties, "Interface"),
            managed: flag(properties, "Managed") == Some(true),
            available: number(properties, "DeviceType") == 2
                && matches!(number(properties, "State"), 30 | 100 | 120),
            radio_enabled: manager.and_then(|p| flag(p, "WirelessEnabled")) == Some(true),
            hardware_enabled: manager.and_then(|p| flag(p, "WirelessHardwareEnabled"))
                == Some(true),
            ap: bits.map(|b| b & 0x40 != 0),
            wpa2: bits.map(|b| b & 0x28 == 0x28),
            disruption,
        }
    }
    pub fn validate(&self, interface: &str) -> Result<(), String> {
        validate_interface(interface)?;
        if self.device.is_empty() || self.interface != interface || !self.managed || !self.available
        {
            return Err("Choose an available Wi-Fi device managed by NetworkManager.".into());
        }
        if !self.radio_enabled || !self.hardware_enabled {
            return Err("Turn on the Wi-Fi radio before setting up a hotspot.".into());
        }
        if self.ap != Some(true) {
            return Err("This Wi-Fi device does not report support for hotspot mode.".into());
        }
        if self.wpa2 != Some(true) {
            return Err("This Wi-Fi device does not report WPA2 with AES support. A secured hotspot cannot be created here.".into());
        }
        Ok(())
    }
    pub fn disruption_message(&self) -> Option<&'static str> {
        match self.disruption {
            Disruption::None => None,
            Disruption::MayDisconnect {..} => Some("Starting this hotspot may disconnect the Wi-Fi connection on the same radio. Use another connection for internet sharing."),
        }
    }
}

impl Draft {
    pub fn for_device(capabilities: &Capabilities) -> Self {
        Self {
            name: "Hotspot".into(),
            interface: capabilities.interface.clone(),
            ssid: "SeedDesk".into(),
            passphrase: Secret::default(),
        }
    }
    pub fn validate(&self, capabilities: &Capabilities) -> Result<(), String> {
        validate_name(&self.name)?;
        capabilities.validate(&self.interface)?;
        if self.ssid.trim().is_empty()
            || self.ssid.len() > 32
            || self.ssid.chars().any(char::is_control)
        {
            return Err(
                "Enter a Wi-Fi name of 1 to 32 UTF-8 bytes without control characters.".into(),
            );
        }
        if !(8..=63).contains(&self.passphrase.0.len())
            || !self
                .passphrase
                .0
                .bytes()
                .all(|c| (0x20..=0x7e).contains(&c))
        {
            return Err("Enter a hotspot passphrase of 8 to 63 printable ASCII characters.".into());
        }
        Ok(())
    }
    /// Save a WPA2/CCMP-only AP, with explicit start required. No open fallback.
    pub fn settings(&self, uuid: &str, capabilities: &Capabilities) -> Result<Value, String> {
        self.validate(capabilities)?;
        if !super::vpn::uuid_valid(uuid) {
            return Err("A new hotspot needs a valid unique identity. Reopen the editor.".into());
        }
        let mut settings = super::wireless_connection(
            &self.name,
            self.ssid.as_bytes(),
            Security::Wpa2,
            &self.passphrase.0,
        );
        dbus_util::update_section_props(
            &mut settings,
            "connection",
            [
                ("uuid", Value::Str(uuid.into())),
                ("interface-name", Value::Str(self.interface.clone())),
                ("autoconnect", Value::Bool(false)),
            ],
        );
        dbus_util::update_section_props(
            &mut settings,
            "802-11-wireless",
            [("mode", Value::Str("ap".into()))],
        );
        dbus_util::update_section_props(
            &mut settings,
            "802-11-wireless-security",
            [
                ("proto", strings(&["rsn"])),
                ("pairwise", strings(&["ccmp"])),
                ("group", strings(&["ccmp"])),
                ("psk-flags", Value::U32(0)),
            ],
        );
        replace(
            &mut settings,
            "ipv4",
            dbus_util::props([("method", Value::Str("shared".into()))]),
            false,
        );
        replace(
            &mut settings,
            "ipv6",
            dbus_util::props([("method", Value::Str("disabled".into()))]),
            false,
        );
        Ok(settings)
    }
}

/// Check a freshly loaded saved profile before the generic exact-identity
/// Activate command. This never fetches secrets or changes saved settings.
pub fn validate_start(settings: &Value, capabilities: &Capabilities) -> Result<(), String> {
    let failure = || "That saved profile is not a WPA2 secured hotspot supported here.".to_owned();
    let connection = settings.entry("connection").ok_or_else(failure)?;
    capabilities.validate(&text(connection, "interface-name"))?;
    let wireless = settings.entry("802-11-wireless").ok_or_else(failure)?;
    let security = settings
        .entry("802-11-wireless-security")
        .ok_or_else(failure)?;
    let ipv4 = settings.entry("ipv4").ok_or_else(failure)?;
    if text(connection, "type") != "802-11-wireless"
        || text(wireless, "mode") != "ap"
        || text(security, "key-mgmt") != "wpa-psk"
        || text(ipv4, "method") != "shared"
        || super::strings(security, "proto") != ["rsn"]
        || super::strings(security, "pairwise") != ["ccmp"]
        || super::strings(security, "group") != ["ccmp"]
    {
        return Err(failure());
    }
    Ok(())
}

impl Form<Draft> {
    pub fn submit(
        &mut self,
        token: u64,
        uuid: &str,
        capabilities: &Capabilities,
    ) -> Result<Value, String> {
        self.begin(token, self.draft().settings(uuid, capabilities))
    }
}

#[cfg(test)]
#[path = "hotspot_tests.rs"]
mod tests;

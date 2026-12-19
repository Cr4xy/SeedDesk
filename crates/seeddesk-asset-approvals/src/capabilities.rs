//! The capabilities an asset repository app or theme declares, the risk they carry,
//! and how what a later commit asks for compares with what the person
//! approved.
//!
//! These are the types the approvals record keeps for each app
//! ([`ApprovedAppCapabilities`]) and the one comparison
//! ([`diff_app_capabilities`]) every reader of that record applies: the
//! Mutator before it builds a commit, Settings before the person approves
//! one, and the broker before it lets an installed build run. The wire shape
//! of [`AppCapabilities`], [`NetworkCapability`] and [`HidDeviceCapability`]
//! matches `seeddesk-core`'s schema-12 repository app catalog byte for byte.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Independently requested theme operations. A package declaration describes
/// what the theme wants. Only the person's separate decision can allow it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemePermission {
    RunModule,
    DrawOverlay,
    ReadScreen,
    ReadPointer,
    /// Use ordinary window boundaries as obstacles in a desktop simulation.
    ReactToWindows,
    /// Bend an ordinary window interactively, without moving its controls.
    DeformWindows,
    /// Couple ordinary controls through a shared mechanical simulation.
    LinkControls,
}

/// Keep a stable order in review records. Unknown names, repeated names and
/// non-string entries invalidate the list, including in a saved review.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<String>")]
pub struct ThemePermissions(pub BTreeSet<ThemePermission>);

impl TryFrom<Vec<String>> for ThemePermissions {
    type Error = &'static str;

    fn try_from(names: Vec<String>) -> Result<Self, Self::Error> {
        use serde::de::value::{Error, StringDeserializer};
        let mut permissions = BTreeSet::new();
        for name in names {
            let permission = ThemePermission::deserialize(StringDeserializer::<Error>::new(name))
                .map_err(|_| "unknown theme permission")?;
            if !permissions.insert(permission) {
                return Err("a theme permission was listed twice");
            }
        }
        Ok(Self(permissions))
    }
}

pub const MAX_CAPABILITY_NETWORK_DOMAINS: usize = 32;
pub const MAX_CAPABILITY_NETWORK_DOMAIN_BYTES: usize = 253;
pub const MAX_CAPABILITY_HID_DEVICES: usize = 16;
pub const MAX_CAPABILITY_APP_IPC: usize = 8;
pub const MAX_CAPABILITY_APP_IPC_BYTES: usize = 48;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum NetworkCapability {
    #[default]
    None,
    Domains {
        domains: Vec<String>,
    },
    Internet,
}

impl<'de> Deserialize<'de> for NetworkCapability {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct NetworkCapabilityVisitor;

        impl<'de> serde::de::Visitor<'de> for NetworkCapabilityVisitor {
            type Value = NetworkCapability;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a network capability object")
            }

            fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut mode: Option<String> = None;
                let mut domains: Option<Vec<String>> = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "mode" => {
                            if mode.is_some() {
                                return Err(serde::de::Error::duplicate_field("mode"));
                            }
                            mode = Some(map.next_value()?);
                        }
                        "domains" => {
                            if domains.is_some() {
                                return Err(serde::de::Error::duplicate_field("domains"));
                            }
                            domains = Some(map.next_value()?);
                        }
                        other => {
                            return Err(serde::de::Error::unknown_field(
                                other,
                                &["mode", "domains"],
                            ));
                        }
                    }
                }
                let mode = mode.ok_or_else(|| serde::de::Error::missing_field("mode"))?;
                match mode.as_str() {
                    "none" => {
                        if domains.is_some() {
                            return Err(serde::de::Error::unknown_field("domains", &["mode"]));
                        }
                        Ok(NetworkCapability::None)
                    }
                    "internet" => {
                        if domains.is_some() {
                            return Err(serde::de::Error::unknown_field("domains", &["mode"]));
                        }
                        Ok(NetworkCapability::Internet)
                    }
                    "domains" => {
                        let domains =
                            domains.ok_or_else(|| serde::de::Error::missing_field("domains"))?;
                        Ok(NetworkCapability::Domains { domains })
                    }
                    other => Err(serde::de::Error::unknown_variant(
                        other,
                        &["none", "domains", "internet"],
                    )),
                }
            }
        }

        deserializer.deserialize_map(NetworkCapabilityVisitor)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HidDeviceCapability {
    pub vendor: u16,
    pub product: u16,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppCapabilities {
    #[serde(default)]
    pub network: NetworkCapability,
    #[serde(default)]
    pub midi: bool,
    /// Audio capture (mic or loopback of other apps); playback needs no capability. Omitted when
    /// false to keep serialized records backwards-compatible.
    #[serde(default, skip_serializing_if = "is_false")]
    pub recording: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub inspect_desktop: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub control_desktop: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub tray: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hid: Vec<HidDeviceCapability>,
    #[serde(default)]
    pub mutator_attention: bool,
    #[serde(default)]
    pub keyring: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub app_ipc: Vec<String>,
    #[serde(default)]
    pub host_access: bool,
}

impl AppCapabilities {
    #[must_use]
    pub fn is_default(&self) -> bool {
        matches!(self.network, NetworkCapability::None)
            && !self.midi
            && !self.recording
            && !self.inspect_desktop
            && !self.control_desktop
            && !self.tray
            && self.hid.is_empty()
            && !self.mutator_attention
            && !self.keyring
            && self.app_ipc.is_empty()
            && !self.host_access
    }

    pub fn validate(&self) -> Result<(), String> {
        validate_app_capabilities(self)
    }

    #[must_use]
    pub fn risk_level(&self) -> RiskLevel {
        classify_risk(self)
    }

    #[must_use]
    pub fn facts(&self, background: bool) -> Vec<CapabilityFact> {
        capability_facts(background, self)
    }
}

/// Deterministic 4-level risk classification; variant declaration order defines Ord from lowest to
/// highest exposure.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum RiskLevel {
    /// Own app data and user-chosen files only; no network, hardware, keyring,
    /// service IPC, or host access.
    #[default]
    IsolatedOffline,
    LocalAccess,
    NetworkAccess,
    UnconfinedHost,
}

/// Structured, grammar-free capability fact so Settings UI can localize every
/// item cleanly without concatenating untranslated fragments.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum CapabilityFact {
    NetworkNone,
    NetworkDomains(Vec<String>),
    NetworkInternet,
    Background,
    /// The app opens no window and has no entry in Start.
    Noninteractive,
    Midi,
    Recording,
    InspectDesktop,
    ControlDesktop,
    Tray,
    Hid {
        vendor: u16,
        product: u16,
    },
    MutatorAttention,
    Keyring,
    AppIpc(String),
    HostAccess,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovedAppCapabilities {
    #[serde(default)]
    pub background: bool,
    /// App opens no window and has no launcher entry; omitted when false to keep windowed-app
    /// approval records backwards-compatible.
    #[serde(default, skip_serializing_if = "is_false")]
    pub noninteractive: bool,
    #[serde(default, skip_serializing_if = "AppCapabilities::is_default")]
    pub capabilities: AppCapabilities,
}

impl ApprovedAppCapabilities {
    #[must_use]
    pub fn facts(&self) -> Vec<CapabilityFact> {
        let mut facts = capability_facts(self.background, &self.capabilities);
        if self.noninteractive {
            let after = facts
                .iter()
                .position(|fact| *fact == CapabilityFact::Background)
                .map_or(facts.len(), |background| background + 1);
            facts.insert(after, CapabilityFact::Noninteractive);
        }
        facts
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum CapabilityEscalation {
    NetworkNoneToDomains(Vec<String>),
    NetworkDomainsAdded(Vec<String>),
    NetworkDomainsToInternet,
    NetworkNoneToInternet,
    BackgroundAdded,
    NoninteractiveAdded,
    MidiAdded,
    RecordingAdded,
    InspectDesktopAdded,
    ControlDesktopAdded,
    TrayAdded,
    HidDeviceAdded(HidDeviceCapability),
    MutatorAttentionAdded,
    KeyringAdded,
    AppIpcAdded(String),
    HostAccessAdded,
}

fn is_valid_domain_label(label: &str) -> bool {
    (1..=63).contains(&label.len())
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn is_ipv4_numeric_label(label: &str) -> bool {
    label.bytes().all(|byte| byte.is_ascii_digit())
        || label.strip_prefix("0x").is_some_and(|rest| {
            !rest.is_empty()
                && rest
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
}

/// Accept lowercase ASCII DNS hostnames (1..=253 bytes, >=2 dot-separated 1..=63 [a-z0-9-] labels,
/// no leading/trailing '-'); rejects IPs, wildcards, schemes, ports, and paths.
#[must_use]
pub fn valid_capability_network_domain(domain: &str) -> bool {
    if domain.is_empty() || domain.len() > MAX_CAPABILITY_NETWORK_DOMAIN_BYTES || !domain.is_ascii()
    {
        return false;
    }
    let mut labels = domain.split('.');
    let Some(first) = labels.next() else {
        return false;
    };
    let Some(second) = labels.next() else {
        return false;
    };
    if !is_valid_domain_label(first) || !is_valid_domain_label(second) {
        return false;
    }
    let mut last = second;
    let mut all_ipv4_numeric = is_ipv4_numeric_label(first) && is_ipv4_numeric_label(second);
    for label in labels {
        if !is_valid_domain_label(label) {
            return false;
        }
        last = label;
        all_ipv4_numeric &= is_ipv4_numeric_label(label);
    }
    !last.bytes().all(|byte| byte.is_ascii_digit()) && !all_ipv4_numeric
}

#[must_use]
pub fn valid_capability_app_ipc(channel: &str) -> bool {
    !channel.is_empty()
        && channel.len() <= MAX_CAPABILITY_APP_IPC_BYTES
        && channel.split('-').all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

pub fn validate_app_capabilities(capabilities: &AppCapabilities) -> Result<(), String> {
    if let NetworkCapability::Domains { domains } = &capabilities.network {
        if domains.is_empty() || domains.len() > MAX_CAPABILITY_NETWORK_DOMAINS {
            return Err(format!(
                "Network domains must list between 1 and {MAX_CAPABILITY_NETWORK_DOMAINS} hostnames."
            ));
        }
        let mut seen = BTreeSet::new();
        for domain in domains {
            if !valid_capability_network_domain(domain) {
                return Err(format!(
                    "Network domain {:?} is not a valid lowercase ASCII DNS hostname.",
                    crate::bounded_text(domain, 128)
                ));
            }
            if !seen.insert(domain.as_str()) {
                return Err(format!(
                    "Network domain {:?} is repeated.",
                    crate::bounded_text(domain, 128)
                ));
            }
        }
    }
    if capabilities.hid.len() > MAX_CAPABILITY_HID_DEVICES {
        return Err(format!(
            "An app may declare at most {MAX_CAPABILITY_HID_DEVICES} HID devices."
        ));
    }
    let mut seen_hid = BTreeSet::new();
    for device in &capabilities.hid {
        if device.vendor == 0 || device.product == 0 {
            return Err("HID device vendor and product must be in 1..=0xFFFF.".into());
        }
        if !seen_hid.insert(*device) {
            return Err(format!(
                "HID device {:04x}:{:04x} is repeated.",
                device.vendor, device.product
            ));
        }
    }
    if capabilities.app_ipc.len() > MAX_CAPABILITY_APP_IPC {
        return Err(format!(
            "An app may declare at most {MAX_CAPABILITY_APP_IPC} app IPC entries."
        ));
    }
    let mut seen_ipc = BTreeSet::new();
    for channel in &capabilities.app_ipc {
        if !valid_capability_app_ipc(channel) {
            return Err(format!(
                "App IPC entry {:?} is not a valid lowercase ASCII identifier.",
                crate::bounded_text(channel, 64)
            ));
        }
        if !seen_ipc.insert(channel.as_str()) {
            return Err(format!(
                "App IPC entry {:?} is repeated.",
                crate::bounded_text(channel, 64)
            ));
        }
    }
    Ok(())
}

#[must_use]
pub fn classify_risk(capabilities: &AppCapabilities) -> RiskLevel {
    if capabilities.host_access {
        RiskLevel::UnconfinedHost
    } else if !matches!(capabilities.network, NetworkCapability::None) {
        RiskLevel::NetworkAccess
    } else if capabilities.midi
        || capabilities.recording
        || capabilities.inspect_desktop
        || capabilities.control_desktop
        || capabilities.tray
        || !capabilities.hid.is_empty()
        || capabilities.mutator_attention
        || capabilities.keyring
        || !capabilities.app_ipc.is_empty()
    {
        RiskLevel::LocalAccess
    } else {
        RiskLevel::IsolatedOffline
    }
}

#[must_use]
pub fn capability_facts(background: bool, capabilities: &AppCapabilities) -> Vec<CapabilityFact> {
    let mut facts = Vec::new();
    if capabilities.host_access {
        facts.push(CapabilityFact::HostAccess);
    }
    match &capabilities.network {
        NetworkCapability::None => facts.push(CapabilityFact::NetworkNone),
        NetworkCapability::Domains { domains } => {
            let mut sorted = domains.clone();
            sorted.sort();
            facts.push(CapabilityFact::NetworkDomains(sorted));
        }
        NetworkCapability::Internet => facts.push(CapabilityFact::NetworkInternet),
    }
    if background {
        facts.push(CapabilityFact::Background);
    }
    if capabilities.midi {
        facts.push(CapabilityFact::Midi);
    }
    if capabilities.inspect_desktop {
        facts.push(CapabilityFact::InspectDesktop);
    }
    if capabilities.control_desktop {
        facts.push(CapabilityFact::ControlDesktop);
    }
    if capabilities.tray {
        facts.push(CapabilityFact::Tray);
    }
    if capabilities.recording {
        facts.push(CapabilityFact::Recording);
    }
    if !capabilities.hid.is_empty() {
        let mut sorted = capabilities.hid.clone();
        sorted.sort();
        for device in sorted {
            facts.push(CapabilityFact::Hid {
                vendor: device.vendor,
                product: device.product,
            });
        }
    }
    if capabilities.mutator_attention {
        facts.push(CapabilityFact::MutatorAttention);
    }
    if capabilities.keyring {
        facts.push(CapabilityFact::Keyring);
    }
    if !capabilities.app_ipc.is_empty() {
        let mut sorted = capabilities.app_ipc.clone();
        sorted.sort();
        for channel in sorted {
            facts.push(CapabilityFact::AppIpc(channel));
        }
    }
    facts
}

/// Compute capability increases from approved to candidate; reductions and unchanged declarations
/// produce no escalation.
#[must_use]
pub fn diff_app_capabilities(
    approved: &ApprovedAppCapabilities,
    candidate: &ApprovedAppCapabilities,
) -> Vec<CapabilityEscalation> {
    let mut escalations = Vec::new();

    match (
        &approved.capabilities.network,
        &candidate.capabilities.network,
    ) {
        (NetworkCapability::None, NetworkCapability::Domains { domains }) => {
            let mut sorted = domains.clone();
            sorted.sort();
            escalations.push(CapabilityEscalation::NetworkNoneToDomains(sorted));
        }
        (NetworkCapability::None, NetworkCapability::Internet) => {
            escalations.push(CapabilityEscalation::NetworkNoneToInternet);
        }
        (
            NetworkCapability::Domains { domains: old },
            NetworkCapability::Domains { domains: new },
        ) => {
            let old_set: BTreeSet<&str> = old.iter().map(String::as_str).collect();
            let added: Vec<String> = new
                .iter()
                .filter(|domain| !old_set.contains(domain.as_str()))
                .cloned()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect();
            if !added.is_empty() {
                escalations.push(CapabilityEscalation::NetworkDomainsAdded(added));
            }
        }
        (NetworkCapability::Domains { .. }, NetworkCapability::Internet) => {
            escalations.push(CapabilityEscalation::NetworkDomainsToInternet);
        }
        _ => {}
    }

    if !approved.background && candidate.background {
        escalations.push(CapabilityEscalation::BackgroundAdded);
    }
    if !approved.noninteractive && candidate.noninteractive {
        escalations.push(CapabilityEscalation::NoninteractiveAdded);
    }
    if !approved.capabilities.midi && candidate.capabilities.midi {
        escalations.push(CapabilityEscalation::MidiAdded);
    }
    if !approved.capabilities.inspect_desktop && candidate.capabilities.inspect_desktop {
        escalations.push(CapabilityEscalation::InspectDesktopAdded);
    }
    if !approved.capabilities.control_desktop && candidate.capabilities.control_desktop {
        escalations.push(CapabilityEscalation::ControlDesktopAdded);
    }
    if !approved.capabilities.tray && candidate.capabilities.tray {
        escalations.push(CapabilityEscalation::TrayAdded);
    }
    if !approved.capabilities.recording && candidate.capabilities.recording {
        escalations.push(CapabilityEscalation::RecordingAdded);
    }

    let approved_hid: BTreeSet<HidDeviceCapability> =
        approved.capabilities.hid.iter().copied().collect();
    let candidate_hid: BTreeSet<HidDeviceCapability> =
        candidate.capabilities.hid.iter().copied().collect();
    for device in candidate_hid.difference(&approved_hid) {
        escalations.push(CapabilityEscalation::HidDeviceAdded(*device));
    }

    if !approved.capabilities.mutator_attention && candidate.capabilities.mutator_attention {
        escalations.push(CapabilityEscalation::MutatorAttentionAdded);
    }
    if !approved.capabilities.keyring && candidate.capabilities.keyring {
        escalations.push(CapabilityEscalation::KeyringAdded);
    }

    let approved_ipc: BTreeSet<&str> = approved
        .capabilities
        .app_ipc
        .iter()
        .map(String::as_str)
        .collect();
    let candidate_ipc: BTreeSet<&str> = candidate
        .capabilities
        .app_ipc
        .iter()
        .map(String::as_str)
        .collect();
    for channel in candidate_ipc.difference(&approved_ipc) {
        escalations.push(CapabilityEscalation::AppIpcAdded((*channel).to_owned()));
    }

    if !approved.capabilities.host_access && candidate.capabilities.host_access {
        escalations.push(CapabilityEscalation::HostAccessAdded);
    }

    escalations
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn four_level_risk_classifier_is_ordered_and_deterministic() {
        assert!(RiskLevel::IsolatedOffline < RiskLevel::LocalAccess);
        assert!(RiskLevel::LocalAccess < RiskLevel::NetworkAccess);
        assert!(RiskLevel::NetworkAccess < RiskLevel::UnconfinedHost);

        let minimal = AppCapabilities::default();
        assert_eq!(classify_risk(&minimal), RiskLevel::IsolatedOffline);
        assert_eq!(
            capability_facts(true, &minimal),
            vec![CapabilityFact::NetworkNone, CapabilityFact::Background]
        );

        for local in [
            AppCapabilities {
                midi: true,
                ..Default::default()
            },
            AppCapabilities {
                recording: true,
                ..Default::default()
            },
            AppCapabilities {
                hid: vec![HidDeviceCapability {
                    vendor: 1,
                    product: 2,
                }],
                ..Default::default()
            },
            AppCapabilities {
                mutator_attention: true,
                ..Default::default()
            },
            AppCapabilities {
                keyring: true,
                ..Default::default()
            },
            AppCapabilities {
                app_ipc: vec!["notes".into()],
                ..Default::default()
            },
        ] {
            assert_eq!(classify_risk(&local), RiskLevel::LocalAccess, "{local:?}");
        }

        for network in [
            NetworkCapability::Domains {
                domains: vec!["api.example.org".into()],
            },
            NetworkCapability::Internet,
        ] {
            let caps = AppCapabilities {
                network,
                midi: true,
                keyring: true,
                ..Default::default()
            };
            assert_eq!(classify_risk(&caps), RiskLevel::NetworkAccess);
        }

        let unconfined = AppCapabilities {
            network: NetworkCapability::Internet,
            midi: true,
            host_access: true,
            ..Default::default()
        };
        assert_eq!(classify_risk(&unconfined), RiskLevel::UnconfinedHost);
        let facts = capability_facts(true, &unconfined);
        assert_eq!(
            facts,
            vec![
                CapabilityFact::HostAccess,
                CapabilityFact::NetworkInternet,
                CapabilityFact::Background,
                CapabilityFact::Midi,
            ]
        );
        let encoded = serde_json::to_string(&facts).unwrap();
        let decoded: Vec<CapabilityFact> = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, facts);
    }

    #[test]
    fn desktop_permissions_are_independent_escalations() {
        let mut app = ApprovedAppCapabilities::default();
        let plain = app.clone();
        app.capabilities.inspect_desktop = true;
        assert_eq!(
            diff_app_capabilities(&plain, &app),
            [CapabilityEscalation::InspectDesktopAdded]
        );
        assert_eq!(classify_risk(&app.capabilities), RiskLevel::LocalAccess);
        let reader = app.clone();
        app.capabilities.inspect_desktop = false;
        app.capabilities.control_desktop = true;
        assert_eq!(
            diff_app_capabilities(&reader, &app),
            [CapabilityEscalation::ControlDesktopAdded]
        );
        assert_eq!(
            app.facts(),
            [CapabilityFact::NetworkNone, CapabilityFact::ControlDesktop]
        );
        assert!(!app.capabilities.is_default());
        assert!(diff_app_capabilities(&app, &plain).is_empty());
        app.capabilities.control_desktop = false;
        app.capabilities.tray = true;
        assert_eq!(
            diff_app_capabilities(&plain, &app),
            [CapabilityEscalation::TrayAdded]
        );
        assert_eq!(
            app.facts(),
            [CapabilityFact::NetworkNone, CapabilityFact::Tray]
        );
        assert_eq!(classify_risk(&app.capabilities), RiskLevel::LocalAccess);
    }

    #[test]
    fn recording_is_asked_for_named_and_recorded_only_when_declared() {
        let playing = ApprovedAppCapabilities::default();
        let recording = ApprovedAppCapabilities {
            capabilities: AppCapabilities {
                recording: true,
                ..AppCapabilities::default()
            },
            ..ApprovedAppCapabilities::default()
        };
        assert_eq!(
            diff_app_capabilities(&playing, &recording),
            vec![CapabilityEscalation::RecordingAdded]
        );
        assert!(diff_app_capabilities(&recording, &playing).is_empty());
        assert_eq!(
            recording.facts(),
            vec![CapabilityFact::NetworkNone, CapabilityFact::Recording]
        );
        // Playing sound is no capability, so an app that only plays reads as
        // it always did, and one that records says so.
        assert_eq!(
            serde_json::to_string(&AppCapabilities::default()).unwrap(),
            r#"{"network":{"mode":"none"},"midi":false,"mutator_attention":false,"keyring":false,"host_access":false}"#
        );
        assert!(serde_json::to_string(&recording.capabilities)
            .unwrap()
            .contains(r#""recording":true"#));
    }

    #[test]
    fn an_app_that_stops_opening_a_window_asks_for_more_and_says_so() {
        let windowed = ApprovedAppCapabilities::default();
        let windowless = ApprovedAppCapabilities {
            noninteractive: true,
            ..ApprovedAppCapabilities::default()
        };
        assert_eq!(
            diff_app_capabilities(&windowed, &windowless),
            vec![CapabilityEscalation::NoninteractiveAdded]
        );
        assert!(
            diff_app_capabilities(&windowless, &windowed).is_empty(),
            "opening a window again asks for nothing more"
        );
        assert!(diff_app_capabilities(&windowless, &windowless).is_empty());

        assert_eq!(
            windowless.facts(),
            vec![CapabilityFact::NetworkNone, CapabilityFact::Noninteractive]
        );
        let background = ApprovedAppCapabilities {
            background: true,
            noninteractive: true,
            ..ApprovedAppCapabilities::default()
        };
        assert_eq!(
            background.facts(),
            vec![
                CapabilityFact::NetworkNone,
                CapabilityFact::Background,
                CapabilityFact::Noninteractive
            ]
        );
        assert_eq!(windowed.facts(), vec![CapabilityFact::NetworkNone]);
    }

    #[test]
    fn a_record_names_noninteractive_only_when_the_app_has_no_window() {
        let windowed = ApprovedAppCapabilities::default();
        assert_eq!(
            serde_json::to_string(&windowed).unwrap(),
            r#"{"background":false}"#
        );
        let windowless = ApprovedAppCapabilities {
            noninteractive: true,
            ..ApprovedAppCapabilities::default()
        };
        let written = serde_json::to_string(&windowless).unwrap();
        assert_eq!(written, r#"{"background":false,"noninteractive":true}"#);
        assert_eq!(
            serde_json::from_str::<ApprovedAppCapabilities>(&written).unwrap(),
            windowless
        );
        assert_eq!(
            serde_json::from_str::<ApprovedAppCapabilities>(r#"{"background":false}"#).unwrap(),
            windowed,
            "a record written before apps said so reads as an app with a window"
        );
    }
}

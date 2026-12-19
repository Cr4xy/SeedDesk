//! Closed `[capabilities]` manifest reading, 4-level risk classification,
//! structured capability facts, and capability-escalation diffing.
//!
//! Everything here operates on static committed manifest data through
//! [`crate::assets::Source`] without compiling or executing any repository
//! code. The capability types, the risk levels, the facts and the comparison
//! of one app with what was approved for it are `seeddesk-asset-approvals`',
//! re-exported here, because the broker reads the approvals record through
//! that crate alone. The wire shape of [`AppCapabilities`], [`NetworkCapability`] and
//! [`HidDeviceCapability`] matches `seeddesk-core`'s schema-12 repository app
//! catalog byte for byte.

use crate::assets::{self, AssetKind, PackageProblem, Source, SourceError};
pub use seeddesk_asset_approvals::capabilities::{
    capability_facts, classify_risk, diff_app_capabilities, valid_capability_app_ipc,
    valid_capability_network_domain, validate_app_capabilities, AppCapabilities,
    ApprovedAppCapabilities, CapabilityEscalation, CapabilityFact, HidDeviceCapability,
    NetworkCapability, RiskLevel, ThemePermission, ThemePermissions, MAX_CAPABILITY_APP_IPC,
    MAX_CAPABILITY_APP_IPC_BYTES, MAX_CAPABILITY_HID_DEVICES, MAX_CAPABILITY_NETWORK_DOMAINS,
    MAX_CAPABILITY_NETWORK_DOMAIN_BYTES,
};
use seeddesk_asset_approvals::theme_modules::is_module_digest;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

pub const MAX_APP_MANIFEST_BYTES: usize = assets::MAX_MANIFEST_BYTES;
pub const MAX_APP_ID_BYTES: usize = 48;
pub const MAX_APP_TITLE_BYTES: usize = 120;

const RESERVED_APP_IDS: [&str; 2] = ["desktop", "mutator"];
const CAPABILITY_KEYS: [&str; 11] = [
    "network",
    "midi",
    "recording",
    "inspect_desktop",
    "control_desktop",
    "tray",
    "hid",
    "mutator_attention",
    "keyring",
    "app_ipc",
    "host_access",
];

/// Summary extracted from one `seeddesk-app.toml` without compiling or running
/// the app or decoding its icon.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppManifestSummary {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub background: bool,
    #[serde(default)]
    pub open_path: bool,
    /// Whether the app opens no window and has no entry in Start.
    #[serde(default, skip_serializing_if = "is_false")]
    pub noninteractive: bool,
    #[serde(default, skip_serializing_if = "AppCapabilities::is_default")]
    pub capabilities: AppCapabilities,
}

fn is_false(value: &bool) -> bool {
    !*value
}

impl AppManifestSummary {
    #[must_use]
    pub fn risk_profile(&self) -> AppRiskProfile {
        AppRiskProfile::from_manifest(self)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepositoryCapabilitySummary {
    pub apps: BTreeMap<String, AppManifestSummary>,
    pub themes: Vec<String>,
    /// Nonempty requests from each package's asset manifest.
    pub theme_permissions: BTreeMap<String, ThemePermissions>,
    /// The SHA-256 of the WebAssembly module each theme bringing one brings.
    pub theme_modules: BTreeMap<String, String>,
    /// Bundles with a WGSL material or a WebAssembly module. Only a
    /// manifest entry in `theme_permissions` requests a permission.
    pub theme_effects: BTreeSet<String>,
    pub problems: Vec<PackageProblem>,
}

impl RepositoryCapabilitySummary {
    #[must_use]
    pub fn risk_profile(&self) -> RepositoryRiskProfile {
        RepositoryRiskProfile::from_summary(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppRiskProfile {
    pub id: String,
    pub title: String,
    pub risk_level: RiskLevel,
    #[serde(default)]
    pub background: bool,
    /// Whether the app opens no window and has no entry in Start.
    #[serde(default, skip_serializing_if = "is_false")]
    pub noninteractive: bool,
    #[serde(default, skip_serializing_if = "AppCapabilities::is_default")]
    pub capabilities: AppCapabilities,
    pub facts: Vec<CapabilityFact>,
}

impl AppRiskProfile {
    #[must_use]
    pub fn from_manifest(manifest: &AppManifestSummary) -> Self {
        let approved = ApprovedAppCapabilities::from(manifest);
        Self {
            id: manifest.id.clone(),
            title: manifest.title.clone(),
            risk_level: classify_risk(&manifest.capabilities),
            background: manifest.background,
            noninteractive: manifest.noninteractive,
            capabilities: manifest.capabilities.clone(),
            facts: approved.facts(),
        }
    }

    #[must_use]
    pub fn to_approved(&self) -> ApprovedAppCapabilities {
        ApprovedAppCapabilities {
            background: self.background,
            noninteractive: self.noninteractive,
            capabilities: self.capabilities.clone(),
        }
    }
}

mod package_problems_serde {
    use super::{PackageProblem, PathBuf};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct WirePackageProblem {
        directory: PathBuf,
        message: String,
    }

    pub fn serialize<S>(problems: &[PackageProblem], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let wire: Vec<WirePackageProblem> = problems
            .iter()
            .map(|problem| WirePackageProblem {
                directory: problem.directory.clone(),
                message: problem.message.clone(),
            })
            .collect();
        wire.serialize(serializer)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<PackageProblem>, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = Vec::<WirePackageProblem>::deserialize(deserializer)?;
        Ok(wire
            .into_iter()
            .map(|problem| PackageProblem {
                directory: problem.directory,
                message: problem.message,
            })
            .collect())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryRiskProfile {
    pub highest_risk: RiskLevel,
    #[serde(default)]
    pub apps: BTreeMap<String, AppRiskProfile>,
    #[serde(default)]
    pub themes: Vec<String>,
    /// Requests from the reviewed tree. An old profile asks for nothing.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub theme_permissions: BTreeMap<String, ThemePermissions>,
    /// The reviewed SHA-256 of each theme's WebAssembly module.
    /// Runtime approval is separate from matching the module digest.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub theme_modules: BTreeMap<String, String>,
    /// Bundles with a material or a module, retained for legacy sight records.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub theme_effects: BTreeSet<String>,
    #[serde(default, with = "package_problems_serde")]
    pub problems: Vec<PackageProblem>,
}

impl RepositoryRiskProfile {
    #[must_use]
    pub fn from_summary(summary: &RepositoryCapabilitySummary) -> Self {
        let mut apps = BTreeMap::new();
        let mut highest_risk = RiskLevel::IsolatedOffline;
        for (id, manifest) in &summary.apps {
            let profile = AppRiskProfile::from_manifest(manifest);
            if profile.risk_level > highest_risk {
                highest_risk = profile.risk_level;
            }
            apps.insert(id.clone(), profile);
        }
        Self {
            highest_risk,
            apps,
            themes: summary.themes.clone(),
            theme_permissions: summary.theme_permissions.clone(),
            theme_modules: summary.theme_modules.clone(),
            theme_effects: summary.theme_effects.clone(),
            problems: summary.problems.clone(),
        }
    }

    #[must_use]
    pub fn approved_apps(&self) -> BTreeMap<String, ApprovedAppCapabilities> {
        self.apps
            .iter()
            .map(|(id, app)| (id.clone(), app.to_approved()))
            .collect()
    }

    #[must_use]
    pub fn unapproved_theme_modules(&self, approved: &BTreeMap<String, String>) -> Vec<String> {
        self.theme_modules
            .iter()
            .filter(|(theme, module)| approved.get(*theme) != Some(module))
            .map(|(theme, _)| theme.clone())
            .collect()
    }

    #[must_use]
    pub fn approved_themes(&self) -> BTreeSet<String> {
        self.themes.iter().cloned().collect()
    }
}

impl From<&AppRiskProfile> for ApprovedAppCapabilities {
    fn from(profile: &AppRiskProfile) -> Self {
        profile.to_approved()
    }
}

impl From<&AppManifestSummary> for ApprovedAppCapabilities {
    fn from(manifest: &AppManifestSummary) -> Self {
        Self {
            background: manifest.background,
            noninteractive: manifest.noninteractive,
            capabilities: manifest.capabilities.clone(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryCapabilityDiff {
    pub added_apps: Vec<String>,
    pub removed_apps: Vec<String>,
    pub added_themes: Vec<String>,
    pub removed_themes: Vec<String>,
    /// The themes bringing a program, a WebAssembly module, the approval does
    /// not name: a new one, or one that changed. An approval lets none of
    /// them run, and keeps everything else it allows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed_programs: Vec<String>,
    /// Whether the candidate brings programs and nothing can say which of
    /// them were approved, so none is named as changed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub programs_uncompared: bool,
    pub escalations: BTreeMap<String, Vec<CapabilityEscalation>>,
}

impl RepositoryCapabilityDiff {
    #[must_use]
    pub fn has_escalations(&self) -> bool {
        !self.escalations.is_empty()
    }

    /// Whether the candidate adds packages or widens an existing app's capabilities. Theme Wasm
    /// programs are excluded so existing approvals stay valid while only the unapproved program
    /// waits.
    #[must_use]
    pub fn requires_approval(&self) -> bool {
        !self.added_apps.is_empty() || !self.added_themes.is_empty() || self.has_escalations()
    }
}

#[must_use]
pub fn valid_app_id(id: &str) -> bool {
    !id.is_empty()
        && !RESERVED_APP_IDS.contains(&id)
        && id.len() <= MAX_APP_ID_BYTES
        && id.split('-').all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

/// Restrict inline untrusted text to visible ASCII so it cannot add words or close localized
/// quotation marks.
#[must_use]
pub fn fits_in_a_sentence(text: &str) -> bool {
    text.bytes().all(|byte| byte.is_ascii_graphic())
}

/// Whether `title` only differs from `id` by capitalization and spaces for hyphens (e.g. "Notes
/// Sync" for `notes-sync`), so showing both adds nothing. Never use this to admit a title into a
/// sentence, where apps are named by identifier alone.
#[must_use]
pub fn title_is_identifier(title: &str, id: &str) -> bool {
    title.replace(' ', "-").eq_ignore_ascii_case(id)
}

fn validate_title(title: &str) -> Result<(), String> {
    if title.is_empty()
        || title.trim() != title
        || title.len() > MAX_APP_TITLE_BYTES
        || title
            .chars()
            .any(|character| character.is_control() || character == '\u{7f}')
    {
        return Err(
            "The app manifest title is empty, oversized, or not one printable line.".into(),
        );
    }
    // A character that draws nothing or turns the text around would let one
    // app's name in Start pass for another's.
    if title.chars().any(crate::invisible_text::is_invisible) {
        return Err(
            "An app manifest title holds an invisible character or one that changes the direction of the text."
                .into(),
        );
    }
    Ok(())
}

/// Every localized title the manifest declares, for the app and for each of
/// its places, with the place titles themselves: each is shown in Start like
/// the app's own. Their other rules are the catalogue's; only text is read.
fn other_titles(table: &toml::Table) -> Vec<&str> {
    fn localized(value: Option<&toml::Value>) -> impl Iterator<Item = &str> {
        value
            .and_then(toml::Value::as_table)
            .into_iter()
            .flat_map(|locales| locales.values())
            .filter_map(|locale| locale.as_table()?.get("title")?.as_str())
    }
    let mut titles: Vec<&str> = localized(table.get("locales")).collect();
    for place in table
        .get("places")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(toml::Value::as_table)
    {
        titles.extend(place.get("title").and_then(toml::Value::as_str));
        titles.extend(localized(place.get("locales")));
    }
    titles
}

fn optional_bool(table: &toml::Table, key: &str, scope: &str) -> Result<bool, String> {
    match table.get(key) {
        None => Ok(false),
        Some(toml::Value::Boolean(value)) => Ok(*value),
        Some(_) => Err(format!("Field '{scope}{key}' must be true or false.")),
    }
}

fn parse_u16_nonzero(value: Option<&toml::Value>, field: &str) -> Result<u16, String> {
    let Some(toml::Value::Integer(number)) = value else {
        return Err(format!("Field '{field}' must be an integer in 1..=0xFFFF."));
    };
    if !(1..=0xFFFF).contains(number) {
        return Err(format!("Field '{field}' must be between 1 and 0xFFFF."));
    }
    Ok(*number as u16)
}

fn parse_capabilities_table(table: &toml::Table) -> Result<AppCapabilities, String> {
    for key in table.keys() {
        if !CAPABILITY_KEYS.contains(&key.as_str()) {
            return Err(format!(
                "Manifest [capabilities] contains unknown field {:?}.",
                crate::bounded_text(key, 64)
            ));
        }
    }

    let network = match table.get("network") {
        None => NetworkCapability::None,
        Some(toml::Value::String(mode)) => match mode.as_str() {
            "none" => NetworkCapability::None,
            "internet" => NetworkCapability::Internet,
            _ => {
                return Err(
                    "Field 'capabilities.network' must be \"none\", \"internet\", or a table with 'domains'."
                        .into(),
                );
            }
        },
        Some(toml::Value::Table(net_table)) => {
            if net_table.len() != 1 || !net_table.contains_key("domains") {
                return Err("Field 'capabilities.network' table admits only 'domains'.".into());
            }
            let Some(toml::Value::Array(raw_domains)) = net_table.get("domains") else {
                return Err(
                    "Field 'capabilities.network.domains' must be an array of hostnames.".into(),
                );
            };
            if raw_domains.is_empty() || raw_domains.len() > MAX_CAPABILITY_NETWORK_DOMAINS {
                return Err(format!(
                    "Field 'capabilities.network.domains' must contain 1 to {MAX_CAPABILITY_NETWORK_DOMAINS} hostnames."
                ));
            }
            let mut seen = BTreeSet::new();
            for (index, entry) in raw_domains.iter().enumerate() {
                let Some(domain) = entry.as_str() else {
                    return Err(format!(
                        "Field 'capabilities.network.domains[{index}]' must be a string."
                    ));
                };
                if !valid_capability_network_domain(domain) {
                    return Err(format!(
                        "Field 'capabilities.network.domains[{index}]' must be a valid lowercase ASCII DNS hostname."
                    ));
                }
                if !seen.insert(domain.to_owned()) {
                    return Err(format!(
                        "Manifest repeats capabilities.network domain {:?}.",
                        crate::bounded_text(domain, 128)
                    ));
                }
            }
            NetworkCapability::Domains {
                domains: seen.into_iter().collect(),
            }
        }
        Some(_) => {
            return Err(
                "Field 'capabilities.network' must be \"none\", \"internet\", or a table with 'domains'."
                    .into(),
            );
        }
    };

    let midi = optional_bool(table, "midi", "capabilities.")?;
    let recording = optional_bool(table, "recording", "capabilities.")?;
    let mutator_attention = optional_bool(table, "mutator_attention", "capabilities.")?;
    let keyring = optional_bool(table, "keyring", "capabilities.")?;
    let host_access = optional_bool(table, "host_access", "capabilities.")?;

    let hid = match table.get("hid") {
        None => Vec::new(),
        Some(toml::Value::Array(entries)) => {
            if entries.len() > MAX_CAPABILITY_HID_DEVICES {
                return Err(format!(
                    "Field 'capabilities.hid' may declare at most {MAX_CAPABILITY_HID_DEVICES} devices."
                ));
            }
            let mut seen = BTreeSet::new();
            for (index, entry) in entries.iter().enumerate() {
                let Some(device_table) = entry.as_table() else {
                    return Err(format!(
                        "Field 'capabilities.hid[{index}]' must be a table with 'vendor' and 'product'."
                    ));
                };
                if device_table.len() != 2
                    || !device_table.contains_key("vendor")
                    || !device_table.contains_key("product")
                {
                    return Err(format!(
                        "Field 'capabilities.hid[{index}]' admits only 'vendor' and 'product'."
                    ));
                }
                let vendor = parse_u16_nonzero(
                    device_table.get("vendor"),
                    &format!("capabilities.hid[{index}].vendor"),
                )?;
                let product = parse_u16_nonzero(
                    device_table.get("product"),
                    &format!("capabilities.hid[{index}].product"),
                )?;
                let device = HidDeviceCapability { vendor, product };
                if !seen.insert(device) {
                    return Err(format!(
                        "Manifest repeats capabilities.hid device {:04x}:{:04x}.",
                        vendor, product
                    ));
                }
            }
            seen.into_iter().collect()
        }
        Some(_) => {
            return Err("Field 'capabilities.hid' must be an array of tables.".into());
        }
    };

    let app_ipc = match table.get("app_ipc") {
        None => Vec::new(),
        Some(toml::Value::Array(entries)) => {
            if entries.len() > MAX_CAPABILITY_APP_IPC {
                return Err(format!(
                    "Field 'capabilities.app_ipc' may declare at most {MAX_CAPABILITY_APP_IPC} entries."
                ));
            }
            let mut seen = BTreeSet::new();
            for (index, entry) in entries.iter().enumerate() {
                let Some(channel) = entry.as_str() else {
                    return Err(format!(
                        "Field 'capabilities.app_ipc[{index}]' must be a string."
                    ));
                };
                if !valid_capability_app_ipc(channel) {
                    return Err(format!(
                        "Field 'capabilities.app_ipc[{index}]' must be a valid lowercase ASCII identifier of at most {MAX_CAPABILITY_APP_IPC_BYTES} bytes."
                    ));
                }
                if !seen.insert(channel.to_owned()) {
                    return Err(format!(
                        "Manifest repeats capabilities.app_ipc entry {:?}.",
                        crate::bounded_text(channel, 64)
                    ));
                }
            }
            seen.into_iter().collect()
        }
        Some(_) => {
            return Err("Field 'capabilities.app_ipc' must be an array of strings.".into());
        }
    };

    let capabilities = AppCapabilities {
        network,
        midi,
        recording,
        inspect_desktop: optional_bool(table, "inspect_desktop", "capabilities.")?,
        control_desktop: optional_bool(table, "control_desktop", "capabilities.")?,
        tray: optional_bool(table, "tray", "capabilities.")?,
        hid,
        mutator_attention,
        keyring,
        app_ipc,
        host_access,
    };
    validate_app_capabilities(&capabilities)?;
    Ok(capabilities)
}

/// Parse `seeddesk-app.toml` (<=64 KiB, UTF-8, `schema == 1`) for identity, lifecycle flags, and
/// strictly validated `[capabilities]`. Other top-level fields are tolerated without decoding PNG
/// icons or reading Cargo manifests.
pub fn parse_app_manifest_capabilities(bytes: &[u8]) -> Result<AppManifestSummary, String> {
    if bytes.len() > MAX_APP_MANIFEST_BYTES {
        return Err("The app manifest exceeds 64 KiB.".into());
    }
    let written =
        std::str::from_utf8(bytes).map_err(|_| "The app manifest is not UTF-8.".to_owned())?;
    let table: toml::Table = toml::from_str(written)
        .map_err(|error| assets::manifest_parse_problem("app manifest", written, &error))?;
    match table.get("schema") {
        Some(toml::Value::Integer(1)) => {}
        Some(toml::Value::Integer(other)) => {
            return Err(format!("App manifest format {other} is unsupported."));
        }
        _ => return Err("The app manifest must declare schema = 1.".into()),
    }
    let Some(toml::Value::String(id)) = table.get("id") else {
        return Err("The app manifest must declare a string 'id'.".into());
    };
    if !valid_app_id(id) {
        return Err("The app manifest identifier is not valid.".into());
    }
    let Some(toml::Value::String(title)) = table.get("title") else {
        return Err("The app manifest must declare a string 'title'.".into());
    };
    validate_title(title)?;
    for other in other_titles(&table) {
        validate_title(other)?;
    }
    let background = optional_bool(&table, "background", "")?;
    let open_path = optional_bool(&table, "open_path", "")?;
    // An app that opens no window is shown as such before it is approved;
    // SeedDesk's own Dictation and Text from picture are apps like that.
    let noninteractive = optional_bool(&table, "noninteractive", "")?;
    let capabilities = match table.get("capabilities") {
        None => AppCapabilities::default(),
        Some(toml::Value::Table(cap_table)) => parse_capabilities_table(cap_table)?,
        Some(_) => return Err("Field 'capabilities' must be a table.".into()),
    };
    Ok(AppManifestSummary {
        id: id.clone(),
        title: title.clone(),
        background,
        open_path,
        noninteractive,
        capabilities,
    })
}

/// Theme module read errors fail the whole inspection (unlike app problems) so unreadable modules
/// are never treated as absent.
pub fn inspect_repository_packages(
    source: &impl Source,
) -> Result<RepositoryCapabilitySummary, String> {
    inspect_packages(source, true)
}

/// [`inspect_repository_packages`], naming no theme's module and reading
/// nothing of one when `modules` is false.
fn inspect_packages(
    source: &impl Source,
    modules: bool,
) -> Result<RepositoryCapabilitySummary, String> {
    let discovery = assets::discover_source(source)?;
    let mut apps = BTreeMap::new();
    let mut themes = Vec::new();
    let mut theme_permissions = BTreeMap::new();
    let mut theme_modules = BTreeMap::new();
    let mut theme_effects = BTreeSet::new();
    let mut problems = discovery.problems;

    for package in discovery.packages {
        match package.kind {
            AssetKind::Theme => {
                if modules {
                    let declared = theme_module(source, &package)?;
                    if declared.effects {
                        theme_effects.insert(package.id.clone());
                    }
                    if let Some(module) = declared.module {
                        theme_modules.insert(package.id.clone(), module);
                    }
                }
                if !package.theme_permissions.0.is_empty() {
                    theme_permissions.insert(package.id.clone(), package.theme_permissions);
                }
                themes.push(package.id);
            }
            AssetKind::Application => {
                let manifest_path = package.directory.join(&package.file);
                let bytes = match source.read(&manifest_path, MAX_APP_MANIFEST_BYTES) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        problems.push(PackageProblem {
                            directory: package.directory,
                            message: crate::bounded_text(&error, assets::MAX_PROBLEM_BYTES),
                        });
                        continue;
                    }
                };
                match parse_app_manifest_capabilities(&bytes) {
                    Ok(summary) if summary.id == package.id => {
                        if let Err(message) = own_cargo_workspace(source, &package.directory) {
                            problems.push(PackageProblem {
                                directory: package.directory.clone(),
                                message,
                            });
                        }
                        apps.insert(summary.id.clone(), summary);
                    }
                    Ok(summary) => {
                        problems.push(PackageProblem {
                            directory: package.directory,
                            message: crate::bounded_text(
                                &format!(
                                    "App manifest id {:?} does not match its directory name {:?}.",
                                    summary.id, package.id
                                ),
                                assets::MAX_PROBLEM_BYTES,
                            ),
                        });
                    }
                    Err(error) => {
                        problems.push(PackageProblem {
                            directory: package.directory,
                            message: crate::bounded_text(&error, assets::MAX_PROBLEM_BYTES),
                        });
                    }
                }
            }
        }
    }

    // Cargo looks for a workspace in the folders above a package, so a
    // workspace at the top would take in every app below it.
    for name in TOP_LEVEL_CARGO_FILES {
        let path = Path::new(name);
        match source.kind(path) {
            Ok(None) => {}
            Ok(Some(_)) => problems.push(PackageProblem {
                directory: path.to_owned(),
                message: format!(
                    "Each app is its own Cargo workspace, so the repository has no {name} at its top level."
                ),
            }),
            Err(error) => problems.push(PackageProblem {
                directory: path.to_owned(),
                message: crate::bounded_text(&error, assets::MAX_PROBLEM_BYTES),
            }),
        }
    }

    Ok(RepositoryCapabilitySummary {
        apps,
        themes,
        theme_permissions,
        theme_modules,
        theme_effects,
        problems,
    })
}

/// The most a theme's WebAssembly module from an external repository may
/// hold, `AssetDecodeBudgets::STRICT_UNTRUSTED.max_wasm_bytes`; a larger one
/// is never installed, so it is never offered for approval.
pub const MAX_THEME_MODULE_BYTES: usize = 1024 * 1024;

/// What a theme's bundle declares that draws beyond pictures.
struct DeclaredThemeEffects {
    /// The SHA-256 of the WebAssembly module the commit really holds.
    module: Option<String>,
    /// Whether the bundle declares a WGSL material or a module.
    effects: bool,
}

/// Return the declared Wasm SHA-256 only if a regular file <= `MAX_THEME_MODULE_BYTES` with Wasm
/// magic exists inside the package (else `None` so it is never approved or run; installation and
/// renderer enforce this digest), plus whether any WGSL material or module is declared (gating the
/// screen-access grant). Reads only module/material declarations (full validation belongs to the
/// theme checker); transient read failures return `Err` rather than `None`.
fn theme_module(
    source: &impl Source,
    package: &assets::Package,
) -> Result<DeclaredThemeEffects, String> {
    #[derive(Deserialize)]
    struct ThemeFile {
        #[serde(default)]
        bundle: Option<Bundle>,
    }
    #[derive(Deserialize)]
    struct Bundle {
        #[serde(default)]
        wasm: Option<Module>,
        #[serde(default)]
        materials: Vec<serde::de::IgnoredAny>,
    }
    #[derive(Deserialize)]
    struct Module {
        path: String,
        sha256: String,
    }
    let read = |file: &Path, limit| match source.read_classified(file, limit) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(SourceError::Refused(_)) => Ok(None),
        Err(SourceError::Operational(error)) => Err(crate::bounded_text(
            &format!("“{}” could not be read: {error}", file.display()),
            assets::MAX_PROBLEM_BYTES,
        )),
    };
    let file = package.directory.join(&package.file);
    let Some(bundle) = read(&file, assets::MAX_THEME_BYTES)?
        .and_then(|theme| serde_json::from_slice::<ThemeFile>(&theme).ok())
        .and_then(|theme| theme.bundle)
    else {
        return Ok(DeclaredThemeEffects {
            module: None,
            effects: false,
        });
    };
    let effects = !bundle.materials.is_empty() || bundle.wasm.is_some();
    let none = Ok(DeclaredThemeEffects {
        module: None,
        effects,
    });
    let Some(module) = bundle.wasm else {
        return none;
    };
    if !is_module_digest(&module.sha256) || !assets::valid_file(&module.path) {
        return none;
    }
    let bytes = read(
        &package.directory.join(&module.path),
        MAX_THEME_MODULE_BYTES,
    )?;
    Ok(DeclaredThemeEffects {
        module: bytes
            .is_some_and(|bytes| bytes.starts_with(b"\0asm\x01\0\0\0"))
            .then_some(module.sha256),
        effects,
    })
}

const TOP_LEVEL_CARGO_FILES: [&str; 2] = ["Cargo.toml", "Cargo.lock"];
/// Maximum size read from one app's `Cargo.toml`, as the catalogue reads it.
const MAX_APP_CARGO_MANIFEST_BYTES: usize = 64 * 1024;

/// Verify the app's `Cargo.toml` declares top-level `[workspace]` and no `package.workspace` so
/// nothing outside its folder affects its build. A missing `Cargo.toml` is left for the build to
/// refuse.
fn own_cargo_workspace(source: &impl Source, directory: &Path) -> Result<(), String> {
    const REFUSED: &str =
        "The app must be its own Cargo workspace: its Cargo.toml declares [workspace] and sets no package.workspace.";
    let path = directory.join("Cargo.toml");
    match source.kind(&path) {
        Ok(None) => return Ok(()),
        Ok(Some(_)) => {}
        Err(error) => return Err(crate::bounded_text(&error, assets::MAX_PROBLEM_BYTES)),
    }
    let bytes = source
        .read(&path, MAX_APP_CARGO_MANIFEST_BYTES)
        .map_err(|error| crate::bounded_text(&error, assets::MAX_PROBLEM_BYTES))?;
    let table = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|written| toml::from_str::<toml::Table>(written).ok())
        .ok_or_else(|| "The app's Cargo.toml is not a valid TOML file.".to_owned())?;
    let workspace = matches!(table.get("workspace"), Some(toml::Value::Table(_)));
    let names_another = table
        .get("package")
        .and_then(toml::Value::as_table)
        .is_some_and(|package| package.contains_key("workspace"));
    if workspace && !names_another {
        Ok(())
    } else {
        Err(REFUSED.to_owned())
    }
}

pub fn inspect_repository_risk(source: &impl Source) -> Result<RepositoryRiskProfile, String> {
    inspect_repository_packages(source).map(|summary| summary.risk_profile())
}

/// [`inspect_repository_risk`] for a comparison that decides nothing about
/// theme programs, as the capabilities ratchet's: it names none, and reads
/// none of their files.
pub fn inspect_repository_risk_without_modules(
    source: &impl Source,
) -> Result<RepositoryRiskProfile, String> {
    inspect_packages(source, false).map(|summary| summary.risk_profile())
}

/// Compare previously approved app capabilities, themes and themes' modules
/// against a candidate [`RepositoryRiskProfile`]. Without `approved_modules`,
/// as while they cannot be read, modules are not compared.
#[must_use]
pub fn diff_repository_capabilities(
    approved_apps: &BTreeMap<String, ApprovedAppCapabilities>,
    approved_themes: &BTreeSet<String>,
    approved_modules: Option<&BTreeMap<String, String>>,
    candidate: &RepositoryRiskProfile,
) -> RepositoryCapabilityDiff {
    let mut added_apps = Vec::new();
    let mut removed_apps = Vec::new();
    let mut escalations = BTreeMap::new();

    for (id, app) in &candidate.apps {
        match approved_apps.get(id) {
            None => added_apps.push(id.clone()),
            Some(approved) => {
                let app_escalations = diff_app_capabilities(approved, &app.to_approved());
                if !app_escalations.is_empty() {
                    escalations.insert(id.clone(), app_escalations);
                }
            }
        }
    }
    for id in approved_apps.keys() {
        if !candidate.apps.contains_key(id) {
            removed_apps.push(id.clone());
        }
    }

    let candidate_themes: BTreeSet<&str> = candidate.themes.iter().map(String::as_str).collect();
    let approved_theme_refs: BTreeSet<&str> = approved_themes.iter().map(String::as_str).collect();
    let added_themes = candidate_themes
        .difference(&approved_theme_refs)
        .map(|id| (*id).to_owned())
        .collect();
    let removed_themes = approved_theme_refs
        .difference(&candidate_themes)
        .map(|id| (*id).to_owned())
        .collect();

    RepositoryCapabilityDiff {
        added_apps,
        removed_apps,
        added_themes,
        removed_themes,
        changed_programs: approved_modules
            .map(|approved| candidate.unapproved_theme_modules(approved))
            .unwrap_or_default(),
        programs_uncompared: approved_modules.is_none() && !candidate.theme_modules.is_empty(),
        escalations,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::EntryKind;
    use std::path::Path;

    fn minimal_manifest(id: &str, title: &str, extra: &str) -> String {
        format!(
            "schema = 1\n\
             id = \"{id}\"\n\
             title = \"{title}\"\n\
             description = \"Sample app\"\n\
             keywords = [\"sample\"]\n\
             binary = \"{id}\"\n\
             width = 640\n\
             height = 480\n\
             icon = \"icon.png\"\n\
             {extra}"
        )
    }

    #[test]
    fn parse_app_manifest_defaults_and_tolerates_other_top_level_fields() {
        let toml = minimal_manifest(
            "focus-timer",
            "Focus Timer",
            "open_path = true\n\
             command_argv = false\n\
             [opens]\n\
             types = [\"text/plain\"]\n\
             [locales.de]\n\
             title = \"Zeitmesser\"\n\
             [[places]]\n\
             section = \"general\"\n\
             title = \"General\"\n",
        );
        let parsed = parse_app_manifest_capabilities(toml.as_bytes()).unwrap();
        assert_eq!(parsed.id, "focus-timer");
        assert_eq!(parsed.title, "Focus Timer");
        assert!(!parsed.background);
        assert!(parsed.open_path);
        assert!(parsed.capabilities.is_default());
        assert_eq!(parsed.capabilities.risk_level(), RiskLevel::IsolatedOffline);
        assert_eq!(
            parsed.capabilities.facts(false),
            vec![CapabilityFact::NetworkNone]
        );

        let tray = minimal_manifest(
            "focus-timer",
            "Focus Timer",
            "[capabilities]\ntray = true\n",
        );
        let tray = parse_app_manifest_capabilities(tray.as_bytes()).unwrap();
        assert!(tray.capabilities.tray && !tray.background && !tray.capabilities.recording);
        assert!(!tray.capabilities.inspect_desktop && !tray.capabilities.control_desktop);

        let explicit_default = minimal_manifest(
            "focus-timer",
            "Focus Timer",
            "[capabilities]\n\
             network = \"none\"\n\
             midi = false\n\
             hid = []\n\
             mutator_attention = false\n\
             keyring = false\n\
             app_ipc = []\n\
             host_access = false\n",
        );
        let parsed_default = parse_app_manifest_capabilities(explicit_default.as_bytes()).unwrap();
        assert!(parsed_default.capabilities.is_default());
    }

    #[test]
    fn parse_app_manifest_full_capabilities_and_canonical_wire_json() {
        let toml = minimal_manifest(
            "studio-bridge",
            "Studio Bridge",
            "background = true\n\
             [capabilities]\n\
             network = { domains = [\"cdn.example.org\", \"api.example.org\"] }\n\
             midi = true\n\
             recording = true\n\
             hid = [{ vendor = 0x1234, product = 0x5678 }, { vendor = 0x046d, product = 0xc52b }]\n\
             mutator_attention = true\n\
             keyring = true\n\
             app_ipc = [\"sync-bus\", \"alerts\"]\n\
             host_access = false\n",
        );
        let parsed = parse_app_manifest_capabilities(toml.as_bytes()).unwrap();
        assert!(parsed.background);
        assert_eq!(
            parsed.capabilities,
            AppCapabilities {
                network: NetworkCapability::Domains {
                    domains: vec!["api.example.org".into(), "cdn.example.org".into()],
                },
                midi: true,
                recording: true,
                inspect_desktop: false,
                control_desktop: false,
                tray: false,
                hid: vec![
                    HidDeviceCapability {
                        vendor: 0x046d,
                        product: 0xc52b,
                    },
                    HidDeviceCapability {
                        vendor: 0x1234,
                        product: 0x5678,
                    },
                ],
                mutator_attention: true,
                keyring: true,
                app_ipc: vec!["alerts".into(), "sync-bus".into()],
                host_access: false,
            }
        );

        let wire = serde_json::to_value(&parsed.capabilities).unwrap();
        assert_eq!(
            wire,
            serde_json::json!({
                "network": {
                    "mode": "domains",
                    "domains": ["api.example.org", "cdn.example.org"]
                },
                "midi": true,
                "recording": true,
                "hid": [
                    {"vendor": 0x046d, "product": 0xc52b},
                    {"vendor": 0x1234, "product": 0x5678}
                ],
                "mutator_attention": true,
                "keyring": true,
                "app_ipc": ["alerts", "sync-bus"],
                "host_access": false
            })
        );
        let round_tripped: AppCapabilities = serde_json::from_value(wire).unwrap();
        assert_eq!(round_tripped, parsed.capabilities);

        for bad_wire in [
            serde_json::json!({"network": {"mode": "none", "domains": []}}),
            serde_json::json!({"network": {"mode": "internet", "extra": true}}),
            serde_json::json!({"network": {"mode": "domains"}}),
            serde_json::json!({"network": {"mode": "other"}}),
            serde_json::json!({"unknown": true}),
        ] {
            assert!(
                serde_json::from_value::<AppCapabilities>(bad_wire.clone()).is_err(),
                "{bad_wire}"
            );
        }

        let subtable = minimal_manifest(
            "studio-bridge",
            "Studio Bridge",
            "[capabilities]\n\
             midi = true\n\
             [capabilities.network]\n\
             domains = [\"api.example.org\"]\n\
             [[capabilities.hid]]\n\
             vendor = 0x1234\n\
             product = 0x5678\n",
        );
        let parsed_sub = parse_app_manifest_capabilities(subtable.as_bytes()).unwrap();
        assert_eq!(
            parsed_sub.capabilities.network,
            NetworkCapability::Domains {
                domains: vec!["api.example.org".into()]
            }
        );
        assert_eq!(
            parsed_sub.capabilities.hid,
            vec![HidDeviceCapability {
                vendor: 0x1234,
                product: 0x5678
            }]
        );
    }

    #[test]
    fn a_broken_app_manifest_is_named_by_place_not_by_its_lines() {
        let problem =
            parse_app_manifest_capabilities(b"x\rSentence one.\rSentence two.\n").unwrap_err();
        assert!(
            problem.starts_with("The app manifest is invalid at line 1, column "),
            "{problem}"
        );
        assert!(!problem.contains("Sentence one."), "{problem}");
        assert!(!problem.contains("Sentence two."), "{problem}");
    }

    #[test]
    fn parse_app_manifest_refuses_unknown_keys_and_invalid_values() {
        assert!(parse_app_manifest_capabilities(&vec![b' '; MAX_APP_MANIFEST_BYTES + 1]).is_err());
        assert!(parse_app_manifest_capabilities(&[0xff, 0xfe]).is_err());

        for bad_raw in [
            "schema = 2\nid = 'a'\ntitle = 'A'\n",
            "schema = true\nid = 'a'\ntitle = 'A'\n",
            "schema = 1\nid = 'Desktop'\ntitle = 'A'\n",
            "schema = 1\nid = 'desktop'\ntitle = 'A'\n",
            "schema = 1\nid = 'mutator'\ntitle = 'A'\n",
            "schema = 1\nid = 'app'\ntitle = ''\n",
            "schema = 1\nid = 'app'\ntitle = ' Space'\n",
            "schema = 1\nid = 'app'\ntitle = 'A'\nbackground = 'yes'\n",
            "schema = 1\nid = 'app'\ntitle = 'A'\nopen_path = 1\n",
            "schema = 1\nid = 'app'\ntitle = 'A'\ncapabilities = 'none'\n",
        ] {
            assert!(
                parse_app_manifest_capabilities(bad_raw.as_bytes()).is_err(),
                "{bad_raw}"
            );
        }

        for bad_extra in [
            "[capabilities]\nbackground = true\n",
            "[capabilities]\ntray = 1\n",
            "[capabilities]\nunknown = true\n",
            "[capabilities]\nnetwork = \"lan\"\n",
            "[capabilities]\nnetwork = true\n",
            "[capabilities.network]\n",
            "[capabilities.network]\ndomains = []\n",
            "[capabilities.network]\ndomains = [\"api.example.org\"]\nextra = 1\n",
            "[capabilities.network]\ndomains = [\"Example.org\"]\n",
            "[capabilities.network]\ndomains = [\"127.0.0.1\"]\n",
            "[capabilities.network]\ndomains = [\"127.1\"]\n",
            "[capabilities.network]\ndomains = [\"0x7f.0.0.1\"]\n",
            "[capabilities.network]\ndomains = [\"127.0.0.0x1\"]\n",
            "[capabilities.network]\ndomains = [\"::1\"]\n",
            "[capabilities.network]\ndomains = [\"localhost\"]\n",
            "[capabilities.network]\ndomains = [\"*.example.org\"]\n",
            "[capabilities.network]\ndomains = [\"https://example.org\"]\n",
            "[capabilities.network]\ndomains = [\"example.org:443\"]\n",
            "[capabilities.network]\ndomains = [\"example.org/path\"]\n",
            "[capabilities.network]\ndomains = [\"-a.example.org\"]\n",
            "[capabilities.network]\ndomains = [\"a-.example.org\"]\n",
            "[capabilities.network]\ndomains = [\"api.example.org\", \"api.example.org\"]\n",
            "[capabilities]\nmidi = \"yes\"\n",
            "[capabilities]\nmutator_attention = 1\n",
            "[capabilities]\nkeyring = \"true\"\n",
            "[capabilities]\nhost_access = 0\n",
            "[capabilities]\nhid = \"none\"\n",
            "[capabilities]\nhid = [{ vendor = 0, product = 1 }]\n",
            "[capabilities]\nhid = [{ vendor = 1, product = 0 }]\n",
            "[capabilities]\nhid = [{ vendor = 0x10000, product = 1 }]\n",
            "[capabilities]\nhid = [{ vendor = true, product = 1 }]\n",
            "[capabilities]\nhid = [{ vendor = 1 }]\n",
            "[capabilities]\nhid = [{ vendor = 1, product = 2, extra = 3 }]\n",
            "[capabilities]\nhid = [{ vendor = 1, product = 2 }, { vendor = 1, product = 2 }]\n",
            "[capabilities]\napp_ipc = \"notes\"\n",
            "[capabilities]\napp_ipc = [\"\"]\n",
            "[capabilities]\napp_ipc = [\"Upper\"]\n",
            "[capabilities]\napp_ipc = [\"-bad\"]\n",
            "[capabilities]\napp_ipc = [\"bad-\"]\n",
            "[capabilities]\napp_ipc = [\"bad--id\"]\n",
            "[capabilities]\napp_ipc = [\"bad_id\"]\n",
            "[capabilities]\napp_ipc = [\"a\", \"a\"]\n",
        ] {
            let doc = minimal_manifest("fixture-app", "Fixture App", bad_extra);
            assert!(
                parse_app_manifest_capabilities(doc.as_bytes()).is_err(),
                "{bad_extra}"
            );
        }

        let too_many_domains = format!(
            "[capabilities.network]\ndomains = [{}]\n",
            (0..=MAX_CAPABILITY_NETWORK_DOMAINS)
                .map(|i| format!("\"h{i}.example\""))
                .collect::<Vec<_>>()
                .join(", ")
        );
        assert!(parse_app_manifest_capabilities(
            minimal_manifest("fixture-app", "Fixture App", &too_many_domains).as_bytes()
        )
        .is_err());

        let too_many_hid = format!(
            "[capabilities]\nhid = [{}]\n",
            (1..=(MAX_CAPABILITY_HID_DEVICES + 1))
                .map(|i| format!("{{ vendor = {i}, product = 1 }}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        assert!(parse_app_manifest_capabilities(
            minimal_manifest("fixture-app", "Fixture App", &too_many_hid).as_bytes()
        )
        .is_err());

        let too_many_ipc = format!(
            "[capabilities]\napp_ipc = [{}]\n",
            (0..=MAX_CAPABILITY_APP_IPC)
                .map(|i| format!("\"chan-{i}\""))
                .collect::<Vec<_>>()
                .join(", ")
        );
        assert!(parse_app_manifest_capabilities(
            minimal_manifest("fixture-app", "Fixture App", &too_many_ipc).as_bytes()
        )
        .is_err());
    }

    struct MemorySource {
        dirs: Vec<String>,
        files: BTreeMap<PathBuf, Vec<u8>>,
        failing: Option<PathBuf>,
    }

    impl Source for MemorySource {
        fn directories(&self) -> Result<Vec<String>, String> {
            Ok(self.dirs.clone())
        }
        fn kind(&self, path: &Path) -> Result<Option<EntryKind>, String> {
            if self.files.contains_key(path) {
                return Ok(Some(EntryKind::File));
            }
            if self
                .files
                .keys()
                .any(|file| file.starts_with(path) && file != path)
            {
                return Ok(Some(EntryKind::Directory));
            }
            Ok(None)
        }
        fn read(&self, path: &Path, limit: usize) -> Result<Vec<u8>, String> {
            let Some(bytes) = self.files.get(path) else {
                return Err(format!("missing {}", path.display()));
            };
            if bytes.len() > limit {
                return Err("file exceeds limit".into());
            }
            Ok(bytes.clone())
        }
        /// What is not there or too large is refused, as Git's objects are.
        fn read_classified(&self, path: &Path, limit: usize) -> Result<Vec<u8>, SourceError> {
            if self.failing.as_deref() == Some(path) {
                return Err(SourceError::Operational("Git did not answer".into()));
            }
            self.read(path, limit).map_err(SourceError::Refused)
        }
    }

    #[test]
    fn inspect_repository_packages_reads_immutable_source_and_isolates_problems() {
        let mut files = BTreeMap::new();
        files.insert(
            PathBuf::from("notes/seeddesk-app.toml"),
            minimal_manifest("notes", "Notes", "[capabilities]\nkeyring = true\n").into_bytes(),
        );
        files.insert(
            PathBuf::from("browser/seeddesk-app.toml"),
            minimal_manifest(
                "browser",
                "Browser",
                "[capabilities]\nnetwork = \"internet\"\n",
            )
            .into_bytes(),
        );
        files.insert(
            PathBuf::from("paper/seeddesk-asset.toml"),
            b"schema = 1\nkind = 'theme'\nfile = 'theme.json'\n".to_vec(),
        );
        files.insert(PathBuf::from("paper/theme.json"), b"{}".to_vec());
        files.insert(
            PathBuf::from("broken/seeddesk-app.toml"),
            minimal_manifest("broken", "Broken", "[capabilities]\nbogus = true\n").into_bytes(),
        );
        files.insert(
            PathBuf::from("mismatch/seeddesk-app.toml"),
            minimal_manifest("other-id", "Other", "").into_bytes(),
        );

        let source = MemorySource {
            dirs: vec![
                "notes".into(),
                "browser".into(),
                "paper".into(),
                "broken".into(),
                "mismatch".into(),
                ".git".into(),
            ],
            files,
            failing: None,
        };
        let summary = inspect_repository_packages(&source).unwrap();
        assert_eq!(summary.themes, vec!["paper".to_owned()]);
        assert_eq!(
            summary.apps.keys().cloned().collect::<Vec<_>>(),
            vec!["browser".to_owned(), "notes".to_owned()]
        );
        assert_eq!(summary.problems.len(), 2);
        assert_eq!(
            summary
                .problems
                .iter()
                .map(|p| p.directory.to_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["broken", "mismatch"]
        );

        let profile = summary.risk_profile();
        assert_eq!(profile, inspect_repository_risk(&source).unwrap());
        assert_eq!(profile.highest_risk, RiskLevel::NetworkAccess);
        assert_eq!(profile.apps["notes"].risk_level, RiskLevel::LocalAccess);
        assert_eq!(profile.apps["browser"].risk_level, RiskLevel::NetworkAccess);

        let encoded = serde_json::to_string(&profile).unwrap();
        let decoded: RepositoryRiskProfile = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, profile);
    }

    fn themed(theme: &str, files: &[(&str, Vec<u8>)]) -> MemorySource {
        let mut all = BTreeMap::from([
            (
                PathBuf::from("neon/seeddesk-asset.toml"),
                b"schema = 1\nkind = \"theme\"\nfile = \"theme.json\"\n".to_vec(),
            ),
            (PathBuf::from("neon/theme.json"), theme.as_bytes().to_vec()),
        ]);
        all.extend(
            files
                .iter()
                .map(|(path, bytes)| (PathBuf::from(path), bytes.clone())),
        );
        MemorySource {
            dirs: vec!["neon".into()],
            files: all,
            failing: None,
        }
    }

    const MODULE: &[u8] = b"\0asm\x01\0\0\0";

    #[test]
    fn a_read_that_failed_fails_the_inspection_and_one_refused_answers_no_program() {
        let digest = "a".repeat(64);
        let theme =
            format!(r#"{{"bundle": {{"wasm": {{"path": "module.wasm", "sha256": "{digest}"}}}}}}"#);
        let held = || themed(&theme, &[("neon/module.wasm", MODULE.to_vec())]);
        assert_eq!(
            inspect_repository_risk(&held()).unwrap().theme_modules,
            BTreeMap::from([("neon".to_owned(), digest)])
        );
        for file in ["neon/theme.json", "neon/module.wasm"] {
            let mut source = held();
            source.failing = Some(file.into());
            let error = inspect_repository_risk(&source).unwrap_err();
            assert!(error.contains(file), "{error}");
            let without = inspect_repository_risk_without_modules(&source).unwrap();
            assert_eq!(without.themes, ["neon"]);
            assert!(without.theme_modules.is_empty());
            assert!(error.contains("Git did not answer"), "{error}");
            // The same file refused, as a missing or oversized one is.
            let mut source = held();
            source.files.remove(Path::new(file));
            let profile = inspect_repository_risk(&source).unwrap();
            assert!(profile.theme_modules.is_empty(), "{file}");
        }
    }

    #[test]
    fn theme_requests_survive_review_without_inferring_rights_from_effects() {
        let mut source = themed(r#"{"bundle":{"materials":[{"id":"glow"}]}}"#, &[]);
        let old = inspect_repository_risk(&source).unwrap();
        assert!(old.theme_effects.contains("neon"));
        assert!(old.theme_permissions.is_empty());
        let legacy = serde_json::to_string(&old).unwrap();
        assert!(!legacy.contains("theme_permissions"));
        assert_eq!(
            serde_json::from_str::<RepositoryRiskProfile>(&legacy).unwrap(),
            old
        );

        source
            .files
            .get_mut(Path::new("neon/seeddesk-asset.toml"))
            .unwrap()
            .extend_from_slice(b"permissions = ['read_pointer', 'run_module']\n");
        let profile = inspect_repository_risk(&source).unwrap();
        assert!(profile.theme_modules.is_empty());
        assert_eq!(
            profile.theme_permissions["neon"].0,
            BTreeSet::from([ThemePermission::RunModule, ThemePermission::ReadPointer])
        );
        let encoded = serde_json::to_string(&profile).unwrap();
        assert_eq!(
            serde_json::from_str::<RepositoryRiskProfile>(&encoded).unwrap(),
            profile
        );
        let duplicate = encoded.replace("run_module", "read_pointer");
        assert!(serde_json::from_str::<RepositoryRiskProfile>(&duplicate).is_err());
        source.failing = Some("neon/theme.json".into());
        let skipped = inspect_repository_risk_without_modules(&source).unwrap();
        assert!(skipped.theme_effects.is_empty());
        assert_eq!(skipped.theme_permissions, profile.theme_permissions);
    }

    #[test]
    fn a_theme_is_offered_sight_when_its_bundle_declares_a_material_or_a_module() {
        let effects = |theme: &str, files: &[(&str, Vec<u8>)]| {
            inspect_repository_risk(&themed(theme, files))
                .unwrap()
                .theme_effects
        };
        let neon = BTreeSet::from(["neon".to_owned()]);
        assert_eq!(
            effects(r#"{"bundle": {"materials": [{"id": "glow"}]}}"#, &[]),
            neon
        );
        // A declared module counts whether or not the commit holds it.
        let digest = "a".repeat(64);
        let declares =
            format!(r#"{{"bundle": {{"wasm": {{"path": "module.wasm", "sha256": "{digest}"}}}}}}"#);
        assert_eq!(effects(&declares, &[]), neon);
        assert_eq!(
            effects(&declares, &[("neon/module.wasm", MODULE.to_vec())]),
            neon
        );
        for none in [
            r#"{"name": "neon"}"#,
            r#"{"bundle": {"assets": []}}"#,
            r#"{"bundle": {"materials": []}}"#,
            "not json",
        ] {
            assert!(effects(none, &[]).is_empty(), "{none}");
        }
        // An inspection that reads no module offers no grant.
        assert!(inspect_repository_risk_without_modules(&themed(
            r#"{"bundle": {"materials": [{"id": "glow"}]}}"#,
            &[]
        ))
        .unwrap()
        .theme_effects
        .is_empty());
    }

    #[test]
    fn a_theme_brings_a_program_only_when_the_commit_really_holds_one() {
        let digest = "a".repeat(64);
        let declares = |path: &str, digest: &str| {
            format!(
                r#"{{"name": "neon", "bundle": {{"wasm": {{"path": "{path}", "sha256": "{digest}", "more": 1}}}}}}"#
            )
        };
        let modules = |theme: &str, files: &[(&str, Vec<u8>)]| {
            let profile = inspect_repository_risk(&themed(theme, files)).unwrap();
            assert_eq!(profile.themes, ["neon"], "{theme}");
            assert!(profile.problems.is_empty(), "{theme}");
            profile.theme_modules
        };
        let held = [("neon/module.wasm", MODULE.to_vec())];
        assert_eq!(
            modules(&declares("module.wasm", &digest), &held),
            BTreeMap::from([("neon".to_owned(), digest.clone())])
        );
        let mut large = MODULE.to_vec();
        large.resize(MAX_THEME_MODULE_BYTES, 0);
        assert!(!modules(
            &declares("module.wasm", &digest),
            &[("neon/module.wasm", large.clone())]
        )
        .is_empty());
        large.push(0);
        for (theme, files) in [
            // No bundle, no module, no file, a file that is no module (as a
            // pointer left by Git LFS is), or one too large to be installed.
            (r#"{"name": "neon"}"#.to_owned(), &held[..]),
            (r#"{"bundle": {"assets": []}}"#.to_owned(), &held[..]),
            (declares("module.wasm", &digest), &[][..]),
            (
                declares("module.wasm", &digest),
                &[("neon/module.wasm", b"version https://git-lfs".to_vec())][..],
            ),
            (
                declares("module.wasm", &digest),
                &[("neon/module.wasm", large)][..],
            ),
            (
                declares("../module.wasm", &digest),
                &[("module.wasm", MODULE.to_vec())][..],
            ),
            (declares("module.wasm", "abc"), &held[..]),
            (declares("module.wasm", &"A".repeat(64)), &held[..]),
            ("not a theme".to_owned(), &held[..]),
            (
                format!(
                    r#"{{"bundle": {{"wasm": {{"path": "module.wasm", "sha256": "{digest}", "sha256": "{digest}"}}}}}}"#
                ),
                &held[..],
            ),
        ] {
            assert!(modules(&theme, files).is_empty(), "{theme}");
        }
    }

    #[test]
    fn a_new_or_changed_program_is_a_difference_and_never_holds_back_the_rest() {
        let profile = |digest: &str| {
            RepositoryCapabilitySummary {
                themes: vec!["neon".to_owned(), "paper".to_owned()],
                theme_modules: BTreeMap::from([("neon".to_owned(), digest.repeat(64))]),
                ..Default::default()
            }
            .risk_profile()
        };
        let candidate = profile("a");
        let record = |profile: &RepositoryRiskProfile| {
            profile
                .approval(&"c".repeat(40), &Default::default(), 1)
                .unwrap()
        };
        let diff = |record: &seeddesk_asset_approvals::ApprovedRepository| {
            diff_repository_capabilities(
                &record.apps,
                &record.themes,
                Some(&record.theme_modules),
                &candidate,
            )
        };
        assert!(diff(&record(&candidate)).changed_programs.is_empty());
        for earlier in [
            // Approved before programs were shown, and another program.
            record(&candidate.without_theme_modules()),
            record(&profile("b")),
        ] {
            let diff = diff(&earlier);
            assert_eq!(diff.changed_programs, ["neon"]);
            assert!(diff.added_themes.is_empty());
            assert!(
                !diff.requires_approval(),
                "what was approved stays approved"
            );
        }
        // The profile round-trips, and one without programs is written as
        // before.
        let encoded = serde_json::to_string(&candidate).unwrap();
        assert_eq!(
            serde_json::from_str::<RepositoryRiskProfile>(&encoded).unwrap(),
            candidate
        );
        let without = serde_json::to_string(&candidate.without_theme_modules()).unwrap();
        assert!(!without.contains("theme_modules"), "{without}");
    }

    #[test]
    fn no_title_holds_an_invisible_or_direction_changing_character() {
        let refused = [
            "Note\u{200b}s",
            "Notes\u{202e}",
            "Not\u{2066}es\u{2069}",
            "Notes\u{a0}App",
            "Notes\u{2028}App",
            "Note\u{fe0f}s",
            "N\u{ad}otes",
        ];
        for title in refused {
            let manifest = minimal_manifest("notes", title, "");
            assert!(
                parse_app_manifest_capabilities(manifest.as_bytes()).is_err(),
                "{title:?}"
            );
            for extra in [
                format!("[locales.de]\ntitle = \"{title}\"\n"),
                format!("[[places]]\nsection = \"inbox\"\ntitle = \"{title}\"\n"),
                format!(
                    "[[places]]\nsection = \"inbox\"\ntitle = \"Inbox\"\n[places.locales.de]\ntitle = \"{title}\"\n"
                ),
            ] {
                let manifest = minimal_manifest("notes", "Notes", &extra);
                let error = parse_app_manifest_capabilities(manifest.as_bytes()).unwrap_err();
                assert!(error.contains("invisible character"), "{extra:?}: {error}");
            }
        }
        let accepted = minimal_manifest(
            "notes",
            "Notizen für Ärzte",
            "[locales.de]\ntitle = \"Notizen\"\n[[places]]\nsection = \"inbox\"\ntitle = \"Inbox\"\n",
        );
        assert!(parse_app_manifest_capabilities(accepted.as_bytes()).is_ok());
    }

    #[test]
    fn every_app_is_its_own_cargo_workspace_and_the_repository_has_none_on_top() {
        let package = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n";
        let cases = [
            ("own", format!("{package}[workspace]\n"), true),
            (
                "own-with-members",
                format!("{package}[workspace]\nmembers = [\"helper\"]\n"),
                true,
            ),
            ("member", package.to_owned(), false),
            (
                "elsewhere",
                package.replace("[package]\n", "[package]\nworkspace = \"..\"\n") + "[workspace]\n",
                false,
            ),
            ("not-a-table", format!("workspace = 1\n{package}"), false),
            ("unreadable", "[package\n".to_owned(), false),
        ];
        let mut files = BTreeMap::new();
        for (id, cargo, _) in &cases {
            files.insert(
                PathBuf::from(format!("{id}/seeddesk-app.toml")),
                minimal_manifest(id, id, "").into_bytes(),
            );
            files.insert(
                PathBuf::from(format!("{id}/Cargo.toml")),
                cargo.clone().into_bytes(),
            );
        }
        let mut source = MemorySource {
            dirs: cases.iter().map(|(id, _, _)| (*id).to_owned()).collect(),
            files,
            failing: None,
        };
        let refused = |source: &MemorySource| {
            inspect_repository_packages(source)
                .unwrap()
                .problems
                .into_iter()
                .map(|problem| problem.directory.to_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        let mut sorted = cases
            .iter()
            .filter(|(_, _, own)| !own)
            .map(|(id, _, _)| (*id).to_owned())
            .collect::<Vec<_>>();
        sorted.sort();
        assert_eq!(refused(&source), sorted);
        // Every app stays visible beside its problem.
        assert_eq!(
            inspect_repository_packages(&source).unwrap().apps.len(),
            cases.len()
        );

        source
            .files
            .insert(PathBuf::from("Cargo.toml"), b"[workspace]\n".to_vec());
        source
            .files
            .insert(PathBuf::from("Cargo.lock"), b"version = 3\n".to_vec());
        let mut with_top = sorted.clone();
        with_top.extend(["Cargo.toml".to_owned(), "Cargo.lock".to_owned()]);
        assert_eq!(refused(&source), with_top);
    }

    #[test]
    fn an_app_without_a_window_is_shown_as_one_and_becoming_one_is_an_escalation() {
        let windowless = parse_app_manifest_capabilities(
            minimal_manifest("speech", "Speech", "noninteractive = true\n").as_bytes(),
        )
        .unwrap();
        assert!(windowless.noninteractive);
        let profile = windowless.risk_profile();
        assert!(profile.noninteractive);
        assert_eq!(
            profile.facts,
            vec![CapabilityFact::NetworkNone, CapabilityFact::Noninteractive]
        );
        assert_eq!(
            profile.risk_level,
            RiskLevel::IsolatedOffline,
            "having no window is no risk of its own"
        );
        assert!(profile.to_approved().noninteractive);
        let written = serde_json::to_string(&profile).unwrap();
        assert!(written.contains(r#""noninteractive":true"#), "{written}");
        assert_eq!(
            serde_json::from_str::<AppRiskProfile>(&written).unwrap(),
            profile
        );

        let windowed =
            parse_app_manifest_capabilities(minimal_manifest("speech", "Speech", "").as_bytes())
                .unwrap();
        assert!(!windowed.noninteractive);
        let written = serde_json::to_string(&windowed.risk_profile()).unwrap();
        assert!(!written.contains("noninteractive"), "{written}");

        assert!(parse_app_manifest_capabilities(
            minimal_manifest("speech", "Speech", "noninteractive = \"yes\"\n").as_bytes(),
        )
        .is_err());

        let approved =
            BTreeMap::from([("speech".to_owned(), windowed.risk_profile().to_approved())]);
        let candidate = RepositoryCapabilitySummary {
            apps: BTreeMap::from([("speech".to_owned(), windowless)]),
            themes: Vec::new(),
            theme_modules: BTreeMap::new(),
            theme_permissions: Default::default(),
            theme_effects: Default::default(),
            problems: Vec::new(),
        }
        .risk_profile();
        let diff = diff_repository_capabilities(
            &approved,
            &BTreeSet::new(),
            Some(&BTreeMap::new()),
            &candidate,
        );
        assert_eq!(
            diff.escalations,
            BTreeMap::from([(
                "speech".to_owned(),
                vec![CapabilityEscalation::NoninteractiveAdded]
            )])
        );
        assert!(diff.requires_approval());
    }

    #[test]
    fn capability_diff_detects_every_escalation_and_ignores_reductions() {
        let mut approved_apps = BTreeMap::new();
        approved_apps.insert(
            "stable".to_owned(),
            ApprovedAppCapabilities {
                background: true,
                noninteractive: false,
                capabilities: AppCapabilities {
                    network: NetworkCapability::Internet,
                    midi: true,
                    recording: false,
                    inspect_desktop: false,
                    control_desktop: false,
                    tray: false,
                    hid: vec![HidDeviceCapability {
                        vendor: 1,
                        product: 2,
                    }],
                    mutator_attention: true,
                    keyring: true,
                    app_ipc: vec!["bus-a".into()],
                    host_access: true,
                },
            },
        );
        approved_apps.insert(
            "narrowing".to_owned(),
            ApprovedAppCapabilities {
                background: true,
                noninteractive: false,
                capabilities: AppCapabilities {
                    network: NetworkCapability::Domains {
                        domains: vec!["a.example".into(), "b.example".into()],
                    },
                    midi: true,
                    hid: vec![HidDeviceCapability {
                        vendor: 1,
                        product: 2,
                    }],
                    ..Default::default()
                },
            },
        );
        approved_apps.insert("removed".to_owned(), ApprovedAppCapabilities::default());
        let approved_themes = BTreeSet::from(["paper".to_owned(), "retired".to_owned()]);

        let mut candidate = RepositoryRiskProfile {
            highest_risk: RiskLevel::UnconfinedHost,
            apps: BTreeMap::from([
                (
                    "stable".to_owned(),
                    AppRiskProfile::from_manifest(&AppManifestSummary {
                        id: "stable".into(),
                        title: "Stable".into(),
                        background: true,
                        open_path: false,
                        noninteractive: false,
                        capabilities: approved_apps["stable"].capabilities.clone(),
                    }),
                ),
                (
                    "narrowing".to_owned(),
                    AppRiskProfile::from_manifest(&AppManifestSummary {
                        id: "narrowing".into(),
                        title: "Narrowing".into(),
                        background: false,
                        open_path: false,
                        noninteractive: false,
                        capabilities: AppCapabilities {
                            network: NetworkCapability::Domains {
                                domains: vec!["a.example".into()],
                            },
                            ..Default::default()
                        },
                    }),
                ),
            ]),
            theme_modules: BTreeMap::new(),
            theme_permissions: Default::default(),
            theme_effects: Default::default(),
            themes: vec!["paper".to_owned()],
            problems: Vec::new(),
        };

        let no_escalation = diff_repository_capabilities(
            &approved_apps,
            &approved_themes,
            Some(&BTreeMap::new()),
            &candidate,
        );
        assert!(no_escalation.added_apps.is_empty());
        assert_eq!(no_escalation.removed_apps, vec!["removed"]);
        assert!(no_escalation.added_themes.is_empty());
        assert_eq!(no_escalation.removed_themes, vec!["retired"]);
        assert!(!no_escalation.has_escalations());
        assert!(!no_escalation.requires_approval());

        candidate.themes.push("neon".to_owned());
        let added_theme_diff = diff_repository_capabilities(
            &approved_apps,
            &approved_themes,
            Some(&BTreeMap::new()),
            &candidate,
        );
        assert_eq!(added_theme_diff.added_themes, vec!["neon"]);
        assert!(!added_theme_diff.has_escalations());
        assert!(added_theme_diff.requires_approval());

        candidate.themes.pop();
        candidate.apps.insert(
            "new-tool".to_owned(),
            AppRiskProfile::from_manifest(&AppManifestSummary {
                id: "new-tool".into(),
                title: "New Tool".into(),
                background: false,
                open_path: false,
                noninteractive: false,
                capabilities: AppCapabilities::default(),
            }),
        );
        let added_app_diff = diff_repository_capabilities(
            &approved_apps,
            &approved_themes,
            Some(&BTreeMap::new()),
            &candidate,
        );
        assert_eq!(added_app_diff.added_apps, vec!["new-tool"]);
        assert!(!added_app_diff.has_escalations());
        assert!(added_app_diff.requires_approval());

        let offline = ApprovedAppCapabilities::default();
        let all_on = ApprovedAppCapabilities {
            background: true,
            noninteractive: false,
            capabilities: AppCapabilities {
                network: NetworkCapability::Domains {
                    domains: vec!["z.example".into(), "a.example".into()],
                },
                midi: true,
                recording: false,
                inspect_desktop: false,
                control_desktop: false,
                tray: false,
                hid: vec![HidDeviceCapability {
                    vendor: 0x1234,
                    product: 0x5678,
                }],
                mutator_attention: true,
                keyring: true,
                app_ipc: vec!["sync".into()],
                host_access: true,
            },
        };
        assert_eq!(
            diff_app_capabilities(&offline, &all_on),
            vec![
                CapabilityEscalation::NetworkNoneToDomains(vec![
                    "a.example".into(),
                    "z.example".into()
                ]),
                CapabilityEscalation::BackgroundAdded,
                CapabilityEscalation::MidiAdded,
                CapabilityEscalation::HidDeviceAdded(HidDeviceCapability {
                    vendor: 0x1234,
                    product: 0x5678
                }),
                CapabilityEscalation::MutatorAttentionAdded,
                CapabilityEscalation::KeyringAdded,
                CapabilityEscalation::AppIpcAdded("sync".into()),
                CapabilityEscalation::HostAccessAdded,
            ]
        );

        let internet = ApprovedAppCapabilities {
            background: false,
            noninteractive: false,
            capabilities: AppCapabilities {
                network: NetworkCapability::Internet,
                ..Default::default()
            },
        };
        assert_eq!(
            diff_app_capabilities(&offline, &internet),
            vec![CapabilityEscalation::NetworkNoneToInternet]
        );

        let domains_one = ApprovedAppCapabilities {
            background: false,
            noninteractive: false,
            capabilities: AppCapabilities {
                network: NetworkCapability::Domains {
                    domains: vec!["a.example".into(), "b.example".into()],
                },
                ..Default::default()
            },
        };
        let domains_added = ApprovedAppCapabilities {
            background: false,
            noninteractive: false,
            capabilities: AppCapabilities {
                network: NetworkCapability::Domains {
                    domains: vec!["b.example".into(), "c.example".into()],
                },
                ..Default::default()
            },
        };
        assert_eq!(
            diff_app_capabilities(&domains_one, &domains_added),
            vec![CapabilityEscalation::NetworkDomainsAdded(vec![
                "c.example".into()
            ])]
        );
        assert_eq!(
            diff_app_capabilities(&domains_one, &internet),
            vec![CapabilityEscalation::NetworkDomainsToInternet]
        );
        assert!(diff_app_capabilities(&internet, &domains_one).is_empty());
        assert!(diff_app_capabilities(&internet, &offline).is_empty());
        assert!(diff_app_capabilities(&domains_one, &offline).is_empty());

        let mut escalated_candidate = RepositoryRiskProfile::default();
        escalated_candidate.apps.insert(
            "narrowing".to_owned(),
            AppRiskProfile::from_manifest(&AppManifestSummary {
                id: "narrowing".into(),
                title: "Narrowing".into(),
                background: true,
                open_path: false,
                noninteractive: false,
                capabilities: AppCapabilities {
                    network: NetworkCapability::Domains {
                        domains: vec!["a.example".into(), "b.example".into(), "c.example".into()],
                    },
                    midi: true,
                    hid: vec![HidDeviceCapability {
                        vendor: 1,
                        product: 2,
                    }],
                    keyring: true,
                    ..Default::default()
                },
            }),
        );
        let escalated = diff_repository_capabilities(
            &approved_apps,
            &approved_themes,
            Some(&BTreeMap::new()),
            &escalated_candidate,
        );
        assert!(escalated.has_escalations());
        assert!(escalated.requires_approval());
        assert_eq!(
            escalated.escalations.get("narrowing").unwrap(),
            &vec![
                CapabilityEscalation::NetworkDomainsAdded(vec!["c.example".into()]),
                CapabilityEscalation::KeyringAdded,
            ]
        );
    }

    #[test]
    fn fits_in_a_sentence_admits_only_unbroken_visible_ascii() {
        for plain in [
            "main",
            "release/2.4",
            "feature#12",
            "https://example.invalid/team/apps.git",
            "git@example.invalid:team/apps.git",
            "apps/notes/Makefile",
        ] {
            assert!(fits_in_a_sentence(plain), "{plain:?}");
        }
        for rejected in ["my branch", "a\u{a0}b", "a\nb", "größe"] {
            assert!(!fits_in_a_sentence(rejected), "{rejected:?}");
        }
        for mark in ['“', '”', '„', '‘', '’', '«', '»', '「', '」'] {
            let text = format!("a{mark}");
            assert!(!fits_in_a_sentence(&text), "{text:?}");
        }
    }

    #[test]
    fn title_is_identifier_matches_only_case_and_single_space_variants() {
        for (title, id) in [
            ("Notes Sync", "notes-sync"),
            ("Notes-Sync", "notes-sync"),
            ("NOTES", "notes"),
        ] {
            assert!(title_is_identifier(title, id), "{title:?} vs {id:?}");
        }
        for (title, id) in [
            ("Notes: Sync", "notes-sync"),
            ("Notes  Sync", "notes-sync"),
            ("Cloc\u{212A}", "clock"),
            ("メモ", "memo"),
            ("Notes", "notes-sync"),
        ] {
            assert!(!title_is_identifier(title, id), "{title:?} vs {id:?}");
        }
    }
}

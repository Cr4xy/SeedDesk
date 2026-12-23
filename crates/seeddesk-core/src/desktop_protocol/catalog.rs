use super::*;

use super::applications::validate_identifier;
use anyhow::ensure;

/// Closed catalog schema version: newer documents are refused, while schemas 7-11 remain readable
/// (for last-good entries) without newer fields (source repo, locales, places, capabilities; schema
/// 10 had only en/de locales).
pub const REPOSITORY_CATALOG_SCHEMA: u32 = 12;
pub const REPOSITORY_CATALOG_ARTIFACT: &str = "app-catalog";
/// Contractual argument for an app's background half (like --seeddesk-build-id) so the desktop can
/// start it without a per-app launch recipe.
pub const REPOSITORY_APP_BACKGROUND_ARGUMENT: &str = "--seeddesk-background";
pub const REPOSITORY_APP_OPEN_PATH_PARAMETER: &str = "path";
/// The launch-parameter name reserved for an optional JSON array of command
/// arguments. It is one typed value in the broker protocol and one argv in the
/// receiving app; no shell parses or expands it on the way through.
pub const REPOSITORY_APP_COMMAND_ARGV_PARAMETER: &str = "command-argv";
/// The argument prefix which distinguishes the structured command from an
/// optional positional path when an app declares both capabilities.
pub const REPOSITORY_APP_COMMAND_ARGV_PREFIX: &str = "--seeddesk-command-argv=";
pub const MAX_REPOSITORY_APPLICATIONS: usize = 48;
pub const MAX_REPOSITORY_APP_TITLE_BYTES: usize = 120;
pub const MAX_REPOSITORY_APP_DESCRIPTION_BYTES: usize = 4 * 1024;
pub const MAX_REPOSITORY_APP_KEYWORDS: usize = 16;
pub const MAX_REPOSITORY_APP_KEYWORD_BYTES: usize = 64;
/// The longest section name a place may carry; the same bound applies to its
/// `[a-z0-9-]` alphabet the app's activation service is addressed with.
pub const MAX_REPOSITORY_APP_PLACE_SECTION_BYTES: usize = 64;
/// Must stay in sync with the locale preference chooser (checked by tooling).
pub const REPOSITORY_APP_LANGUAGE_TAGS: [&str; 14] = [
    "en", "de", "fr", "es", "pt_BR", "it", "nl", "pl", "ru", "uk", "tr", "zh_CN", "ko", "ja",
];
/// The tags a catalog older than schema 11 may localize its metadata into.
const REPOSITORY_APP_GERMAN_LANGUAGE_TAGS: [&str; 2] = ["en", "de"];
fn admitted_language(schema: u32, language: &str) -> bool {
    if schema >= 11 {
        REPOSITORY_APP_LANGUAGE_TAGS.contains(&language)
    } else {
        REPOSITORY_APP_GERMAN_LANGUAGE_TAGS.contains(&language)
    }
}
pub const MAX_REPOSITORY_APP_ICON_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_REPOSITORY_CATALOG_ICON_BYTES: usize = 4 * 1024 * 1024;
pub const MIN_REPOSITORY_APP_WIDTH: i32 = 240;
pub const MAX_REPOSITORY_APP_WIDTH: i32 = 3840;
pub const MIN_REPOSITORY_APP_HEIGHT: i32 = 160;
pub const MAX_REPOSITORY_APP_HEIGHT: i32 = 2160;
const REPOSITORY_CATALOG_HASH_DOMAIN: &[u8] = b"seeddesk-repository-catalog-v1\0";
/// Catalog of repository-native apps (data, not compiled in): its build identity is the emitting
/// revision while each app keeps its own compiled identity; supplied as an artifact or directly
/// from an app-only preview worktree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryCatalog {
    pub schema: u32,
    pub build_id: String,
    pub applications: Vec<RepositoryApplication>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryApplication {
    pub id: String,
    /// Configured Asset Repository name (None for built-in apps or older saved entries, which the
    /// installer backfills on the next overlay).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    pub title: String,
    pub description: String,
    pub keywords: Vec<String>,
    /// Presentation only: canonical titles still identify applications and
    /// claims. Missing language or field falls back to the canonical text;
    /// selected-language keywords add search aliases rather than replace any.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub locales: BTreeMap<String, RepositoryApplicationLocale>,
    pub artifact: String,
    #[serde(
        serialize_with = "serialize_base64_bytes",
        deserialize_with = "deserialize_base64_bytes"
    )]
    pub icon_png: Vec<u8>,
    pub width: i32,
    pub height: i32,
    /// Whether the app has a windowless session-long background process started with
    /// [`REPOSITORY_APP_BACKGROUND_ARGUMENT`] (e.g., to collect history before a frontend window
    /// opens).
    #[serde(default)]
    pub background: bool,
    /// Turns into an optional positional path slot in the registry so Start menu launches and
    /// open-file requests share one application identity and broker-owned lifetime.
    #[serde(default)]
    pub open_path: bool,
    /// Whether the window accepts an optional structured command argv. The
    /// catalog serializes the complete vector into one bounded launch value;
    /// the application decodes it and executes the vector directly.
    #[serde(default)]
    pub command_argv: bool,
    /// Whether each launch receives a private X server in addition to its
    /// Wayland connection. Terminal emulators opt in so X11 programs started
    /// from their PTY remain inside that launch's isolation boundary.
    #[serde(default)]
    pub xwayland: bool,
    /// Opt-in when the app's first window safely accepts immediate type-ahead (e.g. terminals,
    /// never passphrase fields or choosers); the broker only exposes
    /// [`KeyboardHold`](super::KeyboardHold) for generation policy to decide.
    #[serde(default)]
    pub type_ahead: bool,
    /// App opens no window (e.g. bounded stdin converters run for the user, omitted from menus by
    /// generation policy); width, height, icon, and broker launch behavior remain unchanged.
    #[serde(default)]
    pub noninteractive: bool,
    /// Whether no menu, search or open-with list offers this app. It stays in
    /// the catalog and is still started by its name, which is what programs
    /// SeedDesk's own checks start need; a person is never offered one.
    #[serde(default)]
    pub unlisted: bool,
    /// Admitted MIME patterns (`type/sub`, `type/*`, `type/*+sub`) that uniquely claim default file
    /// opening across the catalog; no two apps may declare the same entry.
    #[serde(default)]
    pub open_types: Vec<String>,
    /// File-name extensions, without their dot, this app opens whatever the
    /// machine calls the file: an app's own format the machine has no name for.
    #[serde(default)]
    pub open_extensions: Vec<String>,
    /// Named in-app destinations whose `section` is passed straight to the app's activation
    /// service, decoupling the desktop from app internals.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub places: Vec<RepositoryPlace>,
    #[serde(default, skip_serializing_if = "AppCapabilities::is_default")]
    pub capabilities: AppCapabilities,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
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
    /// Covers mic and loopback audio capture (playback needs no capability); omitted when false to
    /// preserve backward-compatible JSON.
    #[serde(default, skip_serializing_if = "undeclared")]
    pub recording: bool,
    /// Read desktop actions, windows and the controls they expose.
    #[serde(default, skip_serializing_if = "undeclared")]
    pub inspect_desktop: bool,
    /// Execute desktop actions and invoke controls in other applications.
    #[serde(default, skip_serializing_if = "undeclared")]
    pub control_desktop: bool,
    #[serde(default, skip_serializing_if = "undeclared")]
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

fn undeclared(value: &bool) -> bool {
    !*value
}

impl AppCapabilities {
    /// Whether an asset-repository application with these capabilities runs
    /// confined inside the app sandbox. Decides both where the broker launches
    /// the app and where its warnings and lock card are kept.
    #[must_use]
    pub fn confined(&self) -> bool {
        !self.host_access
    }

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

/// Checks `[capabilities.network]` hostname rules: 1..=253 lowercase ASCII bytes, >=2 `[a-z0-9-]`
/// labels (1..=63, no leading/trailing `-`), no IP literals, wildcards, schemes, ports, or paths.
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

/// Whether `channel` is a valid lowercase ASCII identifier admitted in
/// `[capabilities.app_ipc]`: 1..=48 bytes of `[a-z0-9]` words separated by
/// single hyphens.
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

pub fn validate_app_capabilities(capabilities: &AppCapabilities) -> Result<()> {
    if let NetworkCapability::Domains { domains } = &capabilities.network {
        ensure!(
            !domains.is_empty() && domains.len() <= MAX_CAPABILITY_NETWORK_DOMAINS,
            "repository app network domains must list between 1 and {MAX_CAPABILITY_NETWORK_DOMAINS} hostnames"
        );
        let mut seen = BTreeSet::new();
        for domain in domains {
            ensure!(
                valid_capability_network_domain(domain),
                "repository app network domain {domain:?} is not a valid lowercase DNS hostname"
            );
            ensure!(
                seen.insert(domain.as_str()),
                "repository app repeats network domain {domain:?}"
            );
        }
    }
    ensure!(
        capabilities.hid.len() <= MAX_CAPABILITY_HID_DEVICES,
        "repository app declares more than {MAX_CAPABILITY_HID_DEVICES} HID devices"
    );
    let mut seen_hid = BTreeSet::new();
    for device in &capabilities.hid {
        ensure!(
            device.vendor != 0 && device.product != 0,
            "repository app HID device vendor and product must be in 1..=0xFFFF"
        );
        ensure!(
            seen_hid.insert(*device),
            "repository app repeats HID device {:04x}:{:04x}",
            device.vendor,
            device.product
        );
    }
    ensure!(
        capabilities.app_ipc.len() <= MAX_CAPABILITY_APP_IPC,
        "repository app declares more than {MAX_CAPABILITY_APP_IPC} app IPC entries"
    );
    let mut seen_ipc = BTreeSet::new();
    for channel in &capabilities.app_ipc {
        ensure!(
            valid_capability_app_ipc(channel),
            "repository app IPC entry {channel:?} is not a valid lowercase identifier"
        );
        ensure!(
            seen_ipc.insert(channel.as_str()),
            "repository app repeats app IPC entry {channel:?}"
        );
    }
    Ok(())
}

fn validate_repository_capabilities(schema: u32, capabilities: &AppCapabilities) -> Result<()> {
    if capabilities.is_default() {
        return Ok(());
    }
    ensure!(
        schema >= 12,
        "an older repository app catalog cannot declare capabilities"
    );
    validate_app_capabilities(capabilities)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryPlace {
    pub section: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keywords: Vec<String>,
    /// Presentation only, with the same fallback rules as the app's own
    /// locales: the section identifies the place.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub locales: BTreeMap<String, RepositoryPlaceLocale>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryPlaceLocale {
    #[serde(
        default,
        deserialize_with = "deserialize_present_catalog_text",
        skip_serializing_if = "Option::is_none"
    )]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keywords: Vec<String>,
}

impl RepositoryPlace {
    #[must_use]
    pub fn display_title(&self, language: &str) -> &str {
        self.locales
            .get(language)
            .and_then(|locale| locale.title.as_deref())
            .unwrap_or(&self.title)
    }

    /// The canonical title and keywords always remain searchable; only the
    /// selected language adds its title and aliases.
    #[must_use]
    pub fn search_text(&self, language: &str) -> String {
        let localized = self.locales.get(language);
        std::iter::once(self.title.as_str())
            .chain(self.keywords.iter().map(String::as_str))
            .chain(localized.and_then(|locale| locale.title.as_deref()))
            .chain(
                localized
                    .into_iter()
                    .flat_map(|locale| locale.keywords.iter().map(String::as_str)),
            )
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
    }
}

fn validate_catalog_keywords(keywords: &[String], label: &str) -> Result<()> {
    if keywords.len() > MAX_REPOSITORY_APP_KEYWORDS {
        bail!("{label} declares too many search keywords");
    }
    let mut seen = BTreeSet::new();
    for keyword in keywords {
        validate_catalog_text(
            keyword,
            MAX_REPOSITORY_APP_KEYWORD_BYTES,
            &format!("{label} keyword"),
        )?;
        if !seen.insert(keyword.to_lowercase()) {
            bail!("{label} repeats a search keyword");
        }
    }
    Ok(())
}

fn validate_repository_places(schema: u32, places: &[RepositoryPlace]) -> Result<()> {
    if places.is_empty() {
        return Ok(());
    }
    ensure!(
        schema >= 10,
        "an older repository app catalog cannot declare places"
    );
    let mut sections = BTreeSet::new();
    for place in places {
        ensure!(
            !place.section.is_empty()
                && place.section.len() <= MAX_REPOSITORY_APP_PLACE_SECTION_BYTES
                && place
                    .section
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'),
            "repository app place has an invalid section name"
        );
        ensure!(
            sections.insert(place.section.as_str()),
            "repository app repeats the place {:?}",
            place.section
        );
        validate_catalog_title(
            &place.title,
            MAX_REPOSITORY_APP_TITLE_BYTES,
            "repository app place title",
        )?;
        validate_catalog_keywords(&place.keywords, "repository app place")?;
        for (language, locale) in &place.locales {
            ensure!(
                admitted_language(schema, language),
                "repository app place locale {language:?} is not a supported interface language tag"
            );
            if let Some(title) = &locale.title {
                validate_catalog_title(
                    title,
                    MAX_REPOSITORY_APP_TITLE_BYTES,
                    "localized repository app place title",
                )?;
            }
            validate_catalog_keywords(&locale.keywords, "localized repository app place")?;
        }
    }
    Ok(())
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryApplicationLocale {
    #[serde(
        default,
        deserialize_with = "deserialize_present_catalog_text",
        skip_serializing_if = "Option::is_none"
    )]
    pub title: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_present_catalog_text",
        skip_serializing_if = "Option::is_none"
    )]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keywords: Vec<String>,
}

fn deserialize_present_catalog_text<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    // Absence falls back, but a present field must actually be text.
    String::deserialize(deserializer).map(Some)
}

pub const MAX_REPOSITORY_APP_OPEN_TYPES: usize = 32;
pub const MAX_REPOSITORY_APP_OPEN_EXTENSIONS: usize = 16;

fn mime_token(value: &str, maximum: usize) -> bool {
    !value.is_empty()
        && value.len() <= maximum
        && value
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        && value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"!#$&^_.+-".contains(&byte)
        })
}

/// Must stay in sync with scripts/app_catalog.py.
#[must_use]
pub fn valid_open_type(value: &str) -> bool {
    let Some((kind, subtype)) = value.split_once('/') else {
        return false;
    };
    mime_token(kind, 63)
        && (subtype == "*"
            || subtype
                .strip_prefix("*+")
                .is_some_and(|suffix| mime_token(suffix, 31) && !suffix.contains('+'))
            || mime_token(subtype, 127))
}

#[must_use]
pub fn valid_open_extension(value: &str) -> bool {
    (1..=16).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
}

impl RepositoryApplication {
    #[must_use]
    pub fn display_title(&self, language: &str) -> &str {
        self.locales
            .get(language)
            .and_then(|locale| locale.title.as_deref())
            .unwrap_or(&self.title)
    }

    #[must_use]
    pub fn display_description(&self, language: &str) -> &str {
        self.locales
            .get(language)
            .and_then(|locale| locale.description.as_deref())
            .unwrap_or(&self.description)
    }

    /// Canonical names and aliases always remain searchable; only the
    /// selected language contributes additional presentation and aliases.
    #[must_use]
    pub fn search_text(&self, language: &str) -> String {
        let localized = self.locales.get(language);
        [
            self.title.as_str(),
            self.description.as_str(),
            self.id.as_str(),
        ]
        .into_iter()
        .chain(self.keywords.iter().map(String::as_str))
        .chain(localized.and_then(|locale| locale.title.as_deref()))
        .chain(localized.and_then(|locale| locale.description.as_deref()))
        .chain(
            localized
                .into_iter()
                .flat_map(|locale| locale.keywords.iter().map(String::as_str)),
        )
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
    }

    /// Returns claim specificity (`None` if unclaimed) in precedence order: extension, exact MIME
    /// type, structured-syntax family, then whole kind.
    #[must_use]
    pub fn file_claim(&self, mime_type: &str, extension: Option<&str>) -> Option<u8> {
        if extension.is_some_and(|extension| {
            self.open_extensions
                .iter()
                .any(|declared| declared.eq_ignore_ascii_case(extension))
        }) {
            return Some(4);
        }
        let mime_type = mime_type.to_ascii_lowercase();
        let (kind, subtype) = mime_type.split_once('/')?;
        self.open_types
            .iter()
            .filter_map(|declared| {
                let (declared_kind, declared_subtype) = declared.split_once('/')?;
                if declared_kind != kind {
                    return None;
                }
                if declared_subtype == subtype {
                    Some(3)
                } else if let Some(suffix) = declared_subtype.strip_prefix("*+") {
                    subtype
                        .rsplit_once('+')
                        .is_some_and(|(_, actual)| actual == suffix)
                        .then_some(2)
                } else {
                    (declared_subtype == "*").then_some(1)
                }
            })
            .max()
    }
}

/// The app that opens a file by default: the closest claim any listed,
/// file-taking app makes on it. Ties cannot happen in a catalog that passed
/// validation, which refuses an entry two apps declare.
#[must_use]
pub fn repository_app_for_file<'a>(
    applications: &'a [RepositoryApplication],
    mime_type: &str,
    extension: Option<&str>,
) -> Option<&'a RepositoryApplication> {
    applications
        .iter()
        .filter(|application| application.open_path && !application.unlisted)
        .filter_map(|application| {
            Some((application.file_claim(mime_type, extension)?, application))
        })
        .max_by_key(|(claim, _)| *claim)
        .map(|(_, application)| application)
}

/// Table-driven quad codec avoids per-byte branching on 61 MB backgrounds on the broker display
/// thread.
const BASE64_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
/// What a byte that is not in the alphabet decodes to. Four of these OR
/// together to the same value, so one test rejects a whole quad.
const BASE64_INVALID: u8 = 0xff;
const BASE64_VALUES: [u8; 256] = {
    let mut table = [BASE64_INVALID; 256];
    let mut index = 0;
    while index < BASE64_ALPHABET.len() {
        table[BASE64_ALPHABET[index] as usize] = index as u8;
        index += 1;
    }
    table
};

fn serialize_base64_bytes<S>(bytes: &[u8], serializer: S) -> std::result::Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    let mut encoded = Vec::with_capacity(bytes.len().div_ceil(3) * 4);
    let (quads, tail) = bytes.as_chunks::<3>();
    for chunk in quads {
        let value = u32::from(chunk[0]) << 16 | u32::from(chunk[1]) << 8 | u32::from(chunk[2]);
        encoded.extend_from_slice(&[
            BASE64_ALPHABET[(value >> 18) as usize & 63],
            BASE64_ALPHABET[(value >> 12) as usize & 63],
            BASE64_ALPHABET[(value >> 6) as usize & 63],
            BASE64_ALPHABET[value as usize & 63],
        ]);
    }
    if !tail.is_empty() {
        let value = u32::from(tail[0]) << 16 | u32::from(tail.get(1).copied().unwrap_or(0)) << 8;
        encoded.extend_from_slice(&[
            BASE64_ALPHABET[(value >> 18) as usize & 63],
            BASE64_ALPHABET[(value >> 12) as usize & 63],
            if tail.len() > 1 {
                BASE64_ALPHABET[(value >> 6) as usize & 63]
            } else {
                b'='
            },
            b'=',
        ]);
    }
    let encoded = String::from_utf8(encoded).expect("the base64 alphabet is ASCII");
    serializer.serialize_str(&encoded)
}

/// Visitor borrows parser text to avoid an ~82 MB temporary String allocation.
fn deserialize_base64_bytes<'de, D>(deserializer: D) -> std::result::Result<Vec<u8>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct Base64Text;
    impl serde::de::Visitor<'_> for Base64Text {
        type Value = Vec<u8>;
        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("base64 text")
        }
        fn visit_str<E: serde::de::Error>(self, value: &str) -> std::result::Result<Vec<u8>, E> {
            decode_base64(value).map_err(E::custom)
        }
    }
    deserializer.deserialize_str(Base64Text)
}

pub(super) fn serialize_base64_arc_bytes<S>(
    bytes: &Arc<[u8]>,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serialize_base64_bytes(bytes, serializer)
}

pub(super) fn deserialize_base64_arc_bytes<'de, D>(
    deserializer: D,
) -> std::result::Result<Arc<[u8]>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    deserialize_base64_bytes(deserializer).map(Arc::from)
}

/// Decodes base64 bytes into an `Arc<[u8]>` while rejecting inputs whose encoded
/// or decoded length exceeds `MAX_BYTES` before allocating.
pub(super) fn deserialize_bounded_base64_arc_bytes<'de, D, const MAX_BYTES: usize>(
    deserializer: D,
) -> std::result::Result<Arc<[u8]>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct BoundedBase64<const MAX: usize>;

    impl<const MAX: usize> serde::de::Visitor<'_> for BoundedBase64<MAX> {
        type Value = Arc<[u8]>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(formatter, "base64 text decoding to at most {MAX} bytes")
        }

        fn visit_str<E: serde::de::Error>(
            self,
            value: &str,
        ) -> std::result::Result<Self::Value, E> {
            let max_encoded = MAX.div_ceil(3).saturating_mul(4);
            if value.len() > max_encoded {
                return Err(E::custom(format!(
                    "base64 payload length {} exceeds limit for {MAX} bytes",
                    value.len()
                )));
            }
            let decoded = decode_base64(value).map_err(E::custom)?;
            if decoded.len() > MAX {
                return Err(E::custom(format!(
                    "decoded payload length {} exceeds {MAX} bytes",
                    decoded.len()
                )));
            }
            Ok(Arc::from(decoded))
        }
    }

    deserializer.deserialize_str(BoundedBase64::<MAX_BYTES>)
}

fn decode_base64(encoded: &str) -> Result<Vec<u8>> {
    let bytes = encoded.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        bail!("base64 data does not end on a four-byte boundary");
    }
    // Fallibly reserve so an oversize raster fails the decode instead of aborting the broker.
    let mut decoded = Vec::new();
    decoded
        .try_reserve_exact(bytes.len() / 4 * 3)
        .map_err(|_| anyhow::anyhow!("there is not enough memory to decode base64 data"))?;
    if bytes.is_empty() {
        return Ok(decoded);
    }
    // Only the final quad may carry padding, so every quad before it decodes
    // through the table with one rejection test and no branch per byte.
    let (whole, tail) = bytes.split_at(bytes.len() - 4);
    for chunk in whole.as_chunks::<4>().0 {
        let quad = [
            BASE64_VALUES[usize::from(chunk[0])],
            BASE64_VALUES[usize::from(chunk[1])],
            BASE64_VALUES[usize::from(chunk[2])],
            BASE64_VALUES[usize::from(chunk[3])],
        ];
        if quad[0] | quad[1] | quad[2] | quad[3] == BASE64_INVALID {
            if chunk.contains(&b'=') {
                bail!("base64 data contains invalid padding");
            }
            bail!("base64 data contains an invalid character");
        }
        let value = u32::from(quad[0]) << 18
            | u32::from(quad[1]) << 12
            | u32::from(quad[2]) << 6
            | u32::from(quad[3]);
        decoded.extend_from_slice(&[(value >> 16) as u8, (value >> 8) as u8, value as u8]);
    }
    let first = BASE64_VALUES[usize::from(tail[0])];
    let second = BASE64_VALUES[usize::from(tail[1])];
    if first == BASE64_INVALID || second == BASE64_INVALID {
        bail!("base64 data contains an invalid character");
    }
    let padding = match (tail[2], tail[3]) {
        (b'=', b'=') => 2,
        (third, b'=') if BASE64_VALUES[usize::from(third)] != BASE64_INVALID => 1,
        (third, fourth)
            if BASE64_VALUES[usize::from(third)] != BASE64_INVALID
                && BASE64_VALUES[usize::from(fourth)] != BASE64_INVALID =>
        {
            0
        }
        _ => bail!("base64 data contains invalid padding"),
    };
    let third = if padding == 2 {
        0
    } else {
        BASE64_VALUES[usize::from(tail[2])]
    };
    let fourth = if padding == 0 {
        BASE64_VALUES[usize::from(tail[3])]
    } else {
        0
    };
    // Reject non-canonical padding bits so wire-form identities stay unique.
    if (padding == 2 && second & 0x0f != 0) || (padding == 1 && third & 0x03 != 0) {
        bail!("base64 data is not in canonical form");
    }
    let value = u32::from(first) << 18
        | u32::from(second) << 12
        | u32::from(third) << 6
        | u32::from(fourth);
    decoded.push((value >> 16) as u8);
    if padding < 2 {
        decoded.push((value >> 8) as u8);
    }
    if padding == 0 {
        decoded.push(value as u8);
    }
    Ok(decoded)
}

#[must_use]
pub fn repository_catalog_identity(catalog: &RepositoryCatalog) -> String {
    let encoded = serde_json::to_vec(catalog).expect("a repository catalog always serializes");
    let mut digest = Sha256::new();
    digest.update(REPOSITORY_CATALOG_HASH_DOMAIN);
    digest.update(encoded);
    crate::digest::hex(digest.finalize())
}

pub fn validate_repository_catalog(catalog: &RepositoryCatalog) -> Result<()> {
    // Retain last-good installed catalogs with only fields their schema allows.
    if !matches!(catalog.schema, 7..=REPOSITORY_CATALOG_SCHEMA) {
        bail!(
            "repository app catalog schema {} is not {REPOSITORY_CATALOG_SCHEMA}",
            catalog.schema
        );
    }
    validate_build_identity(&catalog.build_id)?;
    if catalog.applications.len() > MAX_REPOSITORY_APPLICATIONS {
        bail!("repository app catalog contains too many applications");
    }
    let mut ids = std::collections::BTreeSet::new();
    let mut titles = std::collections::BTreeSet::new();
    let mut open_types = std::collections::BTreeSet::new();
    let mut open_extensions = std::collections::BTreeSet::new();
    let mut icon_bytes = 0_usize;
    for application in &catalog.applications {
        if let Some(repository) = &application.repository {
            ensure!(
                catalog.schema >= 8,
                "an older app catalog cannot declare source repositories"
            );
            ensure!(
                !repository.is_empty()
                    && repository.len() <= 64
                    && repository != "seeddesk"
                    && repository.as_bytes()[0].is_ascii_alphanumeric()
                    && repository.bytes().all(|byte| byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || b"._-".contains(&byte)),
                "repository app has an invalid source repository name"
            );
        }
        validate_identifier(&application.id, "repository application identifier")?;
        validate_identifier(&application.artifact, "repository application artifact")?;
        let expected_artifact = format!("app-{}", application.id);
        if application.artifact != expected_artifact {
            bail!(
                "repository application {:?} must use artifact {expected_artifact:?}",
                application.id
            );
        }
        if !ids.insert(application.id.as_str()) {
            bail!(
                "repository app catalog repeats application {:?}",
                application.id
            );
        }
        let folded = application.title.to_lowercase();
        if !titles.insert(folded) {
            bail!("repository app titles must be unique ignoring letter case");
        }
        validate_catalog_title(
            &application.title,
            MAX_REPOSITORY_APP_TITLE_BYTES,
            "repository app title",
        )?;
        validate_catalog_text(
            &application.description,
            MAX_REPOSITORY_APP_DESCRIPTION_BYTES,
            "repository app description",
        )?;
        if application.keywords.len() > MAX_REPOSITORY_APP_KEYWORDS {
            bail!("repository app declares too many search keywords");
        }
        let mut keywords = std::collections::BTreeSet::new();
        for keyword in &application.keywords {
            validate_catalog_text(
                keyword,
                MAX_REPOSITORY_APP_KEYWORD_BYTES,
                "repository app keyword",
            )?;
            if !keywords.insert(keyword.to_lowercase()) {
                bail!("repository app repeats a search keyword");
            }
        }
        if !application.locales.is_empty() && catalog.schema < 9 {
            bail!("an older repository app catalog cannot declare localized metadata");
        }
        for (language, locale) in &application.locales {
            if !admitted_language(catalog.schema, language) {
                bail!(
                    "repository app locale {language:?} is not a supported interface language tag"
                );
            }
            if let Some(title) = &locale.title {
                validate_catalog_title(
                    title,
                    MAX_REPOSITORY_APP_TITLE_BYTES,
                    "localized repository app title",
                )?;
            }
            if let Some(description) = &locale.description {
                validate_catalog_text(
                    description,
                    MAX_REPOSITORY_APP_DESCRIPTION_BYTES,
                    "localized repository app description",
                )?;
            }
            if locale.keywords.len() > MAX_REPOSITORY_APP_KEYWORDS {
                bail!("localized repository app declares too many search keywords");
            }
            let mut keywords = BTreeSet::new();
            for keyword in &locale.keywords {
                validate_catalog_text(
                    keyword,
                    MAX_REPOSITORY_APP_KEYWORD_BYTES,
                    "localized repository app keyword",
                )?;
                if !keywords.insert(keyword.to_lowercase()) {
                    bail!("localized repository app repeats a search keyword");
                }
            }
        }
        validate_repository_places(catalog.schema, &application.places)?;
        validate_repository_capabilities(catalog.schema, &application.capabilities)?;
        if !(MIN_REPOSITORY_APP_WIDTH..=MAX_REPOSITORY_APP_WIDTH).contains(&application.width)
            || !(MIN_REPOSITORY_APP_HEIGHT..=MAX_REPOSITORY_APP_HEIGHT)
                .contains(&application.height)
        {
            bail!("repository app window size is outside the catalog bounds");
        }
        if application.icon_png.len() > MAX_REPOSITORY_APP_ICON_BYTES {
            bail!("repository app icon exceeds its byte limit");
        }
        if !application.icon_png.is_empty()
            && !application.icon_png.starts_with(b"\x89PNG\r\n\x1a\n")
        {
            bail!("repository app icon is not a PNG image");
        }
        if application.open_types.len() > MAX_REPOSITORY_APP_OPEN_TYPES
            || application.open_extensions.len() > MAX_REPOSITORY_APP_OPEN_EXTENSIONS
            || !application
                .open_types
                .iter()
                .all(|value| valid_open_type(value))
            || !application
                .open_extensions
                .iter()
                .all(|value| valid_open_extension(value))
        {
            bail!("repository app declares file kinds the catalog does not admit");
        }
        if !application.open_path
            && !(application.open_types.is_empty() && application.open_extensions.is_empty())
        {
            bail!("repository app declares files it opens without accepting one");
        }
        for declared in &application.open_types {
            if !open_types.insert(declared.as_str()) {
                bail!("two repository apps declare that they open the file type {declared:?}");
            }
        }
        for declared in &application.open_extensions {
            if !open_extensions.insert(declared.as_str()) {
                bail!("two repository apps declare that they open the extension {declared:?}");
            }
        }
        icon_bytes = icon_bytes
            .checked_add(application.icon_png.len())
            .context("repository app icon byte count overflow")?;
        if icon_bytes > MAX_REPOSITORY_CATALOG_ICON_BYTES {
            bail!("repository app catalog icons exceed their aggregate byte limit");
        }
    }
    for language in REPOSITORY_APP_LANGUAGE_TAGS {
        let mut titles = BTreeSet::new();
        for application in &catalog.applications {
            if !titles.insert(application.display_title(language).to_lowercase()) {
                bail!("repository app display titles for {language:?} must be unique ignoring letter case");
            }
        }
    }
    Ok(())
}

/// A title is text that also holds no character that draws nothing or changes
/// how the text around it reads, so no app's name in Start can pass for
/// another's.
fn validate_catalog_title(value: &str, maximum: usize, label: &str) -> Result<()> {
    validate_catalog_text(value, maximum, label)?;
    if value.chars().any(super::invisible_text::is_invisible) {
        bail!("{label} holds an invisible character or one that changes the direction of the text");
    }
    Ok(())
}

fn validate_catalog_text(value: &str, maximum: usize, label: &str) -> Result<()> {
    if value.is_empty()
        || value.trim() != value
        || value.len() > maximum
        || value
            .chars()
            .any(|character| character.is_control() || character == '\u{7f}')
    {
        bail!("{label} is empty, oversized, or not one printable line");
    }
    Ok(())
}

#[must_use]
pub fn repository_application_specs(
    catalog: &RepositoryCatalog,
    environment: &BTreeMap<String, ApplicationValue>,
    launcher: Option<&ApplicationLauncher>,
) -> Vec<ApplicationSpec> {
    catalog
        .applications
        .iter()
        .map(|application| repository_application_spec(application, environment, launcher))
        .collect()
}

/// Derives the broker registry entry from a catalog app; shared publicly so generation policy
/// validates path-bearing launches against the exact same contract without a second recipe.
#[must_use]
pub fn repository_application_spec(
    application: &RepositoryApplication,
    environment: &BTreeMap<String, ApplicationValue>,
    launcher: Option<&ApplicationLauncher>,
) -> ApplicationSpec {
    repository_application_spec_with_launcher(application, environment, launcher)
}

/// Compose a catalog app with the accepted generation's optional launcher.
/// The payload, arguments and background half retain the catalog contract;
/// the launcher only adds the accepted literal prelude before that payload.
#[must_use]
pub fn repository_application_spec_with_launcher(
    application: &RepositoryApplication,
    environment: &BTreeMap<String, ApplicationValue>,
    launcher: Option<&ApplicationLauncher>,
) -> ApplicationSpec {
    ApplicationSpec {
        launcher: launcher.cloned(),
        id: application.id.clone(),
        source: ApplicationSource::Bundled {
            artifact: application.artifact.clone(),
        },
        arguments: application
            .open_path
            .then(|| ApplicationValue::OptionalLaunchParameter {
                name: REPOSITORY_APP_OPEN_PATH_PARAMETER.to_owned(),
                prefix: String::new(),
                suffix: String::new(),
            })
            .into_iter()
            .chain(
                application
                    .command_argv
                    .then(|| ApplicationValue::OptionalLaunchParameter {
                        name: REPOSITORY_APP_COMMAND_ARGV_PARAMETER.to_owned(),
                        prefix: REPOSITORY_APP_COMMAND_ARGV_PREFIX.to_owned(),
                        suffix: String::new(),
                    }),
            )
            .collect(),
        working_directory: ApplicationWorkingDirectory::SessionHome,
        environment: environment.clone(),
        display_server: if application.xwayland {
            ApplicationDisplayServer::XWayland
        } else {
            ApplicationDisplayServer::Wayland
        },
        background: application.background.then(|| {
            vec![ApplicationValue::Literal {
                text: REPOSITORY_APP_BACKGROUND_ARGUMENT.to_owned(),
            }]
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_protocol::state::state;

    /// Uses two generation-owned keys to test multi-entry forwarding; broker-owned session identity
    /// keys are omitted because `validate_application_registry` rejects them.
    fn repository_environment() -> BTreeMap<String, ApplicationValue> {
        BTreeMap::from([
            (
                "GTK_THEME".to_owned(),
                ApplicationValue::Literal {
                    text: "Adwaita:dark".to_owned(),
                },
            ),
            (
                "QT_QPA_PLATFORMTHEME".to_owned(),
                ApplicationValue::Literal {
                    text: "gtk3".to_owned(),
                },
            ),
        ])
    }

    fn repository_catalog() -> RepositoryCatalog {
        RepositoryCatalog {
            schema: REPOSITORY_CATALOG_SCHEMA,
            build_id: "0123456789abcdef".to_owned(),
            applications: vec![RepositoryApplication {
                id: "focus-timer".to_owned(),
                repository: None,
                title: "Focus Timer".to_owned(),
                description: "Keep one interval in view".to_owned(),
                keywords: vec!["pomodoro".to_owned(), "clock".to_owned()],
                locales: Default::default(),
                artifact: "app-focus-timer".to_owned(),
                icon_png: b"\x89PNG\r\n\x1a\nopaque-test-payload".to_vec(),
                width: 480,
                height: 360,
                background: false,
                open_path: false,
                command_argv: false,
                xwayland: false,
                type_ahead: false,
                noninteractive: false,
                unlisted: false,
                open_types: Vec::new(),
                open_extensions: Vec::new(),
                places: Vec::new(),
                capabilities: AppCapabilities::default(),
            }],
        }
    }

    fn place(section: &str, title: &str) -> RepositoryPlace {
        RepositoryPlace {
            section: section.to_owned(),
            title: title.to_owned(),
            keywords: Vec::new(),
            locales: BTreeMap::new(),
        }
    }

    fn app_locale(title: &str) -> RepositoryApplicationLocale {
        RepositoryApplicationLocale {
            title: Some(title.into()),
            ..Default::default()
        }
    }

    fn place_locale(title: &str, keywords: &[&str]) -> RepositoryPlaceLocale {
        RepositoryPlaceLocale {
            title: Some(title.into()),
            keywords: keywords.iter().map(|value| (*value).into()).collect(),
        }
    }

    fn hid(vendor: u16, product: u16) -> HidDeviceCapability {
        HidDeviceCapability { vendor, product }
    }

    #[track_caller]
    fn roundtrip_bytes(catalog: &RepositoryCatalog) -> RepositoryCatalog {
        let encoded = serde_json::to_vec(catalog).unwrap();
        serde_json::from_slice(&encoded).unwrap()
    }

    #[track_caller]
    fn generate_catalog_document(apps: &[(&str, &str)]) -> serde_json::Value {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        // Generation validates the checkout's license and protocol policy too.
        std::fs::copy(source.join("LICENSE"), root.join("LICENSE")).unwrap();
        seeddesk_atomic_file::write(root.join("Cargo.toml"), "[workspace]\nmembers = []\n")
            .unwrap();
        std::fs::create_dir_all(root.join("protocols")).unwrap();
        std::fs::copy(
            source.join("protocols/seeddesk-window-menu-v1.xml"),
            root.join("protocols/seeddesk-window-menu-v1.xml"),
        )
        .unwrap();
        for (id, manifest) in apps {
            let app = root.join("apps").join(id);
            std::fs::create_dir_all(&app).unwrap();
            let cargo_toml = format!(
                "[package]\nname = '{id}'\nversion = '0.1.0'\nedition = '2021'\nlicense = 'MIT'\n[workspace]\n"
            );
            for (name, text) in [
                ("seeddesk-app.toml", *manifest),
                ("Cargo.toml", cargo_toml.as_str()),
                ("Cargo.lock", "version = 3\n"),
                ("Makefile", "build:\n\ttrue\ntest-all: build\n\ttrue\n"),
            ] {
                seeddesk_atomic_file::write(app.join(name), text).unwrap();
            }
        }
        let output = std::process::Command::new("python3")
            .arg("-B")
            .arg(source.join("scripts/app_catalog.py"))
            .args(["generate", "--root"])
            .arg(root)
            .arg("--target-directory")
            .arg(root.join("target"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        // The ordinary compile-input path omits the build, as the executable
        // adds its own identity when answering. Supply that identity here.
        let mut document: serde_json::Value = serde_json::from_slice(
            &std::fs::read(root.join("target/seeddesk-app-catalog/catalog.json")).unwrap(),
        )
        .unwrap();
        document["build_id"] = "test-build".into();
        document
    }

    #[test]
    fn catalog_locales_places_and_invisible_characters() {
        for title in [
            "Focus\u{200b}Timer",
            "Focus Timer\u{202e}",
            "Focus\u{a0}Timer",
            "Focus\u{2029}Timer",
            "Focus\u{2067}Timer\u{2069}",
        ] {
            let mut own = repository_catalog();
            own.applications[0].title = title.to_owned();
            let mut localized = repository_catalog();
            localized.applications[0]
                .locales
                .insert("de".into(), app_locale(title));
            let mut placed = repository_catalog();
            placed.applications[0].places = vec![place("inbox", title)];
            let mut placed_localized = repository_catalog();
            let mut inbox = place("inbox", "Inbox");
            inbox.locales.insert("de".into(), place_locale(title, &[]));
            placed_localized.applications[0].places = vec![inbox];
            for catalog in [own, localized, placed, placed_localized] {
                assert!(
                    validate_repository_catalog(&catalog)
                        .unwrap_err()
                        .to_string()
                        .contains("invisible character"),
                    "{title:?}"
                );
            }
        }

        let mut added = repository_catalog();
        let mut keyboard = place("keyboard", "Keyboard layouts");
        keyboard
            .locales
            .insert("pt_BR".into(), place_locale("Layouts de teclado", &[]));
        added.applications[0].places = vec![keyboard];
        added.applications[0]
            .locales
            .insert("ja".into(), app_locale("集中タイマー"));
        validate_repository_catalog(&added).unwrap();
        assert_eq!(added.applications[0].display_title("ja"), "集中タイマー");
        assert_eq!(
            added.applications[0].places[0].display_title("pt_BR"),
            "Layouts de teclado"
        );
        let mut older = added.clone();
        older.schema = 10;
        assert!(validate_repository_catalog(&older).is_err());
        older.applications[0].locales.remove("ja");
        assert!(validate_repository_catalog(&older).is_err());
        older.applications[0].places[0].locales.remove("pt_BR");
        validate_repository_catalog(&older).unwrap();
        added.applications[0]
            .locales
            .insert("pt-BR".into(), RepositoryApplicationLocale::default());
        assert!(validate_repository_catalog(&added).is_err());

        let mut catalog = repository_catalog();
        let mut kb = place("keyboard", "Keyboard layouts");
        kb.keywords = vec!["typing".into(), "layout".into()];
        kb.locales
            .insert("de".into(), place_locale("Tastaturbelegungen", &["Tippen"]));
        catalog.applications[0].places = vec![kb, place("desktop-shortcuts", "Shortcuts")];
        validate_repository_catalog(&catalog).unwrap();
        let decoded: RepositoryCatalog =
            serde_json::from_value(serde_json::to_value(&catalog).unwrap()).unwrap();
        assert_eq!(decoded, catalog);
        let first = &decoded.applications[0].places[0];
        assert_eq!(
            (first.display_title("de"), first.display_title("en")),
            ("Tastaturbelegungen", "Keyboard layouts")
        );
        assert!(
            first.search_text("de").contains("tippen")
                && first.search_text("de").contains("typing")
        );
        assert!(!first.search_text("en").contains("tippen"));
        assert!(
            serde_json::to_value(repository_catalog()).unwrap()["applications"][0]
                .get("places")
                .is_none()
        );

        let mut s10 = catalog.clone();
        s10.schema = 10;
        validate_repository_catalog(&s10).unwrap();
        s10.schema = 9;
        assert!(validate_repository_catalog(&s10).is_err());
        s10.applications[0].places.clear();
        validate_repository_catalog(&s10).unwrap();

        let refused: [fn(&mut Vec<RepositoryPlace>); 11] = [
            |p| p[1].section = "keyboard".into(),
            |p| p[1].section = String::new(),
            |p| p[1].section = "Keyboard".into(),
            |p| p[1].section = "a/b".into(),
            |p| p[1].section = "a".repeat(65),
            |p| p[1].title = String::new(),
            |p| p[1].title = "x".repeat(121),
            |p| p[1].keywords = vec!["a".into(), "A".into()],
            |p| p[1].keywords = (0..17).map(|i| format!("w{i}")).collect(),
            |p| {
                p[1].locales
                    .insert("de-DE".into(), RepositoryPlaceLocale::default());
            },
            |p| {
                p[1].locales.insert("de".into(), place_locale(" Kurz", &[]));
            },
        ];
        for (index, change) in refused.iter().enumerate() {
            let mut odd = catalog.clone();
            change(&mut odd.applications[0].places);
            assert!(validate_repository_catalog(&odd).is_err(), "case {index}");
        }
        let mut doc = serde_json::to_value(&catalog).unwrap();
        doc["applications"][0]["places"][0]["icon"] = "x".into();
        assert!(serde_json::from_value::<RepositoryCatalog>(doc).is_err());

        for count in [33, 257, 1025] {
            let mut big = repository_catalog();
            big.applications[0].places = (0..count)
                .map(|i| place(&format!("p{i}"), &format!("Place {i}")))
                .collect();
            validate_repository_catalog(&big).unwrap();
            let round = roundtrip_bytes(&big);
            assert_eq!(round, big);
            let mut dup = round.clone();
            dup.applications[0].places.last_mut().unwrap().section = "p0".into();
            assert!(validate_repository_catalog(&dup).is_err());
            let mut long = round;
            long.applications[0].places.last_mut().unwrap().title = "x".repeat(121);
            assert!(validate_repository_catalog(&long).is_err());
        }

        let base = repository_catalog();
        for locale in [
            serde_json::json!({"de-DE": {"title": "Zeitmesser"}}),
            serde_json::json!({"pt-BR": {"title": "Cronômetro"}}),
            serde_json::json!({"de": {"title": ""}}),
            serde_json::json!({"de": {"title": " Uhr"}}),
            serde_json::json!({"de": {"title": "Uhr\n"}}),
            serde_json::json!({"de": {"title": "Uhr\u{85}"}}),
            serde_json::json!({"de": {"title": "ä".repeat(61)}}),
            serde_json::json!({"de": {"description": "x".repeat(4097)}}),
            serde_json::json!({"de": {"keywords": ["Uhr", "UHR"]}}),
            serde_json::json!({"de": {"keywords": ["ä".repeat(33)]}}),
            serde_json::json!({"de": {"keywords": (0..17).map(|i| format!("word{i}")).collect::<Vec<_>>()}}),
        ] {
            let mut doc = serde_json::to_value(&base).unwrap();
            doc["applications"][0]["locales"] = locale;
            let cat: RepositoryCatalog = serde_json::from_value(doc).unwrap();
            assert!(validate_repository_catalog(&cat).is_err());
        }
        for bad in [
            serde_json::json!({"de": {"binary": "other"}}),
            serde_json::json!({"de": {"title": null}}),
        ] {
            let mut doc = serde_json::to_value(&base).unwrap();
            doc["applications"][0]["locales"] = bad;
            assert!(serde_json::from_value::<RepositoryCatalog>(doc).is_err());
        }
        let mut dup_title = base;
        dup_title
            .applications
            .push(declaring("zeitmesser", &[], &[]));
        dup_title.applications[0]
            .locales
            .insert("de".into(), app_locale("Zeitmesser"));
        assert!(validate_repository_catalog(&dup_title).is_err());
        dup_title.applications[1]
            .locales
            .insert("de".into(), app_locale("Andere Uhr"));
        validate_repository_catalog(&dup_title).unwrap();
    }

    fn declaring(id: &str, types: &[&str], extensions: &[&str]) -> RepositoryApplication {
        let mut application = repository_catalog().applications.remove(0);
        application.id = id.to_owned();
        application.title = id.to_owned();
        application.artifact = format!("app-{id}");
        application.open_path = true;
        application.open_types = types.iter().map(|value| (*value).to_owned()).collect();
        application.open_extensions = extensions.iter().map(|value| (*value).to_owned()).collect();
        application
    }

    #[test]
    fn generated_catalog_locales_and_capabilities_round_trip_with_python() {
        let app_manifest = |id: &str, title: &str, extra: &str| {
            format!(
                "schema = 1\nid = '{id}'\ntitle = '{title}'\ndescription = 'Fixture app'\n\
                 keywords = ['fixture']\nbinary = '{id}'\nwidth = 640\nheight = 480\n{extra}"
            )
        };
        let alpha = app_manifest("alpha-offline", "Alpha Offline", "");
        let beta = app_manifest(
            "beta-capable",
            "Beta Capable",
            "[capabilities]\n\
             network = { domains = [\"cdn.example.org\", \"api.example.org\"] }\n\
             midi = true\n\
             hid = [{ vendor = 0x1234, product = 0x5678 }, { vendor = 0x046d, product = 0xc52b }]\n\
             mutator_attention = true\n\
             keyring = true\n\
             app_ipc = [\"sync-bus\", \"alerts\"]\n\
             host_access = false\n",
        );
        let focus = "schema = 1\nid = 'focus-timer'\ntitle = 'Focus Timer'\n\
             description = 'Keep one interval in view'\nkeywords = ['pomodoro']\n\
             binary = 'focus-timer'\nwidth = 640\nheight = 480\n\
             [locales.de]\ntitle = 'Zeitmesser'\ndescription = 'Eine Zeitspanne im Blick'\n\
             keywords = ['Uhr', 'Arbeitszeit']\n[locales.en]\nkeywords = ['interval']\n";
        let document = generate_catalog_document(&[
            ("alpha-offline", &alpha),
            ("beta-capable", &beta),
            ("focus-timer", focus),
        ]);
        assert!(document["applications"][0].get("capabilities").is_none());
        let expected_python_caps = document["applications"][1]["capabilities"].clone();

        let full_catalog: RepositoryCatalog = serde_json::from_value(document).unwrap();
        validate_repository_catalog(&full_catalog).unwrap();
        assert!(full_catalog.applications[0].capabilities.is_default());
        assert_eq!(
            full_catalog.applications[1].capabilities,
            AppCapabilities {
                network: NetworkCapability::Domains {
                    domains: vec!["api.example.org".into(), "cdn.example.org".into()]
                },
                midi: true,
                hid: vec![hid(0x046d, 0xc52b), hid(0x1234, 0x5678)],
                mutator_attention: true,
                keyring: true,
                app_ipc: vec!["alerts".into(), "sync-bus".into()],
                ..AppCapabilities::default()
            }
        );
        assert_eq!(
            serde_json::to_value(&full_catalog).unwrap()["applications"][1]["capabilities"],
            expected_python_caps
        );

        let catalog = RepositoryCatalog {
            applications: vec![full_catalog.applications[2].clone()],
            ..full_catalog
        };
        let app = &catalog.applications[0];
        assert_eq!(app.title, "Focus Timer");
        assert_eq!(app.display_title("de"), "Zeitmesser");
        assert_eq!(app.display_description("de"), "Eine Zeitspanne im Blick");
        for language in ["en", "fr", "de-DE"] {
            assert_eq!(app.display_title(language), app.title);
            assert_eq!(app.display_description(language), app.description);
        }
        for alias in [
            "focus timer",
            "pomodoro",
            "focus-timer",
            "zeitmesser",
            "zeitspanne",
            "uhr",
        ] {
            assert!(app.search_text("de").contains(alias), "{alias}");
        }
        assert!(
            !app.search_text("en").contains("uhr") && app.search_text("en").contains("interval")
        );

        let mut canonical = app.clone();
        canonical.locales.clear();
        let mut partial = app.clone();
        partial.locales.get_mut("de").unwrap().title = None;
        assert_eq!(partial.display_title("de"), app.title);
        assert_eq!(
            partial.display_description("de"),
            "Eine Zeitspanne im Blick"
        );
        partial.locales.get_mut("de").unwrap().title = Some("Zeitmesser".into());
        partial.locales.get_mut("de").unwrap().description = None;
        assert_eq!(partial.display_title("de"), "Zeitmesser");
        assert_eq!(partial.display_description("de"), app.description);
        assert_eq!(
            repository_application_spec(app, &BTreeMap::new(), None),
            repository_application_spec(&canonical, &BTreeMap::new(), None)
        );
        assert_eq!(
            app.file_claim("text/plain", None),
            canonical.file_claim("text/plain", None)
        );

        let mut combined = catalog.clone();
        combined.applications[0].repository = Some("our-apps".into());
        validate_repository_catalog(&combined).unwrap();
        let decoded = roundtrip_bytes(&combined);
        assert_eq!(
            decoded.applications[0].repository.as_deref(),
            Some("our-apps")
        );
        assert_eq!(decoded.applications[0].display_title("de"), "Zeitmesser");
        combined.schema = 8;
        assert!(validate_repository_catalog(&combined).is_err());
        combined.applications[0].locales.clear();
        validate_repository_catalog(&combined).unwrap();
        let decoded = roundtrip_bytes(&combined);
        assert_eq!(
            decoded.applications[0].repository.as_deref(),
            Some("our-apps")
        );
        assert_eq!(decoded.applications[0].display_title("de"), "Focus Timer");
        combined.schema = 7;
        assert!(validate_repository_catalog(&combined).is_err());

        let mut legacy = catalog;
        legacy.schema = 7;
        assert!(validate_repository_catalog(&legacy).is_err());
        legacy.applications[0].locales.clear();
        validate_repository_catalog(&legacy).unwrap();
        let doc = serde_json::to_value(&legacy).unwrap();
        assert!(doc["applications"][0].get("locales").is_none());
        assert_eq!(
            serde_json::from_value::<RepositoryCatalog>(doc)
                .unwrap()
                .applications[0]
                .display_title("de"),
            "Focus Timer"
        );
    }

    #[test]
    fn catalog_file_claims_sources_base64_and_collisions() {
        let mut catalog = repository_catalog();
        catalog.applications = vec![
            declaring("text-editor", &["text/*", "application/*+json"], &[]),
            declaring("picture-editor", &["image/png"], &["pic"]),
            declaring("media-editor", &["image/*"], &[]),
        ];
        validate_repository_catalog(&catalog).unwrap();
        for mutate in [
            |c: &mut RepositoryCatalog| c.applications[2].open_types = vec!["image/png".to_owned()],
            |c: &mut RepositoryCatalog| c.applications[0].open_extensions = vec!["pic".to_owned()],
            |c: &mut RepositoryCatalog| c.applications[1].open_path = false,
        ] {
            let mut odd = catalog.clone();
            mutate(&mut odd);
            assert!(validate_repository_catalog(&odd).is_err());
        }
        for refused in [
            "text",
            "*/*",
            "Text/plain",
            "image/*+",
            "image/*+a+b",
            "image/ png",
        ] {
            let mut odd = catalog.clone();
            odd.applications[1].open_types = vec![refused.to_owned()];
            assert!(validate_repository_catalog(&odd).is_err(), "{refused}");
        }
        for refused in ["", ".pic", "PIC", "a/b", &"a".repeat(17)] {
            let mut odd = catalog.clone();
            odd.applications[1].open_extensions = vec![refused.to_owned()];
            assert!(validate_repository_catalog(&odd).is_err(), "{refused:?}");
        }
        for (mime, ext, expected) in [
            ("text/plain", None, Some("text-editor")),
            ("application/ld+json", None, Some("text-editor")),
            ("application/json", None, None),
            ("IMAGE/PNG", None, Some("picture-editor")),
            ("image/gif", None, Some("media-editor")),
            (
                "application/octet-stream",
                Some("PIC"),
                Some("picture-editor"),
            ),
            ("text/plain", Some("pic"), Some("picture-editor")),
            ("application/octet-stream", Some("bin"), None),
        ] {
            assert_eq!(
                repository_app_for_file(&catalog.applications, mime, ext).map(|a| a.id.as_str()),
                expected
            );
        }
        let mut unlisted = catalog;
        unlisted.applications[1].unlisted = true;
        assert_eq!(
            repository_app_for_file(&unlisted.applications, "image/png", None)
                .map(|a| a.id.as_str()),
            Some("media-editor")
        );

        let mut src = repository_catalog();
        src.applications[0].repository = Some("our-apps_2.example".to_owned());
        validate_repository_catalog(&src).unwrap();
        assert_eq!(roundtrip_bytes(&src), src);
        for bad in ["", "seeddesk", "../apps", "UPPER", "_apps", "apps/other"] {
            src.applications[0].repository = Some(bad.to_owned());
            assert!(validate_repository_catalog(&src).is_err(), "{bad}");
        }
        src.schema = 7;
        src.applications[0].repository = None;
        validate_repository_catalog(&src).unwrap();
        assert!(serde_json::to_value(&src).unwrap()["applications"][0]
            .get("repository")
            .is_none());
        assert_eq!(roundtrip_bytes(&src).applications[0].repository, None);
        src.applications[0].repository = Some("our-apps".to_owned());
        assert!(validate_repository_catalog(&src).is_err());

        let base = repository_catalog();
        let decoded: RepositoryCatalog =
            serde_json::from_str(&serde_json::to_string(&base).unwrap()).unwrap();
        assert_eq!(
            (&decoded, repository_catalog_identity(&decoded)),
            (&base, repository_catalog_identity(&base))
        );
        validate_repository_catalog(&decoded).unwrap();
        assert_eq!(decode_base64("AP8Q").unwrap(), [0, 255, 16]);
        assert!(decode_base64("AB==").is_err());

        let mut dup = repository_catalog();
        dup.applications.push(dup.applications[0].clone());
        assert!(
            format!("{:#}", validate_repository_catalog(&dup).unwrap_err())
                .contains("repeats application")
        );

        let mut aliased = repository_catalog();
        aliased.applications[0].artifact = "app-catalog".to_owned();
        assert!(
            format!("{:#}", validate_repository_catalog(&aliased).unwrap_err())
                .contains("must use artifact \"app-focus-timer\"")
        );

        fn reference(bytes: &[u8]) -> String {
            let mut encoded = String::new();
            for chunk in bytes.chunks(3) {
                let (first, second, third) = (
                    chunk[0],
                    chunk.get(1).copied().unwrap_or(0),
                    chunk.get(2).copied().unwrap_or(0),
                );
                encoded.push(char::from(BASE64_ALPHABET[usize::from(first >> 2)]));
                encoded.push(char::from(
                    BASE64_ALPHABET[usize::from((first & 0x03) << 4 | second >> 4)],
                ));
                encoded.push(if chunk.len() > 1 {
                    char::from(BASE64_ALPHABET[usize::from((second & 0x0f) << 2 | third >> 6)])
                } else {
                    '='
                });
                encoded.push(if chunk.len() > 2 {
                    char::from(BASE64_ALPHABET[usize::from(third & 0x3f)])
                } else {
                    '='
                });
            }
            encoded
        }
        #[derive(Serialize)]
        struct Icon(#[serde(serialize_with = "serialize_base64_bytes")] Vec<u8>);
        let mut bytes = Vec::new();
        for length in 0..=64_usize {
            let enc = serde_json::to_value(Icon(bytes.clone())).unwrap();
            let s = enc.as_str().unwrap();
            assert_eq!(s, reference(&bytes), "length {length}");
            assert_eq!(decode_base64(s).unwrap(), bytes, "length {length}");
            bytes.push(length.wrapping_mul(2_654_435_761) as u8);
        }
        for rejected in [
            "A", "AB", "ABC", "ABCDE", "A@CD", "AB=DABCD", "ABCD=BCD", "AB=D", "AB==ABCD", "Ab==",
            "AAB=", "====",
        ] {
            assert!(decode_base64(rejected).is_err(), "{rejected:?}");
        }
        assert_eq!(decode_base64("").unwrap(), Vec::<u8>::new());
        assert_eq!(decode_base64("AA==").unwrap(), [0]);
        assert_eq!(decode_base64("AAA=").unwrap(), [0, 0]);
    }

    #[test]
    fn catalog_application_specs_launchers_parameters_and_migration() {
        let environment = repository_environment();
        let catalog = repository_catalog();
        let specs = repository_application_specs(&catalog, &environment, None);
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].id, "focus-timer");
        assert_eq!(
            specs[0].source,
            ApplicationSource::Bundled {
                artifact: "app-focus-timer".to_owned()
            }
        );
        assert!(specs[0].arguments.is_empty());
        assert_eq!(
            specs[0].working_directory,
            ApplicationWorkingDirectory::SessionHome
        );
        assert_eq!(specs[0].environment, environment);
        assert_eq!(specs[0].background, None);

        let mut all_opts = repository_catalog();
        let app = &mut all_opts.applications[0];
        (
            app.open_path,
            app.command_argv,
            app.background,
            app.xwayland,
        ) = (true, true, true, true);
        let launcher = ApplicationLauncher {
            source: ApplicationSource::Bundled {
                artifact: "accepted-launcher".into(),
            },
            arguments: vec!["--session-bus".into(), "--".into()],
        };
        let unwrapped = repository_application_spec(app, &environment, None);
        assert_eq!(
            repository_application_spec_with_launcher(app, &environment, None),
            unwrapped
        );
        assert!(unwrapped.launcher.is_none());
        let wrapped = repository_application_spec(app, &environment, Some(&launcher));
        assert_eq!(wrapped.launch_source(), &launcher.source);
        let mut expected = unwrapped;
        expected.launcher = Some(launcher);
        assert_eq!(wrapped, expected);

        let mut open_path_cat = repository_catalog();
        open_path_cat.applications[0].open_path = true;
        let open_specs = repository_application_specs(&open_path_cat, &environment, None);
        assert_eq!(
            open_specs[0].arguments,
            vec![ApplicationValue::OptionalLaunchParameter {
                name: REPOSITORY_APP_OPEN_PATH_PARAMETER.to_owned(),
                prefix: String::new(),
                suffix: String::new()
            }]
        );
        validate_launch_parameters(&open_specs[0], &BTreeMap::new()).unwrap();
        validate_launch_parameters(
            &open_specs[0],
            &BTreeMap::from([(
                REPOSITORY_APP_OPEN_PATH_PARAMETER.to_owned(),
                b"/home/person/notes.txt".to_vec(),
            )]),
        )
        .unwrap();

        let mut argv_cat = repository_catalog();
        argv_cat.applications[0].command_argv = true;
        argv_cat.applications[0].xwayland = true;
        let argv_specs = repository_application_specs(&argv_cat, &environment, None);
        assert_eq!(
            argv_specs[0].arguments,
            vec![ApplicationValue::OptionalLaunchParameter {
                name: REPOSITORY_APP_COMMAND_ARGV_PARAMETER.to_owned(),
                prefix: REPOSITORY_APP_COMMAND_ARGV_PREFIX.to_owned(),
                suffix: String::new()
            }]
        );
        assert_eq!(
            argv_specs[0].display_server,
            ApplicationDisplayServer::XWayland
        );
        validate_launch_parameters(
            &argv_specs[0],
            &BTreeMap::from([(
                REPOSITORY_APP_COMMAND_ARGV_PARAMETER.to_owned(),
                br#"["/usr/bin/printf","one argument","$HOME"]"#.to_vec(),
            )]),
        )
        .unwrap();

        let mut bg_cat = repository_catalog();
        bg_cat.applications[0].background = true;
        let bg_specs = repository_application_specs(&bg_cat, &environment, None);
        assert!(bg_specs[0].arguments.is_empty());
        assert_eq!(
            bg_specs[0].background,
            Some(vec![ApplicationValue::Literal {
                text: REPOSITORY_APP_BACKGROUND_ARGUMENT.to_owned()
            }])
        );
        validate_application_registry(&bg_specs).unwrap();

        let mut before = state();
        before.repository_catalog_id = "old-catalog".to_owned();
        let mut after = before.clone();
        after.repository_catalog_id = "new-catalog".to_owned();
        assert!(
            format!("{:#}", validate_migration(&before, &after).unwrap_err())
                .contains("broker-owned repository app catalog")
        );
    }

    #[test]
    fn capabilities_are_validated_round_tripped_and_admitted_from_schema_twelve() {
        let base = repository_catalog();
        assert!(base.applications[0].capabilities.is_default());
        assert!(serde_json::to_value(&base).unwrap()["applications"][0]
            .get("capabilities")
            .is_none());
        validate_repository_catalog(&base).unwrap();
        let mut schema_eleven = base.clone();
        schema_eleven.schema = 11;
        validate_repository_catalog(&schema_eleven).unwrap();

        let mut full = base.clone();
        full.applications[0].capabilities = AppCapabilities {
            network: NetworkCapability::Domains {
                domains: vec!["api.example.org".into(), "sub-1.test2.example".into()],
            },
            midi: true,
            hid: vec![hid(0x046d, 0xc52b), hid(0x1234, 0x5678)],
            mutator_attention: true,
            keyring: true,
            app_ipc: vec!["a".into(), "notes-sync".into()],
            host_access: true,
            ..AppCapabilities::default()
        };
        validate_repository_catalog(&full).unwrap();
        let encoded = serde_json::to_value(&full).unwrap();
        assert_eq!(
            encoded["applications"][0]["capabilities"],
            serde_json::json!({
                "network": {"mode": "domains", "domains": ["api.example.org", "sub-1.test2.example"]},
                "midi": true,
                "hid": [{"vendor": 0x046d, "product": 0xc52b}, {"vendor": 0x1234, "product": 0x5678}],
                "mutator_attention": true,
                "keyring": true,
                "app_ipc": ["a", "notes-sync"],
                "host_access": true
            })
        );
        assert_eq!(
            serde_json::from_value::<RepositoryCatalog>(encoded).unwrap(),
            full
        );

        let mut internet = base.clone();
        internet.applications[0].capabilities.network = NetworkCapability::Internet;
        validate_repository_catalog(&internet).unwrap();
        assert_eq!(
            serde_json::to_value(&internet).unwrap()["applications"][0]["capabilities"],
            serde_json::json!({"network": {"mode": "internet"}, "midi": false, "mutator_attention": false, "keyring": false, "host_access": false})
        );

        let mut older = full;
        older.schema = 11;
        assert!(validate_repository_catalog(&older).is_err());
        older.applications[0].capabilities = AppCapabilities::default();
        validate_repository_catalog(&older).unwrap();

        for bad_caps in [
            serde_json::json!({"background": true}),
            serde_json::json!({"network": {"mode": "none", "domains": []}}),
            serde_json::json!({"network": {"mode": "internet", "extra": true}}),
            serde_json::json!({"network": {"mode": "domains", "domains": ["api.example.org"], "extra": 1}}),
            serde_json::json!({"network": {"mode": "other"}}),
            serde_json::json!({"hid": [{"vendor": 1, "product": 2, "extra": 3}]}),
        ] {
            let mut document = serde_json::to_value(&base).unwrap();
            document["applications"][0]["capabilities"] = bad_caps.clone();
            assert!(
                serde_json::from_value::<RepositoryCatalog>(document).is_err(),
                "{bad_caps}"
            );
        }

        let max_label = "a".repeat(63);
        let max_domain = format!("{max_label}.{max_label}.{max_label}.{}", "b".repeat(61));
        assert_eq!(max_domain.len(), MAX_CAPABILITY_NETWORK_DOMAIN_BYTES);
        for ok in [
            "a.b",
            "host1.example",
            "123.example",
            "xn--bcher-kva.example",
            &max_domain,
        ] {
            assert!(valid_capability_network_domain(ok), "{ok}");
        }
        let too_long_label = format!("{}.example", "a".repeat(64));
        let too_long_domain = format!("{max_label}.{max_label}.{max_label}.{}", "b".repeat(62));
        assert_eq!(
            too_long_domain.len(),
            MAX_CAPABILITY_NETWORK_DOMAIN_BYTES + 1
        );
        for bad in [
            "",
            "localhost",
            "Example.org",
            "127.0.0.1",
            "192.168.1.1",
            "127.1",
            "0177.0.0.1",
            "0x7f.0.0.1",
            "127.0.0.0x1",
            "foo.123",
            "::1",
            "[::1]",
            "*.example.org",
            "https://example.org",
            "example.org:443",
            "example.org/path",
            ".example.org",
            "example.org.",
            "a..example.org",
            "-a.example.org",
            "a-.example.org",
            &too_long_label,
            &too_long_domain,
        ] {
            assert!(!valid_capability_network_domain(bad), "{bad}");
            let mut odd = base.clone();
            odd.applications[0].capabilities.network = NetworkCapability::Domains {
                domains: vec![bad.to_owned()],
            };
            assert!(validate_repository_catalog(&odd).is_err(), "{bad}");
        }
        for domains in [
            vec![],
            vec!["api.example.org".into(), "api.example.org".into()],
            (0..=MAX_CAPABILITY_NETWORK_DOMAINS)
                .map(|i| format!("h{i}.example"))
                .collect(),
        ] {
            let mut odd = base.clone();
            odd.applications[0].capabilities.network = NetworkCapability::Domains { domains };
            assert!(validate_repository_catalog(&odd).is_err());
        }
        for bad_hid in [
            vec![hid(0, 1)],
            vec![hid(1, 0)],
            vec![hid(0x1234, 0x5678), hid(0x1234, 0x5678)],
            (1..=(MAX_CAPABILITY_HID_DEVICES as u16 + 1))
                .map(|v| hid(v, 1))
                .collect(),
        ] {
            let mut odd = base.clone();
            odd.applications[0].capabilities.hid = bad_hid;
            assert!(validate_repository_catalog(&odd).is_err());
        }
        assert!(valid_capability_app_ipc(
            &"a".repeat(MAX_CAPABILITY_APP_IPC_BYTES)
        ));
        for bad_ipc in [
            vec!["".into()],
            vec!["Notes".into()],
            vec!["-notes".into()],
            vec!["notes-".into()],
            vec!["notes--sync".into()],
            vec!["notes_sync".into()],
            vec!["notes.sync".into()],
            vec!["notes/sync".into()],
            vec!["a".repeat(MAX_CAPABILITY_APP_IPC_BYTES + 1)],
            vec!["notes".into(), "notes".into()],
            (0..=MAX_CAPABILITY_APP_IPC)
                .map(|i| format!("chan-{i}"))
                .collect(),
        ] {
            let mut odd = base.clone();
            odd.applications[0].capabilities.app_ipc = bad_ipc;
            assert!(validate_repository_catalog(&odd).is_err());
        }
    }
}

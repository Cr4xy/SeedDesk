//! Per-account config for new native HTTP clients (Missing keeps env; Direct ignores env; Manual
//! uses credential-free http://host:port CONNECT proxies; no TLS-to-proxy or SOCKS as pinned ureq
//! lacks socks-proxy). Localhost, *.localhost, loopback, and IPv4-mapped loopback always bypass
//! (for OAuth callbacks/fixtures); bypass rules never resolve DNS (exact, .domain apex+children,
//! *.domain children-only, IP CIDRs; no ports/globs/scripts).

pub mod worker;

use std::fmt;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::saved::{self, Document, Format, Saved};

/// Fixed errors contain no supplied URL, credential, path, or file contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyError {
    NoConfigHome,
    Endpoint,
    Bypass,
    NoEndpoint,
    Unreadable,
    Newer,
    Unwritable,
    Busy,
    ChangedElsewhere,
}

impl fmt::Display for ProxyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoConfigHome => "The account configuration directory is unavailable.",
            Self::Endpoint => "Enter an HTTP proxy URL with a host and port, without credentials, path, query or fragment.",
            Self::Bypass => "Use host names, IP addresses, .domain, *.domain or IP networks for bypass rules, separated by commas or new lines.",
            Self::NoEndpoint => "Enter at least one proxy endpoint for manual mode.",
            Self::Unreadable => "Proxy preferences could not be read. Repair the saved preferences before saving.",
            Self::Newer => "Proxy preferences were saved by a newer version. Update SeedDesk before saving.",
            Self::Unwritable => "Proxy preferences could not be saved. Check access to the account configuration directory.",
            Self::Busy => "Another window is saving proxy preferences. Try saving again.",
            Self::ChangedElsewhere => "Proxy preferences changed in another window. Reload before saving.",
        })
    }
}
impl std::error::Error for ProxyError {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Endpoint(String);

impl Endpoint {
    pub fn parse(input: &str) -> Result<Self, ProxyError> {
        // Deliberately validate independently of optional HTTP dependencies so
        // Settings does not need to compile a network stack to edit preferences.
        let (scheme, authority) = input.split_once("://").ok_or(ProxyError::Endpoint)?;
        if scheme != "http"
            || authority.is_empty()
            || authority
                .bytes()
                .any(|b| b.is_ascii_whitespace() || !b.is_ascii())
            || authority.contains(['@', '/', '?', '#', '%', '\\'])
        {
            return Err(ProxyError::Endpoint);
        }
        let (host, port) = authority.rsplit_once(':').ok_or(ProxyError::Endpoint)?;
        if port.is_empty()
            || !port.bytes().all(|b| b.is_ascii_digit())
            || port.parse::<u16>().ok().filter(|p| *p != 0).is_none()
            || !valid_host(host)
        {
            return Err(ProxyError::Endpoint);
        }
        Ok(Self(format!(
            "{scheme}://{}:{}",
            host.to_ascii_lowercase(),
            port.parse::<u16>().unwrap()
        )))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}
impl TryFrom<String> for Endpoint {
    type Error = ProxyError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}
impl From<Endpoint> for String {
    fn from(value: Endpoint) -> Self {
        value.0
    }
}

fn ip(host: &str) -> Option<IpAddr> {
    host.strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host)
        .parse()
        .ok()
}

fn valid_host(host: &str) -> bool {
    if host.starts_with('[') {
        return matches!(ip(host), Some(IpAddr::V6(_)));
    }
    if host.contains(':') {
        return false;
    }
    if host.parse::<std::net::Ipv4Addr>().is_ok() {
        return true;
    }
    // Avoid non-canonical numeric IPv4 spellings accepted by some URL parsers.
    if host.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return false;
    }
    let host = host.strip_suffix('.').unwrap_or(host);
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct BypassRule(String);

impl BypassRule {
    pub fn parse(input: &str) -> Result<Self, ProxyError> {
        let value = input.trim().to_ascii_lowercase();
        let value = if value.contains('/') {
            value
        } else {
            value.trim_end_matches('.').to_owned()
        };
        let valid = if let Some((address, bits)) = value.split_once('/') {
            bits.bytes().all(|b| b.is_ascii_digit())
                && bits.parse::<u8>().ok().is_some_and(|bits| {
                    ip(address).is_some_and(|a| bits <= if a.is_ipv4() { 32 } else { 128 })
                })
        } else if let Some(host) = value.strip_prefix("*.").or_else(|| value.strip_prefix('.')) {
            valid_host(host) && ip(host).is_none()
        } else {
            valid_host(&value) || ip(&value).is_some()
        };
        if !valid {
            return Err(ProxyError::Bypass);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn matches(&self, host: &str) -> bool {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        if let Some((network, bits)) = self.0.split_once('/') {
            return match (ip(network), ip(&host), bits.parse::<u8>()) {
                (Some(IpAddr::V4(a)), Some(IpAddr::V4(b)), Ok(bits)) => {
                    (u32::from(a) ^ u32::from(b))
                        .checked_shr(u32::from(32 - bits))
                        .unwrap_or(0)
                        == 0
                }
                (Some(IpAddr::V6(a)), Some(IpAddr::V6(b)), Ok(bits)) => {
                    (u128::from(a) ^ u128::from(b))
                        .checked_shr(u32::from(128 - bits))
                        .unwrap_or(0)
                        == 0
                }
                _ => false,
            };
        }
        if let Some(suffix) = self.0.strip_prefix("*.") {
            return host.ends_with(&format!(".{suffix}"));
        }
        if let Some(suffix) = self.0.strip_prefix('.') {
            return host == suffix || host.ends_with(&format!(".{suffix}"));
        }
        match (ip(&self.0), ip(&host)) {
            (Some(a), Some(b)) => a == b,
            _ => self.0.trim_end_matches('.') == host,
        }
    }
}
impl TryFrom<String> for BypassRule {
    type Error = ProxyError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}
impl From<BypassRule> for String {
    fn from(value: BypassRule) -> Self {
        value.0
    }
}

pub fn parse_bypass(input: &str) -> Result<Vec<BypassRule>, ProxyError> {
    input
        .split([',', '\n'])
        .filter(|v| !v.trim().is_empty())
        .map(BypassRule::parse)
        .collect()
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum Preference {
    #[default]
    Environment,
    Direct,
    Manual {
        http: Option<Endpoint>,
        https: Option<Endpoint>,
        bypass: Vec<BypassRule>,
    },
}

impl<'de> Deserialize<'de> for Preference {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Serde's internally tagged unit variants ignore unknown fields even
        // with deny_unknown_fields. Empty struct variants validate the whole
        // object, so a future setting cannot be silently lost on the next save.
        #[derive(Deserialize)]
        #[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
        enum Strict {
            Environment {},
            Direct {},
            Manual {
                http: Option<Endpoint>,
                https: Option<Endpoint>,
                bypass: Vec<BypassRule>,
            },
        }
        Ok(match Strict::deserialize(deserializer)? {
            Strict::Environment {} => Self::Environment,
            Strict::Direct {} => Self::Direct,
            Strict::Manual {
                http,
                https,
                bypass,
            } => Self::Manual {
                http,
                https,
                bypass,
            },
        })
    }
}

impl Preference {
    pub fn validate(&self) -> Result<(), ProxyError> {
        if matches!(
            self,
            Self::Manual {
                http: None,
                https: None,
                ..
            }
        ) {
            return Err(ProxyError::NoEndpoint);
        }
        Ok(())
    }

    /// Per-destination decision, including redirects; no DNS lookup is done.
    pub fn select(&self, scheme: &str, host: &str) -> Selection<'_> {
        match self {
            Self::Environment => Selection::Environment,
            Self::Direct => Selection::Direct,
            Self::Manual {
                http,
                https,
                bypass,
            } => {
                if is_loopback(host) || bypass.iter().any(|rule| rule.matches(host)) {
                    return Selection::Direct;
                }
                match scheme {
                    "http" => http.as_ref(),
                    "https" => https.as_ref(),
                    _ => None,
                }
                .map_or(Selection::Direct, Selection::Proxy)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selection<'a> {
    Environment,
    Direct,
    Proxy(&'a Endpoint),
}

fn is_loopback(host: &str) -> bool {
    let host = host.trim_end_matches('.');
    host.eq_ignore_ascii_case("localhost")
        || host.to_ascii_lowercase().ends_with(".localhost")
        || ip(host).is_some_and(|a| match a {
            IpAddr::V4(a) => a.is_loopback(),
            IpAddr::V6(a) => a.is_loopback() || a.to_ipv4_mapped().is_some_and(|v| v.is_loopback()),
        })
}

impl Saved for Preference {
    const FORMAT: Format = Format::versioned("schema", 1, 0).owner_only().synced();
    fn settled(self) -> Result<Self, String> {
        self.validate().map_err(|e| e.to_string())?;
        Ok(self)
    }
}

/// Snapshot for optimistic concurrency. Missing and explicit Environment remain
/// distinct on disk, while both select the environment for HTTP clients.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub saved: Option<Preference>,
}
impl Snapshot {
    pub fn preference(&self) -> Preference {
        self.saved.clone().unwrap_or_default()
    }
}

#[derive(Clone, Debug)]
pub struct Store {
    document: Document<Preference>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveOutcome {
    Unchanged,
    Saved,
}

impl Store {
    pub fn of_session() -> Result<Self, ProxyError> {
        let path = crate::homes::Home::Config
            .app_directory("seeddesk")
            .ok_or(ProxyError::NoConfigHome)?
            .join("proxy.json");
        Ok(Self::at(path))
    }
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self {
            document: Document::at(path),
        }
    }
    pub fn path(&self) -> &Path {
        self.document.path()
    }
    pub fn load(&self) -> Result<Snapshot, ProxyError> {
        self.document
            .load()
            .map(|saved| Snapshot { saved })
            .map_err(|e| {
                if e.is_newer() {
                    ProxyError::Newer
                } else {
                    ProxyError::Unreadable
                }
            })
    }
    /// Explicit save only. Refuse unreadable state and stale windows under the
    /// shared writer lock; unchanged values never rewrite the preference file.
    pub fn save(
        &self,
        expected: &Snapshot,
        preference: Preference,
    ) -> Result<SaveOutcome, ProxyError> {
        preference.validate()?;
        let initial = self.load()?;
        if initial != *expected {
            return Err(ProxyError::ChangedElsewhere);
        }
        if initial.preference() == preference {
            return Ok(SaveOutcome::Unchanged);
        }
        let _lock = self
            .document
            .try_write_lock()
            .map_err(|_| ProxyError::Unwritable)?
            .ok_or(ProxyError::Busy)?;
        let current = self.load()?;
        if current != *expected {
            return Err(ProxyError::ChangedElsewhere);
        }
        let bytes = saved::to_bytes(&preference).map_err(|_| ProxyError::Unwritable)?;
        saved::write_whole(self.path(), &bytes, Preference::FORMAT)
            .map_err(|_| ProxyError::Unwritable)?;
        Ok(SaveOutcome::Saved)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProxyMode {
    #[default]
    Environment,
    Direct,
    Manual,
}
impl ProxyMode {
    pub const ALL: [Self; 3] = [Self::Environment, Self::Direct, Self::Manual];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyField {
    Http,
    Https,
    Bypass,
}
impl ProxyField {
    pub const ALL: [Self; 3] = [Self::Http, Self::Https, Self::Bypass];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Validation {
    pub field: Option<ProxyField>,
    pub error: ProxyError,
}

/// Raw user input is kept verbatim, including invalid text and inactive fields.
/// Empty endpoints mean direct for that scheme. Local loopback bypass is always
/// active in Manual mode and is independent of the additional bypass text.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ProxyDraft {
    pub mode: ProxyMode,
    pub http_proxy: String,
    pub https_proxy: String,
    pub bypass: String,
}
impl fmt::Debug for ProxyDraft {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Invalid input may contain a credential URL; never echo it in logs.
        f.debug_struct("ProxyDraft")
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

/// UI scope metadata: this is an account preference for the shared native
/// HTTP client only. Existing clients retain their connection/config snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyActivation {
    NewNativeClients,
}
pub const ACTIVATION: ProxyActivation = ProxyActivation::NewNativeClients;
pub const ACTIVATION_NOTICE: &str = "Changes apply to newly constructed shared native HTTP clients. Existing clients keep their current settings.";
pub const LOOPBACK_NOTICE: &str = "Localhost and loopback addresses always bypass manual proxies.";
pub const ENDPOINT_NOTICE: &str = "Both fields accept http:// proxy URLs. HTTPS destinations use TLS inside the CONNECT tunnel; encrypted connections to the proxy itself are not supported here.";
pub const EMPTY_ENDPOINT_NOTICE: &str =
    "An empty endpoint uses a direct connection for that destination scheme.";

impl ProxyDraft {
    pub fn validate(&self) -> Result<Preference, Validation> {
        let endpoint = |text: &str, field| {
            if text.trim().is_empty() {
                Ok(None)
            } else {
                Endpoint::parse(text.trim())
                    .map(Some)
                    .map_err(|error| Validation {
                        field: Some(field),
                        error,
                    })
            }
        };
        match self.mode {
            ProxyMode::Environment => Ok(Preference::Environment),
            ProxyMode::Direct => Ok(Preference::Direct),
            ProxyMode::Manual => {
                let value = Preference::Manual {
                    http: endpoint(&self.http_proxy, ProxyField::Http)?,
                    https: endpoint(&self.https_proxy, ProxyField::Https)?,
                    bypass: parse_bypass(&self.bypass).map_err(|error| Validation {
                        field: Some(ProxyField::Bypass),
                        error,
                    })?,
                };
                value.validate().map_err(|error| Validation {
                    field: Some(ProxyField::Http),
                    error,
                })?;
                Ok(value)
            }
        }
    }
    pub fn value(&self, field: ProxyField) -> &str {
        match field {
            ProxyField::Http => &self.http_proxy,
            ProxyField::Https => &self.https_proxy,
            ProxyField::Bypass => &self.bypass,
        }
    }
    pub fn set(&mut self, field: ProxyField, text: String) {
        match field {
            ProxyField::Http => self.http_proxy = text,
            ProxyField::Https => self.https_proxy = text,
            ProxyField::Bypass => self.bypass = text,
        }
    }
    pub fn fields_enabled(&self) -> bool {
        self.mode == ProxyMode::Manual
    }
}
impl From<Preference> for ProxyDraft {
    fn from(preference: Preference) -> Self {
        match preference {
            Preference::Environment => Self::default(),
            Preference::Direct => Self {
                mode: ProxyMode::Direct,
                ..Self::default()
            },
            Preference::Manual {
                http,
                https,
                bypass,
            } => Self {
                mode: ProxyMode::Manual,
                http_proxy: http.map_or_else(String::new, |v| v.0),
                https_proxy: https.map_or_else(String::new, |v| v.0),
                bypass: bypass
                    .iter()
                    .map(BypassRule::as_str)
                    .collect::<Vec<_>>()
                    .join(", "),
            },
        }
    }
}

/// Plain Settings controller. Calls do local config I/O only; dispatch load,
/// reload and save on an owned worker rather than blocking the window thread.
/// No write happens on edits, validation, cancel or construction.
#[derive(Clone, Debug)]
pub struct ProxyPreferences {
    pub draft: ProxyDraft,
    pub error: Option<ProxyError>,
    store: Result<Store, ProxyError>,
    loaded: Result<Snapshot, ProxyError>,
    original: ProxyDraft,
}
impl ProxyPreferences {
    pub fn load() -> Self {
        Self::load_store(Store::of_session())
    }
    pub fn load_from(store: Store) -> Self {
        Self::load_store(Ok(store))
    }
    fn load_store(store: Result<Store, ProxyError>) -> Self {
        let loaded = store.as_ref().map_err(|e| *e).and_then(Store::load);
        let original: ProxyDraft = loaded
            .as_ref()
            .map(|s| s.preference().into())
            .unwrap_or_default();
        Self {
            draft: original.clone(),
            original,
            error: loaded.as_ref().err().copied(),
            store,
            loaded,
        }
    }
    pub fn is_dirty(&self) -> bool {
        self.draft != self.original
    }
    pub fn load_error(&self) -> Option<ProxyError> {
        self.loaded.as_ref().err().copied()
    }
    pub fn validate(&self) -> Result<Preference, Validation> {
        self.draft.validate()
    }
    pub fn can_save(&self) -> bool {
        self.load_error().is_none()
            && !matches!(
                self.error,
                Some(ProxyError::ChangedElsewhere | ProxyError::Unreadable | ProxyError::Newer)
            )
            && self.is_dirty()
            && self.validate().is_ok()
    }
    pub fn cancel(&mut self) {
        self.draft = self.original.clone();
        self.error = self.load_error();
    }
    /// Explicitly discard edits only after a successful read. Failed reads keep
    /// all input and block saving until a successful reload repairs the baseline.
    pub fn reload(&mut self) -> Result<(), ProxyError> {
        let result = self.store.as_ref().map_err(|e| *e).and_then(Store::load);
        self.error = result.as_ref().err().copied();
        self.loaded = result;
        let snapshot = self.loaded.as_ref().map_err(|e| *e)?;
        self.original = snapshot.preference().into();
        self.draft = self.original.clone();
        Ok(())
    }
    /// Save consumes a cloned controller on an owned worker, or &mut self on a
    /// worker-owned instance. On any refusal the draft and last good baseline
    /// survive. Return the controller to the UI after completion.
    pub fn save(&mut self) -> Result<SaveOutcome, ProxyError> {
        let result = self.save_inner();
        self.error = result.as_ref().err().copied();
        result
    }
    fn save_inner(&mut self) -> Result<SaveOutcome, ProxyError> {
        let expected = self.loaded.as_ref().map_err(|e| *e)?;
        let preference = self.validate().map_err(|v| v.error)?;
        let store = self.store.as_ref().map_err(|e| *e)?;
        let outcome = store.save(expected, preference.clone())?;
        self.loaded = Ok(if outcome == SaveOutcome::Unchanged {
            expected.clone()
        } else {
            Snapshot {
                saved: Some(preference),
            }
        });
        self.original = self.draft.clone();
        Ok(outcome)
    }
}

#[cfg(test)]
#[path = "proxy_tests.rs"]
mod tests;

//! User choices for automatic update checks, read via `read` by desktop and Mutator so all readers
//! fail closed (missing file or unrecorded switch reads as off).
//! Settings' `pages::network_activity::save` is the sole production writer and must hold its writer
//! lock, reread, apply one `Change`, and atomically publish.

use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

const MAX_BYTES: u64 = 8 * 1024;

pub const OFFICIAL_UPSTREAM: &str = "https://github.com/SeedDesk/SeedDesk.git";
pub const OFFICIAL_NOTICE_PATH: &str = ".local/state/seeddesk/official-updates.json";
pub const MAX_OFFICIAL_NOTICE_BYTES: u64 = 128 * 1024;

/// The shared, bounded report read by Settings, the desktop and Mutator.
#[derive(Clone, Debug, Deserialize)]
pub struct OfficialUpdateDocument {
    pub schema: u32,
    pub root: PathBuf,
    pub upstream: String,
    pub upstream_oid: Option<String>,
    pub checked_unix: Option<u64>,
    pub error: Option<String>,
    pub comparison_error: Option<String>,
    pub notice: Option<OfficialUpdateOffer>,
    #[serde(default)]
    pub count: u64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct OfficialUpdateOffer {
    pub key: String,
    pub title: String,
    pub detail: String,
    pub opening: String,
    /// The checkout has no changes of its own: it takes the update with
    /// `make update` in a terminal rather than through a merge chat.
    #[serde(default)]
    pub fast_forward: bool,
    /// Why this computer cannot run the checks a merge chat needs: the row
    /// says so and prepares nothing.
    #[serde(default)]
    pub refusal: Option<String>,
}

pub fn is_official_commit(oid: &str) -> bool {
    oid.len() == 40
        && oid
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// An explicit check authorizes one connection even while automatic checks
/// are off. The desktop consumes this request through its existing worker.
pub fn official_check_request(home: &Path) -> PathBuf {
    home.join(".local/state/seeddesk/official-update-check-request")
}

pub fn read_official_update(home: &Path) -> Result<Option<OfficialUpdateDocument>, String> {
    let path = home.join(OFFICIAL_NOTICE_PATH);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    if !metadata.is_file() || metadata.len() > MAX_OFFICIAL_NOTICE_BYTES {
        return Err("The official update report must be a small, regular file.".into());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| {
            file.take(MAX_OFFICIAL_NOTICE_BYTES + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > MAX_OFFICIAL_NOTICE_BYTES {
        return Err("The official update report is too large.".into());
    }
    let document: OfficialUpdateDocument =
        serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    if document.schema != 1 || document.upstream != OFFICIAL_UPSTREAM {
        return Err("This version cannot read the official update report.".into());
    }
    Ok(Some(document))
}

/// Published Maintainer Mode state for Settings and desktop warnings, which cannot read Mutator's
/// own settings.
/// Mutator writes this file on mode changes, window opens, and before every background update scan.
pub const MAINTAINER_MODE_PATH: &str = ".local/state/seeddesk/maintainer-mode.json";
const MAX_MAINTAINER_MODE_BYTES: u64 = 4 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaintainerModeDocument {
    pub schema: u32,
    pub maintainer_mode: bool,
}

impl MaintainerModeDocument {
    #[must_use]
    pub const fn new(maintainer_mode: bool) -> Self {
        Self {
            schema: 1,
            maintainer_mode,
        }
    }
}

#[must_use]
pub fn maintainer_mode_path(home: &Path) -> PathBuf {
    home.join(MAINTAINER_MODE_PATH)
}

/// Whether the Mutator last published Maintainer Mode as on. A document that
/// is missing, unreadable or of another version reads as off, which shows
/// and runs only the checks everybody has.
#[must_use]
pub fn read_maintainer_mode(home: &Path) -> bool {
    let path = maintainer_mode_path(home);
    let Ok(metadata) = fs::symlink_metadata(&path) else {
        return false;
    };
    if !metadata.is_file() || metadata.len() > MAX_MAINTAINER_MODE_BYTES {
        return false;
    }
    let mut bytes = Vec::new();
    if fs::File::open(&path)
        .and_then(|file| {
            file.take(MAX_MAINTAINER_MODE_BYTES + 1)
                .read_to_end(&mut bytes)
        })
        .is_err()
    {
        return false;
    }
    serde_json::from_slice::<MaintainerModeDocument>(&bytes)
        .is_ok_and(|document| document.schema == 1 && document.maintainer_mode)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub schema: u32,
    pub dependency_updates: bool,
    pub rust_releases: bool,
    /// Commits published by the official SeedDesk repository.
    pub official_updates: bool,
    /// Newer releases of the X server's pinned sources, from their upstream
    /// release listings.
    pub native_sources: bool,
    /// Security advisories naming a locked or vendored crate, or a pinned X
    /// server source, from NVD and OSV.
    pub security_advisories: bool,
}

/// One explicit switch choice, with no authority over the other checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    DependencyUpdates(bool),
    RustReleases(bool),
    OfficialUpdates(bool),
    NativeSources(bool),
    SecurityAdvisories(bool),
}

impl Change {
    pub fn apply(self, preferences: &mut Preferences) {
        match self {
            Self::DependencyUpdates(on) => preferences.dependency_updates = on,
            Self::RustReleases(on) => preferences.rust_releases = on,
            Self::OfficialUpdates(on) => preferences.official_updates = on,
            Self::NativeSources(on) => preferences.native_sources = on,
            Self::SecurityAdvisories(on) => preferences.security_advisories = on,
        }
    }
}

impl Default for Preferences {
    fn default() -> Self {
        Self::DISABLED
    }
}

impl Preferences {
    /// Every check off: what nobody chose, and what an unreadable choice
    /// allows, since neither authorizes automatic network activity.
    pub const DISABLED: Self = Self {
        schema: 1,
        dependency_updates: false,
        rust_releases: false,
        official_updates: false,
        native_sources: false,
        security_advisories: false,
    };

    pub const ENABLED: Self = Self {
        schema: 1,
        dependency_updates: true,
        rust_releases: true,
        official_updates: true,
        native_sources: true,
        security_advisories: true,
    };

    /// Keep `rust_releases` and `native_sources` off outside Maintainer Mode (since only
    /// maintainers modify SeedDesk's own sources, and Settings hides them).
    /// `dependency_updates` and `security_advisories` remain enabled for asset-repository checks;
    /// the scan restricts SeedDesk-only checks to Maintainer Mode.
    #[must_use]
    pub const fn for_maintainer_mode(self, maintainer_mode: bool) -> Self {
        Self {
            rust_releases: self.rust_releases && maintainer_mode,
            native_sources: self.native_sources && maintainer_mode,
            ..self
        }
    }

    pub const fn any_enabled(self) -> bool {
        self.dependency_updates
            || self.rust_releases
            || self.native_sources
            || self.security_advisories
            || self.official_updates
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        let preferences: Self = serde_json::from_slice(bytes)
            .map_err(|error| format!("Could not read network activity preferences: {error}"))?;
        if preferences.schema != 1 {
            return Err("This version cannot read the saved network activity preferences.".into());
        }
        Ok(preferences)
    }
}

pub fn path_for_home(home: impl AsRef<Path>) -> PathBuf {
    home.as_ref().join(".config/seeddesk/network-activity.json")
}

pub fn user_path() -> Result<PathBuf, String> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(path_for_home)
        .ok_or_else(|| "SeedDesk could not find your home directory.".into())
}

pub fn read(path: &Path) -> Result<Preferences, String> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Preferences::default())
        }
        Err(error) => {
            return Err(format!(
                "Could not read network activity preferences: {error}"
            ))
        }
    };
    if !metadata.is_file() || metadata.len() > MAX_BYTES {
        return Err("Network activity preferences must be a small, regular file.".into());
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .and_then(|file| file.take(MAX_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|error| format!("Could not read network activity preferences: {error}"))?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("Network activity preferences are too large.".into());
    }
    Preferences::decode(&bytes)
}

pub fn read_for_user() -> Result<Preferences, String> {
    read(&user_path()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choices_are_independent_and_an_unknown_or_broken_document_is_refused() {
        let preferences =
            Preferences::decode(br#"{"schema":1,"dependency_updates":false,"rust_releases":true}"#)
                .unwrap();
        assert!(!preferences.dependency_updates);
        assert!(preferences.rust_releases);
        assert!(preferences.any_enabled());
        assert!(!Preferences::DISABLED.any_enabled());
        assert!(Preferences::decode(br#"{"schema":2}"#).is_err());
        assert!(Preferences::decode(b"broken").is_err());
        let only_advisories = Preferences {
            security_advisories: true,
            ..Preferences::DISABLED
        };
        assert!(only_advisories.any_enabled());
    }

    #[test]
    fn maintainer_only_checks_stay_off_without_maintainer_mode() {
        assert_eq!(
            Preferences::ENABLED.for_maintainer_mode(false),
            Preferences {
                rust_releases: false,
                native_sources: false,
                ..Preferences::ENABLED
            }
        );
        assert_eq!(
            Preferences::ENABLED.for_maintainer_mode(true),
            Preferences::ENABLED
        );
        assert_eq!(
            Preferences::DISABLED.for_maintainer_mode(true),
            Preferences::DISABLED
        );
    }

    #[test]
    fn maintainer_mode_reads_as_off_unless_published_as_on() {
        let home = std::env::temp_dir().join(format!("maintainer-mode-{}", std::process::id()));
        let path = maintainer_mode_path(&home);
        let missing = read_maintainer_mode(&home);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut readings = Vec::new();
        for (bytes, expected) in [
            (
                serde_json::to_vec(&MaintainerModeDocument::new(true)).unwrap(),
                true,
            ),
            (
                serde_json::to_vec(&MaintainerModeDocument::new(false)).unwrap(),
                false,
            ),
            (br#"{"schema":2,"maintainer_mode":true}"#.to_vec(), false),
            (b"broken".to_vec(), false),
        ] {
            seeddesk_atomic_file::write(&path, &bytes).unwrap();
            readings.push((read_maintainer_mode(&home), expected));
        }
        let _ = fs::remove_dir_all(&home);
        assert!(!missing);
        for (read, expected) in readings {
            assert_eq!(read, expected);
        }
    }

    #[test]
    fn every_check_is_off_until_a_recorded_choice_switches_it_on() {
        assert_eq!(Preferences::default(), Preferences::DISABLED);
        assert_eq!(Preferences::decode(b"{}").unwrap(), Preferences::DISABLED);
        assert_eq!(
            Preferences::decode(br#"{"schema":1}"#).unwrap(),
            Preferences::DISABLED
        );
        // A document written before the source and advisory checks existed
        // keeps the two switches it records and leaves the others off.
        let earlier =
            Preferences::decode(br#"{"schema":1,"dependency_updates":true,"rust_releases":false}"#)
                .unwrap();
        assert_eq!(
            earlier,
            Preferences {
                dependency_updates: true,
                ..Preferences::DISABLED
            }
        );
        for written in [Preferences::ENABLED, Preferences::DISABLED, earlier] {
            let bytes = serde_json::to_vec_pretty(&written).unwrap();
            assert_eq!(Preferences::decode(&bytes).unwrap(), written);
        }
        assert_eq!(
            Preferences::decode(
                br#"{"schema":1,"dependency_updates":true,"rust_releases":true,"native_sources":true,"security_advisories":true}"#
            )
            .unwrap(),
            Preferences { official_updates: false, ..Preferences::ENABLED }
        );

        let home = std::env::temp_dir().join(format!("network-activity-{}", std::process::id()));
        let path = path_for_home(&home);
        let read_back = read(&path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(&path, br#"{"schema":1,"rust_releases":true}"#).unwrap();
        let one_recorded = read(&path);
        let _ = fs::remove_dir_all(&home);
        assert_eq!(
            read_back.unwrap(),
            Preferences::DISABLED,
            "no saved choices: a fresh installation"
        );
        assert_eq!(
            one_recorded.unwrap(),
            Preferences {
                rust_releases: true,
                ..Preferences::DISABLED
            }
        );
    }
}

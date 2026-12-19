//! What is installed from each repository: the store's `.installed/<name>/`.
//!
//! The apps a repository builds are installed into SeedDesk's user
//! application layer, which keeps them for every later session. What came
//! from which repository, and the last good build of each app, is kept here,
//! in one directory per repository:
//!
//! - `installation.json`, the record: for each app its title, the commit of
//!   its last good build, where that build is kept, and which build of this
//!   repository the layer holds for it;
//! - `builds/<kept>/`, one directory per build that is still some app's last
//!   good build: its `catalog.json` (a repository catalog document whose build
//!   identity is the commit) and one executable per app, `seeddesk-app-<id>`.
//!
//! ```json
//! {
//!   "schema": 1,
//!   "applications": {
//!     "sketchpad": {
//!       "title": "Sketchpad",
//!       "build": "<commit>",
//!       "kept": "<16 hex digits>",
//!       "installed": "<commit>",
//!       "offered": true
//!     }
//!   },
//!   "removed": { "old-app": "<commit>" },
//!   "refused": {
//!     "<commit>": { "change": "<digest>", "at_unix_ms": 1790000000000, "message": "…" }
//!   }
//! }
//! ```
//!
//! A failed build of one app leaves its entry — and its kept build, and what
//! the layer holds — exactly as it was, so a person keeps the app they had.
//! `removed` names the apps the repository no longer has that the layer still
//! holds, with the build installed, until they are taken out of it.
//! `refused` remembers, by build, a change the layer refused for a reason
//! other than being busy, so that exactly that change is not asked for again
//! until the layer or the build changes, or a while has passed.
//!
//! Only the Mutator's installer writes here, under
//! [`LockPurpose::Installation`], and Settings, which forgets a removed
//! repository's record there once it has taken the entries the record owns
//! out of the layer ([`uninstall_removed`]). Settings otherwise reads the
//! record, without a lock, to show which apps of each repository are
//! installed. While a repository has
//! any app installed its clone carries an [`HoldKind::Installation`] hold by
//! [`INSTALLATION_HOLDER`], so removing the repository uninstalls its apps
//! before the clone retires.
//!
//! [`HoldKind::Installation`]: crate::holds::HoldKind::Installation

use crate::{
    capabilities::{AppCapabilities, ApprovedAppCapabilities},
    configuration,
    holds::{self, HoldKind},
    locations::Locations,
    lock::{self, HeldLock, LockPurpose, Wait},
    name::RepositoryName,
    user_layer::{Layer, LayerChange, LayerEntry, LayerRefusal, UserLayer},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt, fs,
    io::{self, Read, Write},
    path::PathBuf,
};

pub const INSTALLATION_SCHEMA: u32 = 1;

pub const MAX_INSTALLATION_BYTES: u64 = 256 * 1024;

const RECORD: &str = "installation.json";

const BUILDS: &str = "builds";

/// The holder of the [`HoldKind::Installation`] hold on a clone some of
/// whose apps are installed.
///
/// [`HoldKind::Installation`]: crate::holds::HoldKind::Installation
pub const INSTALLATION_HOLDER: &str = "user-applications";

/// One app of a repository that has a good build.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstalledApplication {
    pub title: String,
    /// The commit its last good build was made from: the build identity its
    /// executable answers.
    pub build: String,
    /// The key of this app's own build job; absent in legacy records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_inputs: Option<String>,
    /// The directory of [`builds`] that keeps that build.
    pub kept: String,
    /// The build of this repository's that the user application layer holds
    /// for this app, as the installer last saw it; absent while the layer
    /// holds none of this repository's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_inputs: Option<String>,
    /// Whether the desktop offers the installed app. The layer keeps an app a
    /// desktop has no room for, and offers it on the next desktop that has.
    #[serde(default = "offered")]
    pub offered: bool,
}

fn offered() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefusedChange {
    /// What was asked of which layer, as a digest the installer makes.
    pub change: String,
    pub at_unix_ms: u64,
    /// What the page said about it, for a person.
    pub message: String,
    /// What SeedDesk answered, bounded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Installation {
    /// Every app with a good build, by ID.
    pub applications: BTreeMap<String, InstalledApplication>,
    /// Apps the repository no longer has that the layer still holds, with the
    /// build installed.
    pub removed: BTreeMap<String, String>,
    pub removed_inputs: BTreeMap<String, String>,
    /// The last change the layer refused for each build, other than for
    /// being busy.
    pub refused: BTreeMap<String, RefusedChange>,
}

impl Installation {
    /// Whether the layer holds anything of this repository's, so its clone is
    /// to be kept.
    pub fn holds_any(&self) -> bool {
        !self.removed.is_empty()
            || self
                .applications
                .values()
                .any(|application| application.installed.is_some())
    }

    /// Discard retry-cache entries no application's current build names.
    pub fn prune_refusals(&mut self) {
        self.refused.retain(|build, _| {
            self.applications
                .values()
                .any(|application| &application.build == build)
        });
    }

    /// Follow what the layer holds: an app whose installed build the layer
    /// no longer holds is installed no more, and an app taken out is removed.
    pub fn follow(&mut self, layer: &Layer) {
        for (identifier, application) in &mut self.applications {
            match layer.get(identifier) {
                Some(entry) if owns(application, entry) => {
                    if !entry.preview_suppressed {
                        application.offered = entry.offered;
                    }
                }
                _ => {
                    application.installed = None;
                    application.installed_inputs = None;
                    application.offered = true;
                }
            }
        }
        self.removed.retain(|identifier, build| {
            layer.get(identifier).is_some_and(|entry| {
                &entry.build_id == build
                    && entry.build_inputs.as_ref() == self.removed_inputs.get(identifier)
            })
        });
        let removed = &self.removed;
        self.removed_inputs.retain(|id, _| removed.contains_key(id));
    }

    pub fn installed(&self) -> impl Iterator<Item = (&str, &InstalledApplication)> {
        self.applications
            .iter()
            .filter(|(_, application)| application.installed.is_some())
            .map(|(identifier, application)| (identifier.as_str(), application))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema: u32,
    applications: BTreeMap<String, InstalledApplication>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    removed: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    removed_inputs: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    refused: BTreeMap<String, RefusedChange>,
}

#[derive(Deserialize)]
struct Schema {
    schema: u32,
}

#[derive(Debug)]
pub enum InstallationError {
    Unreadable(io::Error),
    TooLarge,
    Malformed(String),
    NewerSchema(u32),
}

impl fmt::Display for InstallationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable(error) => write!(formatter, "it could not be read ({error})"),
            Self::TooLarge => write!(
                formatter,
                "it is larger than the {MAX_INSTALLATION_BYTES} bytes SeedDesk reads"
            ),
            Self::Malformed(detail) => write!(formatter, "it is not valid ({detail})"),
            Self::NewerSchema(schema) => write!(
                formatter,
                "it was written by a newer SeedDesk (format {schema}, this one reads format {INSTALLATION_SCHEMA})"
            ),
        }
    }
}

impl std::error::Error for InstallationError {}

pub fn record_path(locations: &Locations, name: &RepositoryName) -> PathBuf {
    locations.installation_directory(name).join(RECORD)
}

pub fn builds(locations: &Locations, name: &RepositoryName) -> PathBuf {
    locations.installation_directory(name).join(BUILDS)
}

pub fn valid_kept(kept: &str) -> bool {
    kept.len() == 16
        && kept
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The largest kept catalogue read, as the installer bounds it.
const MAX_KEPT_CATALOG_BYTES: u64 = 8 * 1024 * 1024;

const KEPT_CATALOG: &str = "catalog.json";

/// Capabilities declared in the installed build's kept catalogue (in approvals-record terms), or
/// `None` if no matching build is kept or the catalogue is unreadable.
/// The catalogue's capability declaration shares the approvals record's wire form, so only fields
/// needed for comparison are read.
pub fn installed_asks(
    locations: &Locations,
    name: &RepositoryName,
    identifier: &str,
    application: &InstalledApplication,
) -> Option<ApprovedAppCapabilities> {
    #[derive(Deserialize)]
    struct Catalog {
        build_id: String,
        applications: Vec<Entry>,
    }
    #[derive(Deserialize)]
    struct Entry {
        id: String,
        #[serde(default)]
        background: bool,
        #[serde(default)]
        noninteractive: bool,
        #[serde(default)]
        capabilities: AppCapabilities,
    }
    let installed = application.installed.as_deref()?;
    if installed != application.build || !valid_kept(&application.kept) {
        return None;
    }
    let path = builds(locations, name)
        .join(&application.kept)
        .join(KEPT_CATALOG);
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_KEPT_CATALOG_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_KEPT_CATALOG_BYTES {
        return None;
    }
    let catalog = serde_json::from_slice::<Catalog>(&bytes).ok()?;
    if catalog.build_id != installed {
        return None;
    }
    catalog
        .applications
        .into_iter()
        .find(|entry| entry.id == identifier)
        .map(|entry| ApprovedAppCapabilities {
            background: entry.background,
            noninteractive: entry.noninteractive,
            capabilities: entry.capabilities,
        })
}

/// Read what is installed from the repository called `name`. `None` when
/// nothing ever was.
pub fn read(
    locations: &Locations,
    name: &RepositoryName,
) -> Result<Option<Installation>, InstallationError> {
    let file = match fs::File::open(record_path(locations, name)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(InstallationError::Unreadable(error)),
    };
    let mut bytes = Vec::new();
    file.take(MAX_INSTALLATION_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(InstallationError::Unreadable)?;
    if bytes.len() as u64 > MAX_INSTALLATION_BYTES {
        return Err(InstallationError::TooLarge);
    }
    parse(&bytes).map(Some)
}

pub fn parse(bytes: &[u8]) -> Result<Installation, InstallationError> {
    let schema: Schema = serde_json::from_slice(bytes)
        .map_err(|error| InstallationError::Malformed(error.to_string()))?;
    if schema.schema > INSTALLATION_SCHEMA {
        return Err(InstallationError::NewerSchema(schema.schema));
    }
    let document: Document = serde_json::from_slice(bytes)
        .map_err(|error| InstallationError::Malformed(error.to_string()))?;
    if document.schema != INSTALLATION_SCHEMA {
        return Err(InstallationError::Malformed(format!(
            "format {} is not one SeedDesk wrote",
            document.schema
        )));
    }
    if let Some(application) = document
        .applications
        .values()
        .find(|application| !valid_kept(&application.kept))
    {
        return Err(InstallationError::Malformed(format!(
            "{:?} does not name a kept build",
            application.kept
        )));
    }
    Ok(Installation {
        applications: document.applications,
        removed: document.removed,
        removed_inputs: document.removed_inputs,
        refused: document.refused,
    })
}

/// Write what is installed from the repository called `name`, whole and
/// synced: it is what says which entries of the layer are this repository's
/// to take out again. The caller holds the installation lock, `held`.
pub fn write(
    locations: &Locations,
    name: &RepositoryName,
    installation: &mut Installation,
    held: &HeldLock,
) -> io::Result<()> {
    require_installation_lock(held)?;
    installation.prune_refusals();
    let bytes = loop {
        let bytes = record_bytes(installation);
        if bytes.len() as u64 <= MAX_INSTALLATION_BYTES {
            break bytes;
        }
        let oldest = installation
            .refused
            .iter()
            .min_by_key(|(build, refusal)| (refusal.at_unix_ms, *build))
            .map(|(build, _)| build.clone());
        let Some(oldest) = oldest else {
            return Err(io::Error::new(io::ErrorKind::InvalidData,
                "the installation ownership record alone exceeds the 256 KiB record limit; the previous record was kept"));
        };
        installation.refused.remove(&oldest);
    };
    let mut replacing = seeddesk_atomic_file::Replacing::create_with_parent_directories(
        record_path(locations, name),
        None,
        false,
    )?;
    replacing.write_all(&bytes)?;
    replacing.commit_synced_with_ancestors().map_err(|error| io::Error::new(error.kind(), format!("The installation ownership record save could not be confirmed as durable; the visible record may already have changed: {error}")))
}

/// Settle a visible record before its kept payloads may be collected. A failed
/// post-rename flush can leave readable bytes that were never acknowledged.
pub fn settle(locations: &Locations, name: &RepositoryName, held: &HeldLock) -> io::Result<()> {
    require_installation_lock(held)?;
    let path = record_path(locations, name);
    match std::fs::File::open(&path) {
        Ok(file) => seeddesk_atomic_file::sync_file_with_ancestors(&file, &path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut parent = path.parent().unwrap();
            while !parent.exists() {
                parent = parent.parent().ok_or_else(|| {
                    io::Error::other("installation record has no existing ancestry")
                })?;
            }
            seeddesk_atomic_file::sync_directory_with_ancestors(parent)
        }
        Err(error) => Err(error),
    }
}

fn record_bytes(installation: &Installation) -> Vec<u8> {
    let document = Document {
        schema: INSTALLATION_SCHEMA,
        applications: installation.applications.clone(),
        removed: installation.removed.clone(),
        removed_inputs: installation.removed_inputs.clone(),
        refused: installation.refused.clone(),
    };
    let mut bytes = serde_json::to_vec_pretty(&document).expect("a record is plain data");
    bytes.push(b'\n');
    bytes
}

/// Forget everything installed from the repository called `name`: its record
/// and every build kept for it. The caller holds the installation lock,
/// `held`, and has taken the repository's apps out of the layer.
pub fn forget(locations: &Locations, name: &RepositoryName, held: &HeldLock) -> io::Result<()> {
    require_installation_lock(held)?;
    match fs::remove_dir_all(locations.installation_directory(name)) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Whether the layer's `entry` matches the exact build and build inputs this record installed;
/// same-ID entries installed by anything else are left untouched
/// (`docs/agents/reference/HOT_RELOAD.md`, "The user application layer").
/// The installer and Settings both decide ownership here and through [`Installation::follow`].
pub fn owns(app: &InstalledApplication, entry: &LayerEntry) -> bool {
    owns_identity(
        app.installed.as_deref(),
        app.installed_inputs.as_deref(),
        entry,
    )
}

pub fn owns_identity(
    installed: Option<&str>,
    installed_inputs: Option<&str>,
    entry: &LayerEntry,
) -> bool {
    installed == Some(entry.build_id.as_str()) && installed_inputs == entry.build_inputs.as_deref()
}

#[derive(Debug)]
pub enum ForgetError {
    /// The record could not be settled on disk, so its kept builds stay.
    Unsettled(io::Error),
    Unforgotten(io::Error),
}

impl fmt::Display for ForgetError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsettled(error) => write!(
                formatter,
                "the record of what was installed could not be settled on disk ({error})"
            ),
            Self::Unforgotten(error) => write!(
                formatter,
                "the record of what was installed could not be deleted ({error})"
            ),
        }
    }
}

#[derive(Debug)]
pub struct Forgotten {
    /// Why the clone's installation hold could not be released, when it could
    /// not: the clone then stays until a later pass releases it.
    pub hold_unreleased: Option<io::Error>,
}

/// Settle and delete the record and kept builds of an unlisted repository `name`, then release the
/// clone's installation hold (caller must hold `held`).
/// Called by both the installer and Settings only after owned entries have left the layer;
/// forgetting sooner would strand those entries in the layer.
pub fn forget_removed(
    locations: &Locations,
    name: &RepositoryName,
    held: &HeldLock,
) -> Result<Forgotten, ForgetError> {
    settle(locations, name, held).map_err(ForgetError::Unsettled)?;
    forget(locations, name, held).map_err(ForgetError::Unforgotten)?;
    let hold_unreleased =
        holds::release(locations, name, HoldKind::Installation, INSTALLATION_HOLDER).err();
    Ok(Forgotten { hold_unreleased })
}

#[derive(Debug, PartialEq, Eq)]
pub enum Uninstalled {
    NothingRecorded,
    /// The entries its record owned left the layer, and the record and its
    /// kept builds are forgotten.
    Forgotten,
}

#[derive(Debug)]
pub enum NotUninstalled {
    Listed,
    /// The installation lock is held, by a Mutator's pass or handover
    /// installing or removing, or the broker is busy with another change.
    /// The same press a moment later can succeed.
    Busy,
    /// The record cannot be read, so which entries it owns is not known.
    Unreadable(InstallationError),
    Failed(String),
}

/// Caller must NOT hold the configuration lock (acquires the installation lock; configuration lock
/// is innermost).
pub fn uninstall_removed(
    locations: &Locations,
    layer: &dyn UserLayer,
    name: &RepositoryName,
) -> Result<Uninstalled, NotUninstalled> {
    // An unreadable list changes nothing, so a typo never uninstalls.
    match configuration::read(locations) {
        Ok(listed) if listed.repository(name).is_some() => return Err(NotUninstalled::Listed),
        Ok(_) => {}
        Err(error) => return Err(NotUninstalled::Failed(error.to_string())),
    }
    let held = match lock::acquire(
        &lock::installation_lock(locations),
        LockPurpose::Installation,
        Wait::No,
    ) {
        Ok(Some(held)) => held,
        Ok(None) => return Err(NotUninstalled::Busy),
        Err(error) => return Err(NotUninstalled::Failed(error.to_string())),
    };
    let mut installation = match read(locations, name) {
        Ok(None) => return Ok(Uninstalled::NothingRecorded),
        Ok(Some(installation)) => installation,
        Err(error) => return Err(NotUninstalled::Unreadable(error)),
    };
    // A pass only ever clears what an unlisted repository's record owns, so
    // a record that holds nothing owns nothing in the layer.
    if installation.holds_any() {
        let refused = |refusal: LayerRefusal| match refusal {
            LayerRefusal::Busy(_) => NotUninstalled::Busy,
            other => NotUninstalled::Failed(other.detail().to_owned()),
        };
        let layer_now = layer.read().map_err(refused)?;
        installation.follow(&layer_now);
        let removed = installation
            .installed()
            .map(|(identifier, _)| identifier.to_owned())
            .chain(installation.removed.keys().cloned())
            .collect::<std::collections::BTreeSet<_>>();
        if !removed.is_empty() {
            layer
                .change(&LayerChange {
                    removed,
                    ..LayerChange::default()
                })
                .map_err(refused)?;
        }
    }
    forget_removed(locations, name, &held)
        .map_err(|error| NotUninstalled::Failed(error.to_string()))?;
    Ok(Uninstalled::Forgotten)
}

pub fn recorded(locations: &Locations) -> io::Result<Vec<RepositoryName>> {
    let entries = match fs::read_dir(locations.installed()) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry?;
        if let Some(name) = entry
            .file_name()
            .to_str()
            .and_then(|leaf| RepositoryName::parse(leaf).ok())
        {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

fn require_installation_lock(held: &HeldLock) -> io::Result<()> {
    if held.purpose() == LockPurpose::Installation {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "changing what is installed needs the installation lock",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lock::{self, Wait};

    fn setup() -> (tempfile::TempDir, Locations, RepositoryName, HeldLock) {
        let home = tempfile::tempdir().unwrap();
        let locations = Locations::under_home(home.path());
        let name = RepositoryName::parse("apps").unwrap();
        let held = lock::acquire(
            &lock::installation_lock(&locations),
            LockPurpose::Installation,
            Wait::No,
        )
        .unwrap()
        .unwrap();
        (home, locations, name, held)
    }

    fn application(build: &str, installed: Option<&str>) -> InstalledApplication {
        InstalledApplication {
            title: "Sketchpad".to_owned(),
            build: build.to_owned(),
            build_inputs: None,
            installed_inputs: None,
            kept: "0123456789abcdef".to_owned(),
            installed: installed.map(str::to_owned),
            offered: true,
        }
    }

    #[test]
    fn a_record_is_written_whole_read_back_and_forgotten() {
        let (_home, locations, name, held) = setup();
        assert_eq!(read(&locations, &name).unwrap(), None);
        assert!(recorded(&locations).unwrap().is_empty());
        let mut installation = Installation::default();
        installation.applications.insert(
            "sketchpad".to_owned(),
            application(&"a".repeat(40), Some(&"a".repeat(40))),
        );
        installation
            .removed
            .insert("old".to_owned(), "b".repeat(40));
        installation.refused.insert(
            "c".repeat(40),
            RefusedChange {
                change: "d".repeat(64),
                at_unix_ms: 7,
                message: "There is no room for Sketchpad.".to_owned(),
                detail: None,
            },
        );
        write(&locations, &name, &mut installation, &held).unwrap();
        assert_eq!(read(&locations, &name).unwrap(), Some(installation.clone()));
        assert!(installation.holds_any());
        assert_eq!(
            installation
                .installed()
                .map(|(id, _)| id)
                .collect::<Vec<_>>(),
            ["sketchpad"]
        );
        assert_eq!(recorded(&locations).unwrap(), std::slice::from_ref(&name));
        let text = fs::read_to_string(record_path(&locations, &name)).unwrap();
        assert!(text.contains("\"schema\": 1"), "{text}");
        forget(&locations, &name, &held).unwrap();
        assert_eq!(read(&locations, &name).unwrap(), None);
        assert!(recorded(&locations).unwrap().is_empty());
        forget(&locations, &name, &held).unwrap();
    }

    #[test]
    fn obsolete_refusals_are_pruned_without_losing_ownership() {
        let (_home, locations, name, held) = setup();
        let mut record = Installation::default();
        record.applications.insert(
            "sketchpad".into(),
            application("current", Some("installed")),
        );
        for build in ["old", "current"] {
            record.refused.insert(
                build.into(),
                RefusedChange {
                    change: "change".into(),
                    at_unix_ms: 1,
                    message: "refused".into(),
                    detail: None,
                },
            );
        }
        write(&locations, &name, &mut record, &held).unwrap();
        assert_eq!(record.refused.keys().collect::<Vec<_>>(), ["current"]);
        assert_eq!(read(&locations, &name).unwrap(), Some(record));
    }

    #[test]
    fn oversized_retry_cache_drops_oldest_then_build_key_and_counts_newline() {
        let (_home, locations, name, held) = setup();
        let mut record = Installation::default();
        for (build, at) in [("a", 2), ("b", 1), ("c", 1)] {
            record
                .applications
                .insert(build.into(), application(build, Some(build)));
            record.refused.insert(
                build.into(),
                RefusedChange {
                    change: "change".into(),
                    at_unix_ms: at,
                    message: "x".repeat(100_000),
                    detail: None,
                },
            );
        }
        write(&locations, &name, &mut record, &held).unwrap();
        assert_eq!(record.refused.keys().collect::<Vec<_>>(), ["a", "c"]);
        assert_eq!(record.applications.len(), 3);
        assert_eq!(read(&locations, &name).unwrap(), Some(record.clone()));
        let size = record_bytes(&record).len();
        record
            .refused
            .get_mut("c")
            .unwrap()
            .message
            .push_str(&"x".repeat(MAX_INSTALLATION_BYTES as usize - size));
        assert_eq!(record_bytes(&record).len() as u64, MAX_INSTALLATION_BYTES);
        write(&locations, &name, &mut record, &held).unwrap();
        assert_eq!(record.refused.len(), 2);
        record.refused.get_mut("c").unwrap().message.push('x');
        write(&locations, &name, &mut record, &held).unwrap();
        assert_eq!(record.refused.keys().collect::<Vec<_>>(), ["a"]);
    }

    #[test]
    fn oversized_ownership_keeps_previous_bytes_and_creates_nothing() {
        let (_home, locations, name, held) = setup();
        let mut record = Installation::default();
        let mut app = application("build", Some("installed"));
        app.title = "x".repeat(MAX_INSTALLATION_BYTES as usize);
        record.applications.insert("sketchpad".into(), app);
        assert!(write(&locations, &name, &mut record, &held).is_err());
        assert!(!locations.installation_directory(&name).exists());
        let mut old = Installation::default();
        write(&locations, &name, &mut old, &held).unwrap();
        let bytes = fs::read(record_path(&locations, &name)).unwrap();
        let error = write(&locations, &name, &mut record, &held).unwrap_err();
        assert!(error.to_string().contains("ownership record alone"));
        assert_eq!(fs::read(record_path(&locations, &name)).unwrap(), bytes);
    }

    #[test]
    fn nothing_installed_keeps_no_clone() {
        let mut installation = Installation::default();
        assert!(!installation.holds_any());
        installation
            .applications
            .insert("sketchpad".to_owned(), application(&"a".repeat(40), None));
        assert!(
            !installation.holds_any(),
            "a good build the layer does not hold keeps nothing"
        );
        assert_eq!(installation.installed().count(), 0);
    }

    #[test]
    fn only_the_installation_lock_changes_a_record() {
        let (_home, locations, name, _held) = setup();
        let other = lock::acquire(
            &lock::status_lock(&locations),
            LockPurpose::StatusWrite,
            Wait::No,
        )
        .unwrap()
        .unwrap();
        assert!(write(&locations, &name, &mut Installation::default(), &other).is_err());
        assert!(forget(&locations, &name, &other).is_err());
        assert!(!locations.installation_directory(&name).exists());
    }

    #[test]
    fn a_newer_or_damaged_record_is_reported_as_exactly_that() {
        let (_home, locations, name, _held) = setup();
        fs::create_dir_all(locations.installation_directory(&name)).unwrap();
        let path = record_path(&locations, &name);
        seeddesk_atomic_file::write(&path, "{\"schema\": 2, \"more\": 1}").unwrap();
        assert!(matches!(
            read(&locations, &name),
            Err(InstallationError::NewerSchema(2))
        ));
        seeddesk_atomic_file::write(&path, "{ damaged").unwrap();
        assert!(matches!(
            read(&locations, &name),
            Err(InstallationError::Malformed(_))
        ));
        let escaping = serde_json::json!({
            "schema": 1,
            "applications": {
                "sketchpad": { "title": "S", "build": "b", "kept": "../../x" }
            }
        });
        seeddesk_atomic_file::write(&path, escaping.to_string()).unwrap();
        assert!(
            matches!(
                read(&locations, &name),
                Err(InstallationError::Malformed(_))
            ),
            "a kept build is one directory of the repository's own"
        );
    }

    #[test]
    fn a_kept_build_is_sixteen_lowercase_hex_digits() {
        assert!(valid_kept("0123456789abcdef"));
        for kept in [
            "",
            "0123456789ABCDEF",
            "0123456789abcde",
            "../0123456789abc",
        ] {
            assert!(!valid_kept(kept), "{kept:?}");
        }
    }

    #[test]
    fn what_an_installed_build_declares_is_read_from_its_kept_catalogue() {
        let (_home, locations, name, _held) = setup();
        let commit = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let installed = application(commit, Some(commit));
        assert_eq!(
            installed_asks(&locations, &name, "sketchpad", &installed),
            None
        );
        let kept = builds(&locations, &name).join(&installed.kept);
        fs::create_dir_all(&kept).unwrap();
        seeddesk_atomic_file::write(
            kept.join(KEPT_CATALOG),
            format!(
                r#"{{"schema": 12, "build_id": "{commit}", "applications": [
                    {{"id": "sketchpad", "title": "Sketchpad", "background": true,
                      "noninteractive": true, "icon_png": "",
                      "capabilities": {{"network": {{"mode": "internet"}}, "midi": true}}}}
                ]}}"#
            ),
        )
        .unwrap();
        let asks = installed_asks(&locations, &name, "sketchpad", &installed).unwrap();
        assert!(asks.background && asks.noninteractive);
        assert_eq!(
            asks.capabilities.network,
            crate::capabilities::NetworkCapability::Internet
        );
        assert!(asks.capabilities.midi);
        assert_eq!(installed_asks(&locations, &name, "other", &installed), None);
        // A record whose installed build is not the one kept, or that holds
        // none, says nothing about what runs.
        let other = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        assert_eq!(
            installed_asks(
                &locations,
                &name,
                "sketchpad",
                &application(commit, Some(other))
            ),
            None
        );
        assert_eq!(
            installed_asks(&locations, &name, "sketchpad", &application(commit, None)),
            None
        );
    }

    mod uninstalling {
        use super::super::*;
        use crate::{
            fake_layer::{FakeApplication, FakeLayer},
            holds::{Binding, HoldOutcome},
            lock::{self, Wait},
        };

        const BUILD: &str = "1111111111111111111111111111111111111111";
        const OTHER: &str = "2222222222222222222222222222222222222222";

        fn removed() -> (tempfile::TempDir, Locations, RepositoryName, FakeLayer) {
            let home = tempfile::tempdir().unwrap();
            let locations = Locations::under_home(home.path());
            let name = RepositoryName::parse("apps").unwrap();
            fs::create_dir_all(locations.clone_directory(&name)).unwrap();
            assert_eq!(
                holds::hold(
                    &locations,
                    &name,
                    HoldKind::Installation,
                    INSTALLATION_HOLDER,
                    Binding::Durable,
                    1
                )
                .unwrap(),
                HoldOutcome::Held
            );
            let mut record = Installation::default();
            record.applications.insert(
                "notes".to_owned(),
                InstalledApplication {
                    title: "Notes".to_owned(),
                    build: BUILD.to_owned(),
                    build_inputs: Some("a".repeat(64)),
                    kept: "0123456789abcdef".to_owned(),
                    installed: Some(BUILD.to_owned()),
                    installed_inputs: Some("a".repeat(64)),
                    offered: true,
                },
            );
            record.removed.insert("old".to_owned(), OTHER.to_owned());
            write_record(&locations, &name, &mut record);
            fs::create_dir_all(builds(&locations, &name).join("0123456789abcdef")).unwrap();
            let layer = FakeLayer::new(48);
            layer.hold(
                FakeApplication::new("notes", "Notes"),
                BUILD,
                Some(&"a".repeat(64)),
            );
            layer.hold(FakeApplication::new("old", "Old"), OTHER, None);
            layer.hold(FakeApplication::new("elsewhere", "Elsewhere"), BUILD, None);
            (home, locations, name, layer)
        }

        fn write_record(locations: &Locations, name: &RepositoryName, record: &mut Installation) {
            let held = lock::acquire(
                &lock::installation_lock(locations),
                LockPurpose::Installation,
                Wait::No,
            )
            .unwrap()
            .unwrap();
            write(locations, name, record, &held).unwrap();
        }

        fn installation_held(locations: &Locations, name: &RepositoryName) -> bool {
            holds::has_hold(locations, name, HoldKind::Installation, INSTALLATION_HOLDER).unwrap()
        }

        #[test]
        fn the_entries_a_removed_repository_owns_leave_the_layer_and_its_record_is_forgotten() {
            let (_home, locations, name, layer) = removed();
            assert_eq!(
                uninstall_removed(&locations, &layer, &name).unwrap(),
                Uninstalled::Forgotten
            );
            assert_eq!(
                layer.state().changes,
                vec![LayerChange {
                    removed: ["notes".to_owned(), "old".to_owned()].into(),
                    ..LayerChange::default()
                }],
                "one removal-only change"
            );
            assert_eq!(
                layer.builds().into_keys().collect::<Vec<_>>(),
                ["elsewhere"],
                "what the record does not own stays"
            );
            assert!(!locations.installation_directory(&name).exists());
            assert!(!installation_held(&locations, &name));
            assert_eq!(
                uninstall_removed(&locations, &layer, &name).unwrap(),
                Uninstalled::NothingRecorded
            );
        }

        #[test]
        fn an_entry_of_the_same_id_the_record_does_not_own_stays() {
            let (_home, locations, name, layer) = removed();
            layer.mutate_entry("notes", |held| held.build = "by-hand".to_owned());
            assert_eq!(
                uninstall_removed(&locations, &layer, &name).unwrap(),
                Uninstalled::Forgotten
            );
            assert_eq!(
                layer.builds(),
                [
                    ("elsewhere".to_owned(), BUILD.to_owned()),
                    ("notes".to_owned(), "by-hand".to_owned())
                ]
                .into()
            );
        }

        #[test]
        fn a_busy_unreachable_or_refusing_layer_leaves_the_record_and_the_layer_as_they_were() {
            type Arrange = fn(&FakeLayer);
            type Expected = fn(&NotUninstalled) -> bool;
            let cases: [(Arrange, Expected); 3] = [
                (
                    |layer| layer.state().busy = 1,
                    |answer| matches!(answer, NotUninstalled::Busy),
                ),
                (
                    |layer| layer.state().unreachable = true,
                    |answer| matches!(answer, NotUninstalled::Failed(_)),
                ),
                (
                    |layer| layer.state().refusing = Some("no".to_owned()),
                    |answer| matches!(answer, NotUninstalled::Failed(detail) if detail == "no"),
                ),
            ];
            for (arrange, expected) in cases {
                let (_home, locations, name, layer) = removed();
                let before = (read(&locations, &name).unwrap(), layer.builds());
                arrange(&layer);
                let answer = uninstall_removed(&locations, &layer, &name).unwrap_err();
                assert!(expected(&answer), "{answer:?}");
                assert_eq!((read(&locations, &name).unwrap(), layer.builds()), before);
                assert!(installation_held(&locations, &name));
            }
        }

        #[test]
        fn a_held_installation_lock_answers_busy_without_asking_the_layer() {
            let (_home, locations, name, layer) = removed();
            let _held = lock::acquire(
                &lock::installation_lock(&locations),
                LockPurpose::Installation,
                Wait::No,
            )
            .unwrap()
            .unwrap();
            assert!(matches!(
                uninstall_removed(&locations, &layer, &name),
                Err(NotUninstalled::Busy)
            ));
            let reads = layer.state().reads;
            assert_eq!((reads, layer.changes()), (0, 0));
            assert!(read(&locations, &name).unwrap().is_some());
        }

        #[test]
        fn a_record_with_nothing_installed_is_forgotten_without_asking_the_layer() {
            let (_home, locations, name, layer) = removed();
            let mut record = read(&locations, &name).unwrap().unwrap();
            record.applications.get_mut("notes").unwrap().installed = None;
            record.removed.clear();
            write_record(&locations, &name, &mut record);
            assert_eq!(
                uninstall_removed(&locations, &layer, &name).unwrap(),
                Uninstalled::Forgotten
            );
            let reads = layer.state().reads;
            assert_eq!((reads, layer.changes()), (0, 0));
            assert!(!locations.installation_directory(&name).exists());
        }

        #[test]
        fn a_listed_repository_or_an_unreadable_record_is_left_alone() {
            let (_home, locations, name, layer) = removed();
            seeddesk_atomic_file::write(record_path(&locations, &name), "{").unwrap();
            assert!(matches!(
                uninstall_removed(&locations, &layer, &name),
                Err(NotUninstalled::Unreadable(InstallationError::Malformed(_)))
            ));
            // A listed repository's record is its own. The list cannot name a
            // repository while a record of its name is kept, so the record is
            // put back once it does.
            let kept = locations.home().join("kept");
            fs::rename(locations.installation_directory(&name), &kept).unwrap();
            // Its clone would be another address's to the add, which would
            // number the name.
            fs::remove_dir_all(locations.clone_directory(&name)).unwrap();
            crate::configuration::add(&locations, "https://example.invalid/team/apps.git", None)
                .unwrap();
            fs::rename(&kept, locations.installation_directory(&name)).unwrap();
            assert!(matches!(
                uninstall_removed(&locations, &layer, &name),
                Err(NotUninstalled::Listed)
            ));
            assert_eq!(layer.builds().len(), 3);
            assert!(record_path(&locations, &name).exists());
        }
    }
}

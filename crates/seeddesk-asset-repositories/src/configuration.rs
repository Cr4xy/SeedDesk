//! Which repositories the person added: `~/.config/seeddesk/app-repositories.json`.
//!
//! ```json
//! {
//!   "schema": 2,
//!   "repositories": [
//!     { "name": "our-apps", "url": "https://example.invalid/team/our-apps.git", "trust": "co_dev" },
//!     {
//!       "name": "tools",
//!       "url": "git@example.invalid:me/tools.git",
//!       "branch": "stable",
//!       "trust": "external",
//!       "approved_commit": "<commit>"
//!     }
//!   ]
//! }
//! ```
//!
//! Each repository has a [`RepositoryName`], the address Git clones it from,
//! optionally the branch to keep checked out — without one, the clone
//! follows the repository's own default branch — and its [`RepositoryTrust`]:
//! whether the person develops it together with SeedDesk or takes it from
//! somebody else. An external repository may name the one commit the person
//! approved. An address never holds a sign-in: one pasted with it is kept in
//! the [`credentials`] file instead.
//!
//! Format 1 had no trust. Every repository a format-1 file lists was added
//! by the person before trust existed, to develop beside SeedDesk, so it is
//! read as [`RepositoryTrust::CoDev`] with no approved commit, and written
//! back as format 2 by the next change. A format-2 file names every
//! repository's trust: one without it is refused rather than guessed.
//! The file is written whole, under [`LockPurpose::ConfigurationWrite`], so
//! two changes made at once both survive, readable only by the person's
//! account, and synced before it takes its name, because it is the person's
//! own choice rather than anything SeedDesk can work out again.
//!
//! A file this version cannot read is never written over: a change made while
//! it is unreadable is refused and says why, so a hand edit with a typo or a
//! newer SeedDesk's format is never lost. Fields this version does not know
//! are refused for the same reason; a format that adds one is a new schema.

use crate::{
    approvals,
    capabilities::RepositoryRiskProfile,
    credentials::{self, KeepError},
    locations::Locations,
    lock::{self, LockPurpose, Wait},
    name::{self, RepositoryName},
    private_files,
    remote::{self, Refusal},
    status,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fmt, fs,
    io::{self, Read, Write},
    path::PathBuf,
};

pub const CONFIGURATION_SCHEMA: u32 = 2;

/// The format before trust existed, still read.
const LEGACY_CONFIGURATION_SCHEMA: u32 = 1;

/// The most repositories one configuration lists: far more than a person
/// keeps apps in, and few enough for one Settings page to list them all.
pub const MAX_REPOSITORIES: usize = 32;

pub const MAX_CONFIGURATION_BYTES: u64 = 256 * 1024;

pub const MAX_URL_BYTES: usize = 2048;

pub const MAX_BRANCH_BYTES: usize = 255;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepositoryTrust {
    /// Somebody else's repository the person takes apps from: SeedDesk's own
    /// gates never build or test it, and only a commit the person approved
    /// is meant to be built for them.
    External,
    /// A repository the person develops together with SeedDesk: chats work
    /// in it and SeedDesk's gates build and test its apps with every change.
    CoDev,
}

impl RepositoryTrust {
    pub fn is_external(self) -> bool {
        self == Self::External
    }

    pub fn is_co_dev(self) -> bool {
        self == Self::CoDev
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryEntry {
    pub name: RepositoryName,
    /// The address Git clones and fetches it from, without a sign-in.
    pub url: String,
    /// The branch to keep checked out, or `None` for the repository's own
    /// default branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub trust: RepositoryTrust,
    /// For an external repository, the exact commit the person approved;
    /// `None` while they approved none. A co-developed one names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved_commit: Option<String>,
}

/// Every repository the person added, in the order they added them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Configuration {
    pub repositories: Vec<RepositoryEntry>,
}

impl Configuration {
    pub fn repository(&self, name: &RepositoryName) -> Option<&RepositoryEntry> {
        self.repositories.iter().find(|entry| &entry.name == name)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema: u32,
    repositories: Vec<RepositoryEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyDocument {
    #[allow(dead_code)]
    schema: u32,
    repositories: Vec<LegacyEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyEntry {
    name: RepositoryName,
    url: String,
    #[serde(default)]
    branch: Option<String>,
}

impl From<LegacyEntry> for RepositoryEntry {
    /// Every repository listed before trust existed is the person's own.
    fn from(entry: LegacyEntry) -> Self {
        Self {
            name: entry.name,
            url: entry.url,
            branch: entry.branch,
            trust: RepositoryTrust::CoDev,
            approved_commit: None,
        }
    }
}

/// Only the schema, read before anything else, so a newer format is reported
/// as exactly that rather than as a field this version does not know.
#[derive(Deserialize)]
struct Schema {
    schema: u32,
}

#[derive(Debug)]
pub enum ConfigurationError {
    Unreadable(io::Error),
    TooLarge,
    Malformed(String),
    NewerSchema(u32),
    Invalid(String),
}

impl fmt::Display for ConfigurationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable(error) => write!(formatter, "it could not be read ({error})"),
            Self::TooLarge => write!(
                formatter,
                "it is larger than the {MAX_CONFIGURATION_BYTES} bytes SeedDesk reads"
            ),
            Self::Malformed(detail) => write!(formatter, "it is not valid ({detail})"),
            Self::NewerSchema(schema) => write!(
                formatter,
                "it was written by a newer SeedDesk (format {schema}, this one reads format {CONFIGURATION_SCHEMA})"
            ),
            Self::Invalid(problem) => formatter.write_str(problem),
        }
    }
}

impl std::error::Error for ConfigurationError {}

/// Read the configuration. A missing file lists no repository.
pub fn read(locations: &Locations) -> Result<Configuration, ConfigurationError> {
    let path = locations.configuration();
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(Configuration::default())
        }
        Err(error) => return Err(ConfigurationError::Unreadable(error)),
    };
    let mut bytes = Vec::new();
    file.take(MAX_CONFIGURATION_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(ConfigurationError::Unreadable)?;
    if bytes.len() as u64 > MAX_CONFIGURATION_BYTES {
        return Err(ConfigurationError::TooLarge);
    }
    parse(&bytes)
}

/// The configuration `bytes` hold, checked whole. A format-1 file is read
/// with every repository [`RepositoryTrust::CoDev`].
pub fn parse(bytes: &[u8]) -> Result<Configuration, ConfigurationError> {
    let malformed = |error: serde_json::Error| ConfigurationError::Malformed(error.to_string());
    let schema: Schema = serde_json::from_slice(bytes).map_err(malformed)?;
    let repositories = match schema.schema {
        CONFIGURATION_SCHEMA => {
            serde_json::from_slice::<Document>(bytes)
                .map_err(malformed)?
                .repositories
        }
        LEGACY_CONFIGURATION_SCHEMA => serde_json::from_slice::<LegacyDocument>(bytes)
            .map_err(malformed)?
            .repositories
            .into_iter()
            .map(RepositoryEntry::from)
            .collect(),
        newer if newer > CONFIGURATION_SCHEMA => {
            return Err(ConfigurationError::NewerSchema(newer))
        }
        other => {
            return Err(ConfigurationError::Malformed(format!(
                "format {other} is not one SeedDesk wrote"
            )))
        }
    };
    let configuration = Configuration { repositories };
    validate(&configuration).map_err(ConfigurationError::Invalid)?;
    Ok(configuration)
}

pub fn validate(configuration: &Configuration) -> Result<(), String> {
    if configuration.repositories.len() > MAX_REPOSITORIES {
        return Err(format!(
            "it lists more than the {MAX_REPOSITORIES} repositories SeedDesk keeps"
        ));
    }
    let mut names = BTreeSet::new();
    for entry in &configuration.repositories {
        if !names.insert(&entry.name) {
            return Err(format!("it names two repositories “{}”", entry.name));
        }
        validate_url(&entry.url).map_err(|problem| format!("“{}”: {problem}", entry.name))?;
        if let Some(branch) = &entry.branch {
            validate_branch(branch).map_err(|problem| format!("“{}”: {problem}", entry.name))?;
        }
        if let Some(commit) = &entry.approved_commit {
            validate_commit(commit).map_err(|problem| format!("“{}”: {problem}", entry.name))?;
        }
    }
    Ok(())
}

/// Whether `text` names one exact commit: 40 or 64 lowercase hexadecimal
/// digits, as Git writes a SHA-1 or SHA-256 object name in full.
pub use seeddesk_asset_approvals::is_valid_commit;

fn validate_commit(commit: &str) -> Result<(), String> {
    if is_valid_commit(commit) {
        Ok(())
    } else {
        Err("an approved commit is written as the commit's full name, 40 or 64 lowercase hexadecimal digits".to_owned())
    }
}

pub fn render(configuration: &Configuration) -> Vec<u8> {
    let document = Document {
        schema: CONFIGURATION_SCHEMA,
        repositories: configuration.repositories.clone(),
    };
    let mut bytes = serde_json::to_vec_pretty(&document).expect("a configuration is plain data");
    bytes.push(b'\n');
    bytes
}

/// Checks Git-safe URL syntax (non-empty, within MAX_URL_BYTES, no control chars, not readable by
/// Git as an option).
/// Policy filtering is in remote::check_address (applied by add); config load preserves refused
/// addresses for the guardian to report.
pub fn validate_url(url: &str) -> Result<(), String> {
    if url.is_empty() {
        return Err("enter the repository's address".to_owned());
    }
    if url.len() > MAX_URL_BYTES {
        return Err(format!(
            "an address is at most {MAX_URL_BYTES} characters long"
        ));
    }
    if url.starts_with('-') {
        return Err("an address cannot start with a dash".to_owned());
    }
    if url.chars().any(char::is_control) {
        return Err("an address cannot hold control characters".to_owned());
    }
    Ok(())
}

/// Whether `branch` is a branch name Git accepts (`git check-ref-format
/// --branch`'s rules), so a mistyped one is refused when it is entered rather
/// than when the clone is made.
pub fn validate_branch(branch: &str) -> Result<(), String> {
    let refused = || Err(format!("“{branch}” is not a branch name Git accepts"));
    if branch.is_empty() || branch.len() > MAX_BRANCH_BYTES || branch == "@" {
        return refused();
    }
    if branch.starts_with(['-', '/'])
        || branch.ends_with(['/', '.'])
        || branch.contains("..")
        || branch.contains("//")
        || branch.contains("@{")
    {
        return refused();
    }
    if branch.chars().any(|character| {
        character.is_control()
            || matches!(
                character,
                ' ' | '~' | '^' | ':' | '?' | '*' | '[' | '\\' | '\u{7f}'
            )
    }) {
        return refused();
    }
    if branch
        .split('/')
        .any(|part| part.starts_with('.') || part.ends_with(".lock"))
    {
        return refused();
    }
    Ok(())
}

#[derive(Debug)]
pub enum ChangeError {
    Url(String),
    Address(Refusal),
    Signin(String),
    Branch(String),
    Commit(String),
    AlreadyListed(RepositoryName),
    Full,
    /// The configuration on disk could not be read, so nothing was written
    /// over it.
    Unreadable(ConfigurationError),
    Io(io::Error),
    /// The sign-in taken out of the address could not be kept, so nothing
    /// was added.
    Credentials(KeepError),
    /// Refused because an earlier repository of this name still has an installation record;
    /// adopting its builds could run them under a new commit's approval.
    /// unreadable explains why the record could not be read if applicable; folder is the directory
    /// holding it.
    EarlierInstallation {
        name: RepositoryName,
        unreadable: Option<String>,
        folder: PathBuf,
    },
}

impl fmt::Display for ChangeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Url(problem)
            | Self::Signin(problem)
            | Self::Branch(problem)
            | Self::Commit(problem) => {
                let mut problem = problem.clone();
                if let Some(first) = problem.get(..1) {
                    let first = first.to_uppercase();
                    problem.replace_range(..1, &first);
                }
                write!(formatter, "{problem}.")
            }
            Self::Address(refusal) => write!(formatter, "{refusal}"),
            Self::AlreadyListed(name) => write!(
                formatter,
                "That repository is already in the list, as “{name}”."
            ),
            Self::Full => write!(
                formatter,
                "The list already holds the {MAX_REPOSITORIES} repositories SeedDesk keeps. Remove one first."
            ),
            Self::Unreadable(error) => write!(
                formatter,
                "Nothing was changed, because the Asset Repositories configuration on this computer cannot be used: {error}."
            ),
            Self::Io(error) => write!(
                formatter,
                "The Asset Repositories configuration could not be saved: {error}."
            ),
            Self::Credentials(error) => write!(
                formatter,
                "The sign-in in the address could not be saved, so the repository was not added: {error}."
            ),
            Self::EarlierInstallation {
                name,
                unreadable: None,
                ..
            } => write!(
                formatter,
                "SeedDesk is still taking away the apps it installed for “{name}”, a repository removed from the list; add it again once the Mutator has done that."
            ),
            Self::EarlierInstallation {
                name,
                unreadable: Some(detail),
                folder,
            } => write!(
                formatter,
                "SeedDesk adds no repository called “{name}”: its record of what it installed for an earlier repository of that name, in {}, cannot be used, because {detail}, so SeedDesk cannot take those apps out.",
                folder.display()
            ),
        }
    }
}

impl std::error::Error for ChangeError {}

/// Adds url on branch (or the repository's default branch if empty/None) as
/// RepositoryTrust::External.
/// Defaults to External so a repository not explicitly marked as the person's own never joins
/// SeedDesk's gates.
pub fn add(
    locations: &Locations,
    url: &str,
    branch: Option<&str>,
) -> Result<RepositoryEntry, ChangeError> {
    add_with_trust(locations, url, branch, RepositoryTrust::External)
}

/// Adds url (empty/None branch = default) with trust and no approved commit after
/// remote::check_address; strips HTTPS sign-ins into credentials before writing config (re-adding
/// an existing url+branch with a sign-in updates credentials only, preserving
/// trust/approved_commit).
/// Names are numbered to avoid colliding with listed repos or unrelated existing clone dirs (e.g. a
/// retiring clone in use), and any EarlierInstallation record causes refusal regardless of trust or
/// address.
pub fn add_with_trust(
    locations: &Locations,
    url: &str,
    branch: Option<&str>,
    trust: RepositoryTrust,
) -> Result<RepositoryEntry, ChangeError> {
    match add_entry(locations, url, branch, trust, |_| false)? {
        Added::Entry(entry) => Ok(entry),
        Added::EarlierData(_) => unreachable!("every name is accepted"),
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Added {
    Entry(RepositoryEntry),
    /// Nothing was added: the repository would be called this, and a
    /// repository of that name removed earlier left data its apps would
    /// reach ([`earlier_data`]).
    EarlierData(RepositoryName),
}

/// Checks whether app data from an earlier repository of name still exists in app_data_directory.
/// App private homes and files the person let them open are keyed by repository name, so a new
/// repository given that name reaches them.
#[must_use]
pub fn earlier_data(locations: &Locations, name: &RepositoryName) -> bool {
    fs::symlink_metadata(locations.app_data_directory(name)).is_ok()
}

/// Like add_with_trust, but if the chosen name has earlier_data and accepted != Some(&name), aborts
/// and returns Added::EarlierData(name) so the person can confirm before new apps reach old data.
/// Name selection runs under the same lock as the add so the confirmed name matches the assigned
/// one; EarlierInstallation is still refused first.
pub fn add_unless_earlier_data(
    locations: &Locations,
    url: &str,
    branch: Option<&str>,
    trust: RepositoryTrust,
    accepted: Option<&RepositoryName>,
) -> Result<Added, ChangeError> {
    add_entry(locations, url, branch, trust, |name| {
        accepted != Some(name) && earlier_data(locations, name)
    })
}

fn add_entry(
    locations: &Locations,
    url: &str,
    branch: Option<&str>,
    trust: RepositoryTrust,
    refuse_name: impl Fn(&RepositoryName) -> bool,
) -> Result<Added, ChangeError> {
    let url = url.trim();
    validate_url(url).map_err(ChangeError::Url)?;
    remote::check_address(url).map_err(ChangeError::Address)?;
    let (url, signin) = credentials::separate(url).map_err(ChangeError::Signin)?;
    let url = url.as_str();
    let branch = branch.map(str::trim).filter(|branch| !branch.is_empty());
    if let Some(branch) = branch {
        validate_branch(branch).map_err(ChangeError::Branch)?;
    }
    change(locations, |configuration| {
        if let Some(listed) = configuration
            .repositories
            .iter()
            .find(|entry| entry.url == url && entry.branch.as_deref() == branch)
        {
            // Added again with a sign-in, it replaces the one kept, an
            // expired token say; without one, it is a duplicate.
            let Some(signin) = signin else {
                return Err(ChangeError::AlreadyListed(listed.name.clone()));
            };
            credentials::change_locked(locations, |kept| {
                credentials::keep_for_added(kept, &listed.name, url, Some(signin));
            })
            .map_err(ChangeError::Credentials)?;
            return Ok(Added::Entry(listed.clone()));
        }
        if configuration.repositories.len() >= MAX_REPOSITORIES {
            return Err(ChangeError::Full);
        }
        let recorded = status::read(locations).ok();
        let name = name::unique_name(url, |candidate| {
            configuration.repository(candidate).is_some()
                || (fs::symlink_metadata(locations.clone_directory(candidate)).is_ok()
                    && !recorded.as_ref().is_some_and(|recorded| {
                        recorded
                            .repositories
                            .get(candidate)
                            .is_some_and(|clone| clone.url == url)
                    }))
        });
        // Refuse existing or unreadable installation records so a new repo cannot adopt old builds
        // or orphan old layer entries.
        match crate::installation::read(locations, &name) {
            Ok(None) => {}
            Ok(Some(_)) => {
                return Err(ChangeError::EarlierInstallation {
                    folder: locations.installation_directory(&name),
                    name,
                    unreadable: None,
                })
            }
            Err(error) => {
                return Err(ChangeError::EarlierInstallation {
                    folder: locations.installation_directory(&name),
                    name,
                    unreadable: Some(error.to_string()),
                })
            }
        }
        if refuse_name(&name) {
            return Ok(Added::EarlierData(name));
        }
        let has_signin = signin.is_some();
        match credentials::change_locked(locations, |kept| {
            credentials::keep_for_added(kept, &name, url, signin);
        }) {
            Ok(()) => {}
            // Without a sign-in to keep, an unreadable credential file is no
            // reason to refuse the repository.
            Err(KeepError::Unreadable(_)) if !has_signin => {}
            Err(error) => return Err(ChangeError::Credentials(error)),
        }
        // What the person confirmed deleting when a repository of this name
        // was removed was about that removal, not a later one. A record that
        // cannot be removed confirms only commits they agreed to delete.
        let _ = crate::local_work::forget(locations, &name);
        let entry = RepositoryEntry {
            name,
            url: url.to_owned(),
            branch: branch.map(str::to_owned),
            trust,
            approved_commit: None,
        };
        configuration.repositories.push(entry.clone());
        Ok(Added::Entry(entry))
    })
}

/// Remove the repository called `name`. Answers whether it was listed. Its
/// clone is retired by whoever keeps the clones, once nothing holds it, and
/// any capability approval recorded for it is cleared under the same lock.
pub fn remove(locations: &Locations, name: &RepositoryName) -> Result<bool, ChangeError> {
    change(locations, |configuration| {
        let before = configuration.repositories.len();
        if !configuration
            .repositories
            .iter()
            .any(|entry| &entry.name == name)
        {
            return Ok(false);
        }
        approvals::clear_locked(locations, name).map_err(approvals_error)?;
        configuration
            .repositories
            .retain(|entry| &entry.name != name);
        Ok(configuration.repositories.len() != before)
    })
}

/// Sets name's trust (and approved_commit if External; CoDev always clears approved_commit to
/// None), skipping writes when unchanged.
/// Switching to CoDev or clearing approved_commit to None also clears name's capability approval
/// under the same lock.
pub fn set_trust(
    locations: &Locations,
    name: &RepositoryName,
    trust: RepositoryTrust,
    approved_commit: Option<&str>,
) -> Result<bool, ChangeError> {
    set_trust_with_profile(locations, name, trust, approved_commit, None, 0)
}

/// Like set_trust, atomically recording profile's capability approval under ConfigurationWrite when
/// switching to External with approved_commit; writes approvals before app-repositories.json so
/// failure never leaves an external repo pointing at an unrecorded commit.
/// Because trust changes do not show commit contents, the snapshot blocks theme modules until the
/// person approves the commit again.
pub fn set_trust_with_profile(
    locations: &Locations,
    name: &RepositoryName,
    trust: RepositoryTrust,
    approved_commit: Option<&str>,
    profile: Option<&RepositoryRiskProfile>,
    now_unix_ms: u64,
) -> Result<bool, ChangeError> {
    if let Some(commit) = approved_commit {
        validate_commit(commit).map_err(ChangeError::Commit)?;
    }
    let snapshot = match (trust, approved_commit, profile) {
        (RepositoryTrust::External, Some(commit), Some(profile)) => {
            let profile = profile.without_theme_modules();
            Some(
                profile
                    .approval(commit, &std::collections::BTreeSet::new(), now_unix_ms)
                    .map_err(|problem| {
                        ChangeError::Io(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!("capability approvals: {problem}"),
                        ))
                    })?,
            )
        }
        _ => None,
    };
    change(locations, |configuration| {
        let Some(entry) = configuration
            .repositories
            .iter_mut()
            .find(|entry| &entry.name == name)
        else {
            return Ok(false);
        };
        match trust {
            RepositoryTrust::CoDev => {
                approvals::clear_locked(locations, name).map_err(approvals_error)?;
                entry.trust = RepositoryTrust::CoDev;
                entry.approved_commit = None;
            }
            RepositoryTrust::External => match (approved_commit, snapshot) {
                (Some(commit), Some(snapshot)) => {
                    approvals::record_locked(locations, name, snapshot).map_err(approvals_error)?;
                    entry.trust = RepositoryTrust::External;
                    entry.approved_commit = Some(commit.to_owned());
                }
                (Some(commit), None) => {
                    if entry.trust.is_co_dev() {
                        approvals::clear_locked(locations, name).map_err(approvals_error)?;
                    }
                    entry.trust = RepositoryTrust::External;
                    entry.approved_commit = Some(commit.to_owned());
                }
                (None, _) => {
                    approvals::clear_locked(locations, name).map_err(approvals_error)?;
                    entry.trust = RepositoryTrust::External;
                    entry.approved_commit = None;
                }
            },
        }
        Ok(true)
    })
}

/// Records commit as approved for External repository name; returns Ok(false) unchanged if unlisted
/// or CoDev (whose commits are the person's own work and need no approval).
pub fn approve_commit(
    locations: &Locations,
    name: &RepositoryName,
    commit: &str,
) -> Result<bool, ChangeError> {
    validate_commit(commit).map_err(ChangeError::Commit)?;
    change(locations, |configuration| {
        let Some(entry) = configuration
            .repositories
            .iter_mut()
            .find(|entry| &entry.name == name)
        else {
            return Ok(false);
        };
        if !entry.trust.is_external() {
            return Ok(false);
        }
        entry.approved_commit = Some(commit.to_owned());
        Ok(true)
    })
}

/// Under ConfigurationWrite, writes profile's capability approval snapshot (apps, themes, module
/// digests; new reviews pass empty legacy sighted because the broker checks theme permissions
/// separately) to app-repository-approvals.json before recording commit in configuration.
/// Writing approvals first prevents modifying configuration if approval persistence fails; returns
/// Ok(false) unchanged if name is unlisted or CoDev.
pub fn approve_commit_with_profile(
    locations: &Locations,
    name: &RepositoryName,
    commit: &str,
    profile: &RepositoryRiskProfile,
    sighted: &std::collections::BTreeSet<String>,
    now_unix_ms: u64,
) -> Result<bool, ChangeError> {
    validate_commit(commit).map_err(ChangeError::Commit)?;
    let snapshot = profile
        .approval(commit, sighted, now_unix_ms)
        .map_err(|problem| {
            ChangeError::Io(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("capability approvals: {problem}"),
            ))
        })?;
    change(locations, |configuration| {
        let Some(entry) = configuration
            .repositories
            .iter_mut()
            .find(|entry| &entry.name == name)
        else {
            return Ok(false);
        };
        if !entry.trust.is_external() {
            return Ok(false);
        }
        approvals::record_locked(locations, name, snapshot).map_err(approvals_error)?;
        entry.approved_commit = Some(commit.to_owned());
        Ok(true)
    })
}

fn approvals_error(error: approvals::ApprovalsError) -> ChangeError {
    match error {
        approvals::ApprovalsError::Unreadable(io_error)
        | approvals::ApprovalsError::Io(io_error) => ChangeError::Io(io::Error::new(
            io_error.kind(),
            format!("capability approvals: {io_error}"),
        )),
        other => ChangeError::Io(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("capability approvals: {other}"),
        )),
    }
}

/// Read, change and write back the configuration under its lock. `apply`
/// answers `Ok(value)` to have the change written; nothing is written when it
/// changed nothing.
fn change<T>(
    locations: &Locations,
    apply: impl FnOnce(&mut Configuration) -> Result<T, ChangeError>,
) -> Result<T, ChangeError> {
    let _held = lock::acquire(
        &lock::configuration_lock(locations),
        LockPurpose::ConfigurationWrite,
        Wait::Yes,
    )
    .map_err(ChangeError::Io)?;
    let mut configuration = read(locations).map_err(ChangeError::Unreadable)?;
    let before = configuration.clone();
    let value = apply(&mut configuration)?;
    if configuration != before {
        write(locations, &configuration).map_err(ChangeError::Io)?;
    }
    Ok(value)
}

/// Write `configuration` whole, durably and owner-only, in its owner-only
/// folder. The caller holds the configuration lock.
pub(crate) fn write(locations: &Locations, configuration: &Configuration) -> io::Result<()> {
    private_files::private_directory(locations.configuration_directory())?;
    let mut replacing = private_files::stage(locations.configuration())?;
    replacing.write_all(&render(configuration))?;
    replacing.commit_synced_with_ancestors().map_err(|error| io::Error::new(error.kind(), format!("The configuration save could not be confirmed as durable; the visible record may already have changed: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::{CloneState, RepositoryStatus, Status};

    fn locations() -> (tempfile::TempDir, Locations) {
        let home = tempfile::tempdir().unwrap();
        let locations = Locations::under_home(home.path());
        (home, locations)
    }

    #[test]
    fn a_repository_reaching_data_a_removed_one_left_is_added_only_once_accepted() {
        let (_home, locations) = locations();
        let url = "https://example.invalid/team/notes.git";
        let notes = RepositoryName::parse("notes").unwrap();
        let Added::Entry(first) =
            add_unless_earlier_data(&locations, url, None, RepositoryTrust::External, None)
                .unwrap()
        else {
            panic!("nothing earlier was kept under its name");
        };
        assert_eq!(first.name, notes);
        assert!(remove(&locations, &notes).unwrap());

        fs::create_dir_all(locations.app_data_directory(&notes).join("editor")).unwrap();
        assert!(earlier_data(&locations, &notes));
        assert_eq!(
            add_unless_earlier_data(&locations, url, None, RepositoryTrust::External, None)
                .unwrap(),
            Added::EarlierData(notes.clone())
        );
        assert!(
            read(&locations).unwrap().repositories.is_empty(),
            "nothing is added before the person accepts"
        );
        let other = RepositoryName::parse("other").unwrap();
        assert_eq!(
            add_unless_earlier_data(
                &locations,
                url,
                None,
                RepositoryTrust::External,
                Some(&other)
            )
            .unwrap(),
            Added::EarlierData(notes.clone()),
            "accepting another name accepts nothing"
        );
        let Added::Entry(added) = add_unless_earlier_data(
            &locations,
            url,
            None,
            RepositoryTrust::External,
            Some(&notes),
        )
        .unwrap() else {
            panic!("the accepted name is added");
        };
        assert_eq!(added.name, notes);
        assert_eq!(read(&locations).unwrap().repositories, vec![added]);
    }

    fn write_record(locations: &Locations, name: &RepositoryName, installed: Option<&str>) {
        use crate::installation::{self, Installation, InstalledApplication};
        let held = lock::acquire(
            &lock::installation_lock(locations),
            LockPurpose::Installation,
            Wait::No,
        )
        .unwrap()
        .unwrap();
        let mut record = Installation::default();
        record.applications.insert(
            "sketchpad".to_owned(),
            InstalledApplication {
                title: "Sketchpad".to_owned(),
                build: "a".repeat(40),
                build_inputs: None,
                kept: "0123456789abcdef".to_owned(),
                installed: installed.map(str::to_owned),
                installed_inputs: None,
                offered: true,
            },
        );
        installation::write(locations, name, &mut record, &held).unwrap();
    }

    #[test]
    fn a_name_with_an_earlier_installation_record_is_refused_until_it_is_forgotten() {
        let (_home, locations) = locations();
        let url = "https://example.invalid/team/notes.git";
        let notes = RepositoryName::parse("notes").unwrap();
        let folder = locations.installation_directory(&notes);
        add(&locations, url, None).unwrap();
        assert!(remove(&locations, &notes).unwrap());

        let refused = |locations: &Locations| {
            let first =
                add_unless_earlier_data(locations, url, None, RepositoryTrust::External, None)
                    .unwrap_err();
            let second = add_with_trust(locations, url, None, RepositoryTrust::CoDev).unwrap_err();
            assert!(read(locations).unwrap().repositories.is_empty());
            [first, second]
        };
        for installed in [Some("a".repeat(40)), None] {
            write_record(&locations, &notes, installed.as_deref());
            for error in refused(&locations) {
                assert!(
                    matches!(
                        &error,
                        ChangeError::EarlierInstallation { name, unreadable: None, folder: shown }
                            if name == &notes && shown == &folder
                    ),
                    "{error:?}"
                );
            }
        }

        seeddesk_atomic_file::write(folder.join("installation.json"), "{").unwrap();
        for error in refused(&locations) {
            let ChangeError::EarlierInstallation {
                unreadable: Some(_),
                folder: shown,
                ..
            } = &error
            else {
                panic!("an unreadable record is refused: {error:?}");
            };
            assert_eq!(shown, &folder);
            let text = error.to_string();
            assert!(text.contains(&folder.display().to_string()), "{text}");
            assert!(text.contains(", because it is not valid ("), "{text}");
        }

        // What `installation::forget` does.
        fs::remove_dir_all(&folder).unwrap();
        fs::create_dir_all(locations.app_data_directory(&notes)).unwrap();
        assert_eq!(
            add_unless_earlier_data(&locations, url, None, RepositoryTrust::External, None)
                .unwrap(),
            Added::EarlierData(notes.clone())
        );
        let Added::Entry(added) = add_unless_earlier_data(
            &locations,
            url,
            None,
            RepositoryTrust::External,
            Some(&notes),
        )
        .unwrap() else {
            panic!("the accepted name is added");
        };
        assert_eq!(added.name, notes);
    }

    /// A listed repository's sign-in can still be renewed while it has an
    /// installation record: the record is its own.
    #[test]
    fn a_listed_repository_with_a_record_still_renews_its_sign_in() {
        let (_home, locations) = locations();
        let entry = add(&locations, "https://example.invalid/team/apps.git", None).unwrap();
        write_record(&locations, &entry.name, Some(&"a".repeat(40)));
        assert_eq!(
            add_unless_earlier_data(
                &locations,
                "https://me:tok@example.invalid/team/apps.git",
                None,
                RepositoryTrust::External,
                None,
            )
            .unwrap(),
            Added::Entry(entry)
        );
    }

    #[test]
    fn a_missing_configuration_lists_nothing_and_an_added_repository_is_saved_whole() {
        let (_home, locations) = locations();
        assert_eq!(read(&locations).unwrap(), Configuration::default());
        let entry = add(
            &locations,
            "  https://example.invalid/team/Our-Apps.git ",
            Some(" "),
        )
        .unwrap();
        assert_eq!(entry.name.as_str(), "our-apps");
        assert_eq!(entry.url, "https://example.invalid/team/Our-Apps.git");
        assert_eq!(entry.branch, None, "an empty branch is the default branch");
        let tools = add(
            &locations,
            "git@example.invalid:me/tools.git",
            Some("stable"),
        )
        .unwrap();
        assert_eq!(tools.branch.as_deref(), Some("stable"));
        let read_back = read(&locations).unwrap();
        assert_eq!(read_back.repositories, vec![entry, tools]);
        let text = fs::read_to_string(locations.configuration()).unwrap();
        assert!(text.contains("\"schema\": 2"), "{text}");
        assert!(
            !text.contains("\"branch\": null"),
            "a default branch is written as no branch at all: {text}"
        );
        assert!(text.contains("\"trust\": \"external\""), "{text}");
        assert!(
            !text.contains("approved_commit"),
            "no approved commit is written as none at all: {text}"
        );
    }

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn a_repository_added_without_a_trust_is_external_and_one_added_with_a_trust_keeps_it() {
        let (_home, locations) = locations();
        let external = add(&locations, "https://example.invalid/a/apps.git", None).unwrap();
        assert_eq!(external.trust, RepositoryTrust::External);
        assert!(external.trust.is_external() && !external.trust.is_co_dev());
        assert_eq!(external.approved_commit, None);
        let own = add_with_trust(
            &locations,
            "https://example.invalid/a/tools.git",
            None,
            RepositoryTrust::CoDev,
        )
        .unwrap();
        assert_eq!(own.trust, RepositoryTrust::CoDev);
        assert!(own.trust.is_co_dev() && !own.trust.is_external());
        assert_eq!(read(&locations).unwrap().repositories, vec![external, own]);
        let text = fs::read_to_string(locations.configuration()).unwrap();
        assert!(text.contains("\"trust\": \"co_dev\""), "{text}");
    }

    #[test]
    fn adding_a_listed_repository_again_with_a_sign_in_keeps_its_trust_and_approval() {
        let (_home, locations) = locations();
        let entry = add_with_trust(
            &locations,
            "https://example.invalid/team/apps.git",
            None,
            RepositoryTrust::External,
        )
        .unwrap();
        assert!(approve_commit(&locations, &entry.name, COMMIT).unwrap());
        let again = add_with_trust(
            &locations,
            "https://me:tok@example.invalid/team/apps.git",
            None,
            RepositoryTrust::CoDev,
        )
        .unwrap();
        assert_eq!(again.name, entry.name);
        assert_eq!(again.trust, RepositoryTrust::External);
        assert_eq!(again.approved_commit.as_deref(), Some(COMMIT));
        assert_eq!(read(&locations).unwrap().repositories, vec![again]);
    }

    #[test]
    fn trust_and_an_approved_commit_are_changed_only_for_a_listed_repository() {
        let (_home, locations) = locations();
        let missing = RepositoryName::parse("missing").unwrap();
        assert!(!set_trust(&locations, &missing, RepositoryTrust::CoDev, None).unwrap());
        assert!(!approve_commit(&locations, &missing, COMMIT).unwrap());
        assert!(
            !locations.configuration().exists(),
            "changing nothing writes nothing"
        );

        let name = add(&locations, "https://example.invalid/apps.git", None)
            .unwrap()
            .name;
        let entry = |locations: &Locations| read(locations).unwrap().repository(&name).cloned();
        let sha256 = "f".repeat(64);
        assert!(set_trust(&locations, &name, RepositoryTrust::External, Some(&sha256)).unwrap());
        assert_eq!(
            entry(&locations).unwrap().approved_commit.as_deref(),
            Some(sha256.as_str())
        );
        assert!(approve_commit(&locations, &name, COMMIT).unwrap());
        assert_eq!(
            entry(&locations).unwrap().approved_commit.as_deref(),
            Some(COMMIT)
        );

        assert!(set_trust(&locations, &name, RepositoryTrust::CoDev, Some(COMMIT)).unwrap());
        let own = entry(&locations).unwrap();
        assert_eq!(own.trust, RepositoryTrust::CoDev);
        assert_eq!(
            own.approved_commit, None,
            "a co-developed repository names no approved commit"
        );
        assert!(
            !approve_commit(&locations, &name, COMMIT).unwrap(),
            "a co-developed repository takes no approval"
        );
        assert_eq!(entry(&locations).unwrap(), own);

        assert!(set_trust(&locations, &name, RepositoryTrust::External, None).unwrap());
        let external = entry(&locations).unwrap();
        assert_eq!(
            (external.trust, external.approved_commit),
            (RepositoryTrust::External, None)
        );

        for bad in [
            "",
            "main",
            &COMMIT.to_uppercase(),
            &COMMIT[..39],
            &format!("{COMMIT}0"),
            &"g".repeat(40),
        ] {
            let refused = approve_commit(&locations, &name, bad).unwrap_err();
            assert!(matches!(refused, ChangeError::Commit(_)), "{bad:?}");
            let text = refused.to_string();
            assert!(
                text.starts_with(char::is_uppercase) && text.ends_with('.'),
                "{text}"
            );
            assert!(matches!(
                set_trust(&locations, &name, RepositoryTrust::External, Some(bad)),
                Err(ChangeError::Commit(_))
            ));
        }
        assert_eq!(entry(&locations).unwrap().approved_commit, None);
    }

    #[test]
    fn a_format_one_list_is_read_as_co_developed_and_written_back_as_format_two() {
        let (_home, locations) = locations();
        fs::create_dir_all(locations.configuration_directory()).unwrap();
        seeddesk_atomic_file::write(
            locations.configuration(),
            r#"{"schema": 1, "repositories": [
                {"name": "apps", "url": "https://example.invalid/apps.git"},
                {"name": "tools", "url": "https://example.invalid/tools.git", "branch": "stable"}
            ]}"#,
        )
        .unwrap();
        let listed = read(&locations).unwrap().repositories;
        assert_eq!(listed.len(), 2);
        for entry in &listed {
            assert_eq!(entry.trust, RepositoryTrust::CoDev, "{entry:?}");
            assert_eq!(entry.approved_commit, None, "{entry:?}");
        }
        assert_eq!(listed[1].branch.as_deref(), Some("stable"));

        add(&locations, "https://example.invalid/more.git", None).unwrap();
        let text = fs::read_to_string(locations.configuration()).unwrap();
        assert!(text.contains("\"schema\": 2"), "{text}");
        let read_back = read(&locations).unwrap().repositories;
        assert_eq!(read_back[..2], listed[..]);
        assert_eq!(read_back[2].trust, RepositoryTrust::External);
        assert_eq!(
            parse(&render(&read(&locations).unwrap())).unwrap(),
            read(&locations).unwrap()
        );
    }

    #[test]
    fn a_format_two_list_names_every_trust_and_only_exact_approved_commits() {
        let entry = |fields: &str| {
            format!(
                r#"{{"schema": 2, "repositories": [{{"name": "apps", "url": "https://example.invalid/apps.git"{fields}}}]}}"#
            )
        };
        let read_as = |text: &str| parse(text.as_bytes());
        let external = read_as(&entry(&format!(
            r#", "trust": "external", "approved_commit": "{COMMIT}""#
        )))
        .unwrap();
        assert_eq!(external.repositories[0].trust, RepositoryTrust::External);
        assert_eq!(
            external.repositories[0].approved_commit.as_deref(),
            Some(COMMIT)
        );
        let own = read_as(&entry(r#", "trust": "co_dev""#)).unwrap();
        assert_eq!(own.repositories[0].trust, RepositoryTrust::CoDev);
        assert_eq!(own.repositories[0].approved_commit, None);

        for (fields, expected) in [
            ("", "is not valid"),
            (r#", "trust": "maybe""#, "is not valid"),
            (r#", "trust": null"#, "is not valid"),
            (
                r#", "trust": "co_dev", "approved_commit": 7"#,
                "is not valid",
            ),
            (r#", "trust": "external", "note": 1"#, "is not valid"),
            (
                r#", "trust": "external", "approved_commit": "main""#,
                "approved commit",
            ),
            (
                &format!(
                    r#", "trust": "external", "approved_commit": "{}""#,
                    COMMIT.to_uppercase()
                ),
                "approved commit",
            ),
        ] {
            let error = read_as(&entry(fields)).unwrap_err();
            assert!(error.to_string().contains(expected), "{fields}: {error}");
        }
        assert!(matches!(
            read_as(r#"{"schema": 2, "repositories": [{"name": "apps", "url": "x"}]}"#),
            Err(ConfigurationError::Malformed(_))
        ));
        assert!(
            matches!(
                read_as(
                    r#"{"schema": 1, "repositories": [{"name": "apps", "url": "x", "trust": "co_dev"}]}"#
                ),
                Err(ConfigurationError::Malformed(_))
            ),
            "format 1 has no trust to name"
        );
        assert!(matches!(
            read_as(r#"{"schema": 0, "repositories": []}"#),
            Err(ConfigurationError::Malformed(_))
        ));
        assert!(matches!(
            read_as(r#"{"schema": 3, "repositories": [], "more": true}"#),
            Err(ConfigurationError::NewerSchema(3))
        ));
    }

    #[test]
    fn the_same_address_and_branch_is_refused_and_a_name_is_never_reused_while_listed() {
        let (_home, locations) = locations();
        add(&locations, "https://example.invalid/a/apps.git", None).unwrap();
        let refused = add(&locations, "https://example.invalid/a/apps.git", None).unwrap_err();
        assert!(
            matches!(&refused, ChangeError::AlreadyListed(name) if name.as_str() == "apps"),
            "{refused:?}"
        );
        assert!(refused.to_string().contains("already in the list"));
        let other_branch = add(
            &locations,
            "https://example.invalid/a/apps.git",
            Some("next"),
        )
        .unwrap();
        assert_eq!(other_branch.name.as_str(), "apps-2");
        let other_owner = add(&locations, "https://example.invalid/b/apps.git", None).unwrap();
        assert_eq!(other_owner.name.as_str(), "apps-3");
        assert!(remove(&locations, &RepositoryName::parse("apps-2").unwrap()).unwrap());
        assert!(!remove(&locations, &RepositoryName::parse("apps-2").unwrap()).unwrap());
        let names: Vec<_> = read(&locations)
            .unwrap()
            .repositories
            .into_iter()
            .map(|entry| entry.name.as_str().to_owned())
            .collect();
        assert_eq!(names, ["apps", "apps-3"]);
    }

    #[test]
    fn a_kept_clone_of_another_address_keeps_its_name_and_one_of_the_same_address_is_taken_back() {
        let (_home, locations) = locations();
        let apps = RepositoryName::parse("apps").unwrap();
        fs::create_dir_all(locations.clone_directory(&apps)).unwrap();
        let entry = add(&locations, "https://example.invalid/new/apps.git", None).unwrap();
        assert_eq!(
            entry.name.as_str(),
            "apps-2",
            "a directory nothing says is a clone of this address is somebody else's"
        );
        remove(&locations, &entry.name).unwrap();
        status::update(&locations, |status: &mut Status| {
            status.repositories.insert(
                apps.clone(),
                RepositoryStatus::new(
                    "https://example.invalid/old/apps.git",
                    CloneState::Retiring,
                    1,
                ),
            );
        })
        .unwrap();
        let entry = add(&locations, "https://example.invalid/new/apps.git", None).unwrap();
        assert_eq!(entry.name.as_str(), "apps-2");
        remove(&locations, &entry.name).unwrap();
        let entry = add(&locations, "https://example.invalid/old/apps.git", None).unwrap();
        assert_eq!(
            entry.name, apps,
            "adding a removed repository again takes back its kept clone"
        );
    }

    #[test]
    fn a_local_address_with_interior_spaces_is_saved_whole() {
        let (_home, locations) = locations();
        let entry = add(&locations, "/srv/My Projects/apps.git", None).unwrap();
        assert_eq!(entry.url, "/srv/My Projects/apps.git");
        assert_eq!(entry.name.as_str(), "apps");
        assert_eq!(read(&locations).unwrap().repositories, vec![entry]);
    }

    #[test]
    fn an_address_accepts_exactly_its_byte_bound_and_refuses_the_next_byte() {
        let (_home, locations) = locations();
        let address = format!(
            "/srv/{}/apps.git",
            "a".repeat(MAX_URL_BYTES - "/srv//apps.git".len())
        );
        assert_eq!(address.len(), 2048);
        assert!(validate_url(&address).is_ok());
        let entry = add(&locations, &address, None).unwrap();
        assert_eq!(read(&locations).unwrap().repositories, vec![entry]);
        let oversized = format!("{address}x");
        assert_eq!(oversized.len(), 2049);
        assert!(validate_url(&oversized).unwrap_err().contains("2048"));
        assert!(matches!(
            add(&locations, &oversized, None),
            Err(ChangeError::Url(_))
        ));
    }

    #[test]
    fn bad_addresses_and_branches_are_refused_when_they_are_entered() {
        let (_home, locations) = locations();
        for url in ["", "   ", "--upload-pack=x", "https://a\tb", "x\ny"] {
            let refused = add(&locations, url, None).unwrap_err();
            assert!(
                matches!(refused, ChangeError::Url(_)),
                "{url:?}: {refused:?}"
            );
            let text = refused.to_string();
            assert!(
                text.ends_with('.') && text.starts_with(char::is_uppercase),
                "{text}"
            );
        }
        for branch in [
            "-x", "a..b", "a b", "a~1", "a^", "a:b", "a?", "a*", "a[", "a\\b", "a/", "/a", "a.",
            "a//b", "a@{1", "@", ".a", "a/.b", "a.lock", "a/b.lock",
        ] {
            assert!(
                matches!(
                    add(&locations, "https://example.invalid/x.git", Some(branch)),
                    Err(ChangeError::Branch(_))
                ),
                "{branch:?}"
            );
        }
        for branch in ["main", "release/2026", "feature-x_1", "v1.2"] {
            assert!(validate_branch(branch).is_ok(), "{branch}");
        }
        assert!(
            !locations.configuration().exists(),
            "nothing refused was written"
        );
    }

    #[test]
    fn an_unreadable_configuration_is_reported_and_never_written_over() {
        let (_home, locations) = locations();
        fs::create_dir_all(locations.configuration_directory()).unwrap();
        for (text, expected) in [
            ("{ not json", "is not valid"),
            ("{\"schema\": 3, \"repositories\": [], \"new\": true}", "newer SeedDesk"),
            ("{\"schema\": 1, \"repositories\": [], \"extra\": 1}", "is not valid"),
            ("{\"schema\": 2, \"repositories\": [], \"extra\": 1}", "is not valid"),
            (
                "{\"schema\": 2, \"repositories\": [{\"name\": \"a\", \"url\": \"x\"}]}",
                "is not valid",
            ),
            (
                "{\"schema\": 1, \"repositories\": [{\"name\": \"a\", \"url\": \"x\"}, {\"name\": \"a\", \"url\": \"y\"}]}",
                "two repositories",
            ),
            (
                "{\"schema\": 1, \"repositories\": [{\"name\": \"Bad\", \"url\": \"x\"}]}",
                "is not valid",
            ),
            (
                "{\"schema\": 1, \"repositories\": [{\"name\": \"a\", \"url\": \"-x\"}]}",
                "dash",
            ),
        ] {
            seeddesk_atomic_file::write(locations.configuration(), text).unwrap();
            let error = read(&locations).unwrap_err();
            assert!(error.to_string().contains(expected), "{text}: {error}");
            let refused = add(&locations, "https://example.invalid/apps.git", None).unwrap_err();
            assert!(matches!(refused, ChangeError::Unreadable(_)), "{refused:?}");
            assert!(refused.to_string().starts_with("Nothing was changed"));
            assert_eq!(fs::read_to_string(locations.configuration()).unwrap(), text);
        }
    }

    #[test]
    fn the_list_is_bounded() {
        let (_home, locations) = locations();
        for index in 0..MAX_REPOSITORIES {
            add(
                &locations,
                &format!("https://example.invalid/r{index}.git"),
                None,
            )
            .unwrap();
        }
        assert!(matches!(
            add(&locations, "https://example.invalid/one-more.git", None),
            Err(ChangeError::Full)
        ));
    }

    #[test]
    fn changes_made_at_once_from_many_threads_all_survive() {
        let (_home, locations) = locations();
        let threads: Vec<_> = (0..8)
            .map(|index| {
                let locations = locations.clone();
                std::thread::spawn(move || {
                    add(
                        &locations,
                        &format!("https://example.invalid/t{index}.git"),
                        None,
                    )
                    .unwrap()
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(read(&locations).unwrap().repositories.len(), 8);
    }
}

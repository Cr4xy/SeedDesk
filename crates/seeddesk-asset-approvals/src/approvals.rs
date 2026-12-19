//! The format of the capability approvals kept for external asset
//! repositories: `~/.config/seeddesk/app-repository-approvals.json`.
//!
//! ```json
//! {
//!   "schema": 1,
//!   "repositories": {
//!     "tools": {
//!       "commit": "<commit>",
//!       "highest_risk": "isolated_offline",
//!       "apps": {
//!         "clock": {
//!           "background": false
//!         }
//!       },
//!       "themes": ["paper"],
//!       "approved_unix_ms": 1790000000000
//!     }
//!   }
//! }
//! ```
//!
//! Whenever the person approves an external repository commit, SeedDesk
//! records here what that commit's apps and themes ask for. Everything that
//! acts on an approval reads this one format: the Mutator before it builds or
//! installs a commit, Settings before it offers one, and the broker before it
//! lets an installed build of an external app run. A file this version cannot
//! read, or one a newer SeedDesk wrote, is an error to every reader, so each
//! of them fails closed. Writing it belongs to `seeddesk-asset-repositories`.
//!
//! Which themes' WebAssembly modules the person approved is kept in a file
//! of its own ([`crate::theme_modules`]), so this format stays exactly what
//! every SeedDesk reads: one without that file approves the same apps. So is
//! which themes the person let see the screen ([`crate::theme_sight`]).

use crate::{
    capabilities::{diff_app_capabilities, ApprovedAppCapabilities, RiskLevel},
    is_valid_commit,
    name::RepositoryName,
    theme_modules::{self, ThemeModules},
    theme_sight::ThemeSight,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

pub const APPROVALS_SCHEMA: u32 = 1;

pub const MAX_APPROVALS_BYTES: u64 = 512 * 1024;

/// The file's name, in the folder the list of asset repositories is kept in.
pub const APPROVALS_FILE: &str = "app-repository-approvals.json";

pub const APPROVALS_UNDER_HOME: &str = ".config/seeddesk/app-repository-approvals.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovedRepository {
    pub commit: String,
    pub highest_risk: RiskLevel,
    #[serde(default)]
    pub apps: BTreeMap<String, ApprovedAppCapabilities>,
    #[serde(default)]
    pub themes: BTreeSet<String>,
    /// SHA-256 (64 lowercase hex digits) of each theme's approved WebAssembly module; stored in a
    /// separate file via Approvals::with_theme_modules, never serialized here.
    #[serde(skip)]
    pub theme_modules: BTreeMap<String, String>,
    /// Approved themes allowed to read the screen; stored in a separate sight file via
    /// Approvals::with_theme_sight, never serialized here.
    #[serde(skip)]
    pub theme_sight: BTreeSet<String>,
    pub approved_unix_ms: u64,
}

impl ApprovedRepository {
    pub fn new(
        commit: &str,
        highest_risk: RiskLevel,
        apps: BTreeMap<String, ApprovedAppCapabilities>,
        themes: BTreeSet<String>,
        approved_unix_ms: u64,
    ) -> Result<Self, String> {
        let record = Self {
            commit: commit.to_owned(),
            highest_risk,
            apps,
            themes,
            theme_modules: BTreeMap::new(),
            theme_sight: BTreeSet::new(),
            approved_unix_ms,
        };
        record.validate()?;
        Ok(record)
    }

    pub fn with_theme_modules(mut self, modules: BTreeMap<String, String>) -> Result<Self, String> {
        self.theme_modules = modules;
        self.validate()?;
        Ok(self)
    }

    pub fn validate(&self) -> Result<(), String> {
        if !is_valid_commit(&self.commit) {
            return Err(
                "an approved commit is written as the commit's full name, 40 or 64 lowercase hexadecimal digits"
                    .to_owned(),
            );
        }
        for (id, app) in &self.apps {
            app.capabilities
                .validate()
                .map_err(|problem| format!("“{id}”: {problem}"))?;
        }
        theme_modules::validate(&self.theme_modules)?;
        if let Some(theme) = self
            .theme_modules
            .keys()
            .find(|theme| !self.themes.contains(*theme))
        {
            return Err(format!(
                "“{theme}” is approved to bring a module but is no approved theme"
            ));
        }
        match self
            .theme_sight
            .iter()
            .find(|theme| !self.themes.contains(*theme))
        {
            Some(theme) => Err(format!(
                "“{theme}” may see the screen but is no approved theme"
            )),
            None => Ok(()),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Approvals {
    pub repositories: BTreeMap<RepositoryName, ApprovedRepository>,
}

impl Approvals {
    pub fn repository(&self, name: &RepositoryName) -> Option<&ApprovedRepository> {
        self.repositories.get(name)
    }

    /// Look up an approval by raw name without allocating a RepositoryName, since this is queried
    /// every frame.
    pub fn named(&self, name: &str) -> Option<&ApprovedRepository> {
        self.repositories
            .iter()
            .find(|(recorded, _)| recorded.as_str() == name)
            .map(|(_, record)| record)
    }

    /// Attach sidecar theme module hashes only when repository, commit, approved_unix_ms, and
    /// approved theme set all match; mismatched entries approve nothing.
    #[must_use]
    pub fn with_theme_modules(mut self, modules: &ThemeModules) -> Self {
        for (name, record) in &mut self.repositories {
            record.theme_modules = modules
                .repositories
                .get(name)
                .filter(|entry| {
                    entry.commit == record.commit
                        && entry.approved_unix_ms == record.approved_unix_ms
                        && entry
                            .modules
                            .keys()
                            .all(|theme| record.themes.contains(theme))
                })
                .map(|entry| entry.modules.clone())
                .unwrap_or_default();
        }
        self
    }

    /// Attach sidecar theme screen-sight grants only when repository, commit, approved_unix_ms, and
    /// approved theme set all match; mismatched entries grant nothing.
    #[must_use]
    pub fn with_theme_sight(mut self, sight: &ThemeSight) -> Self {
        for (name, record) in &mut self.repositories {
            record.theme_sight = sight
                .repositories
                .get(name)
                .filter(|entry| {
                    entry.commit == record.commit
                        && entry.approved_unix_ms == record.approved_unix_ms
                        && entry
                            .themes
                            .iter()
                            .all(|theme| record.themes.contains(theme))
                })
                .map(|entry| entry.themes.clone())
                .unwrap_or_default();
        }
        self
    }
}

/// Authorizes any build (including older ones kept during rebuild) whose declared capabilities fit
/// within the approved commit's record.
pub fn installed_build_may_run(
    approved_commit: Option<&str>,
    record: Option<&ApprovedRepository>,
    app: &str,
    _build: &str,
    asks: &ApprovedAppCapabilities,
) -> bool {
    let Some(approved) = approved_commit.filter(|commit| is_valid_commit(commit)) else {
        return false;
    };
    record
        .filter(|record| record.commit == approved)
        .and_then(|record| record.apps.get(app))
        .is_some_and(|allowed| diff_app_capabilities(allowed, asks).is_empty())
}

/// Return (commit, sha256) only when approved_commit and record agree on a full commit hash and
/// record names a module for theme; legacy or unattached records approve none.
pub fn approved_theme_module<'a>(
    approved_commit: Option<&'a str>,
    record: Option<&'a ApprovedRepository>,
    theme: &str,
) -> Option<(&'a str, &'a str)> {
    let commit = approved_commit.filter(|commit| is_valid_commit(commit))?;
    let module = record
        .filter(|record| record.commit == commit)?
        .theme_modules
        .get(theme)?;
    Some((commit, module))
}

/// Grant screen sight only when approved_commit and record agree on a full commit hash and record
/// includes theme; records without a sight file grant nothing.
pub fn approved_theme_sight(
    approved_commit: Option<&str>,
    record: Option<&ApprovedRepository>,
    theme: &str,
) -> bool {
    let Some(commit) = approved_commit.filter(|commit| is_valid_commit(commit)) else {
        return false;
    };
    record
        .filter(|record| record.commit == commit)
        .is_some_and(|record| record.theme_sight.contains(theme))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema: u32,
    repositories: BTreeMap<RepositoryName, ApprovedRepository>,
}

#[derive(Deserialize)]
struct Schema {
    schema: u32,
}

#[derive(Debug)]
pub enum ApprovalsError {
    Unreadable(io::Error),
    TooLarge,
    Malformed(String),
    NewerSchema(u32),
    Invalid(String),
    Io(io::Error),
    ThemeModules(Box<ApprovalsError>),
    ThemeSight(Box<ApprovalsError>),
}

impl fmt::Display for ApprovalsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable(error) => write!(formatter, "it could not be read ({error})"),
            Self::TooLarge => write!(
                formatter,
                "it is larger than the {MAX_APPROVALS_BYTES} bytes SeedDesk reads"
            ),
            Self::Malformed(detail) => write!(formatter, "it is not valid ({detail})"),
            Self::NewerSchema(schema) => write!(
                formatter,
                "it was written by a newer SeedDesk (format {schema}, this one reads format {APPROVALS_SCHEMA})"
            ),
            Self::Invalid(problem) => formatter.write_str(problem),
            Self::Io(error) => write!(formatter, "it could not be saved ({error})"),
            Self::ThemeModules(error) => {
                write!(formatter, "the list of approved theme programs: {error}")
            }
            Self::ThemeSight(error) => {
                write!(formatter, "the list of themes that may see the screen: {error}")
            }
        }
    }
}

impl std::error::Error for ApprovalsError {}

/// Read approvals from path, failing closed on non-regular, unreadable, malformed, oversized, or
/// newer-schema files (missing file yields empty approvals). Opens non-blocking (O_NONBLOCK) so an
/// event-loop reader cannot stall on a non-file.
pub fn read_file(path: &Path) -> Result<Approvals, ApprovalsError> {
    match read_bounded(path)? {
        Some(bytes) => parse(&bytes),
        None => Ok(Approvals::default()),
    }
}

pub(crate) fn read_bounded(path: &Path) -> Result<Option<Vec<u8>>, ApprovalsError> {
    let file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(ApprovalsError::Unreadable(error)),
    };
    if !file
        .metadata()
        .map_err(ApprovalsError::Unreadable)?
        .is_file()
    {
        return Err(ApprovalsError::Unreadable(io::Error::other(
            "it is not a regular file",
        )));
    }
    let mut bytes = Vec::new();
    file.take(MAX_APPROVALS_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(ApprovalsError::Unreadable)?;
    if bytes.len() as u64 > MAX_APPROVALS_BYTES {
        return Err(ApprovalsError::TooLarge);
    }
    Ok(Some(bytes))
}

pub fn read_under_home(home: &Path) -> Result<Approvals, ApprovalsError> {
    read_file(&home.join(APPROVALS_UNDER_HOME))
}

pub fn parse(bytes: &[u8]) -> Result<Approvals, ApprovalsError> {
    let malformed = |error: serde_json::Error| ApprovalsError::Malformed(error.to_string());
    let schema: Schema = serde_json::from_slice(bytes).map_err(malformed)?;
    if schema.schema > APPROVALS_SCHEMA {
        return Err(ApprovalsError::NewerSchema(schema.schema));
    }
    if schema.schema != APPROVALS_SCHEMA {
        return Err(ApprovalsError::Malformed(format!(
            "format {} is not one SeedDesk wrote",
            schema.schema
        )));
    }
    let document: Document = serde_json::from_slice(bytes).map_err(malformed)?;
    for (name, entry) in &document.repositories {
        entry
            .validate()
            .map_err(|problem| ApprovalsError::Invalid(format!("“{name}”: {problem}")))?;
    }
    Ok(Approvals {
        repositories: document.repositories,
    })
}

pub fn render(approvals: &Approvals) -> Vec<u8> {
    let document = Document {
        schema: APPROVALS_SCHEMA,
        repositories: approvals.repositories.clone(),
    };
    let mut bytes =
        serde_json::to_vec_pretty(&document).expect("capability approvals are plain data");
    bytes.push(b'\n');
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capabilities::{AppCapabilities, NetworkCapability};

    const COMMIT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn record() -> ApprovedRepository {
        ApprovedRepository::new(
            COMMIT,
            RiskLevel::NetworkAccess,
            BTreeMap::from([(
                "notes".to_owned(),
                ApprovedAppCapabilities {
                    background: true,
                    noninteractive: false,
                    capabilities: AppCapabilities {
                        network: NetworkCapability::Domains {
                            domains: vec!["api.example.invalid".to_owned()],
                        },
                        ..AppCapabilities::default()
                    },
                },
            )]),
            BTreeSet::from(["paper".to_owned()]),
            7,
        )
        .unwrap()
    }

    #[test]
    fn a_written_record_reads_back_and_is_found_by_name() {
        let name = RepositoryName::parse("tools").unwrap();
        let approvals = Approvals {
            repositories: BTreeMap::from([(name.clone(), record())]),
        };
        let written = render(&approvals);
        assert!(written.ends_with(b"\n"));
        let read = parse(&written).unwrap();
        assert_eq!(read, approvals);
        assert_eq!(read.repository(&name), Some(&record()));
        assert_eq!(read.named("tools"), Some(&record()));
        assert_eq!(read.named("other"), None);
        assert_eq!(read.named("../tools"), None);
    }

    #[test]
    fn a_theme_module_is_approved_only_by_its_own_record_of_exactly_the_approved_commit() {
        const OTHER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let module = "c".repeat(64);
        let record = record()
            .with_theme_modules(BTreeMap::from([("paper".to_owned(), module.clone())]))
            .unwrap();
        let approved = |commit, record, theme| approved_theme_module(commit, record, theme);
        assert_eq!(
            approved(Some(COMMIT), Some(&record), "paper"),
            Some((COMMIT, module.as_str()))
        );
        assert_eq!(approved(Some(COMMIT), Some(&record), "ink"), None);
        assert_eq!(approved(Some(OTHER), Some(&record), "paper"), None);
        assert_eq!(approved(None, Some(&record), "paper"), None);
        assert_eq!(approved(Some("HEAD"), Some(&record), "paper"), None);
        assert_eq!(approved(Some(COMMIT), None, "paper"), None);
        let moved = ApprovedRepository {
            commit: OTHER.to_owned(),
            ..record.clone()
        };
        assert_eq!(approved(Some(COMMIT), Some(&moved), "paper"), None);
        // A record made before modules were shown approves none.
        assert_eq!(approved(Some(COMMIT), Some(&self::record()), "paper"), None);
    }

    #[test]
    fn the_record_on_disk_is_the_same_whether_or_not_a_module_is_approved() {
        let name = RepositoryName::parse("tools").unwrap();
        let of = |record| Approvals {
            repositories: BTreeMap::from([(name.clone(), record)]),
        };
        let with = record()
            .with_theme_modules(BTreeMap::from([("paper".to_owned(), "c".repeat(64))]))
            .unwrap();
        assert_eq!(render(&of(with)), render(&of(record())));
        // What every SeedDesk before theme modules wrote and reads, strictly.
        let written = concat!(
            "{\n",
            "  \"schema\": 1,\n",
            "  \"repositories\": {\n",
            "    \"tools\": {\n",
            "      \"commit\": \"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\",\n",
            "      \"highest_risk\": \"isolated_offline\",\n",
            "      \"apps\": {},\n",
            "      \"themes\": [\n",
            "        \"paper\"\n",
            "      ],\n",
            "      \"approved_unix_ms\": 1\n",
            "    }\n",
            "  }\n",
            "}\n"
        );
        let themed = ApprovedRepository::new(
            COMMIT,
            RiskLevel::IsolatedOffline,
            BTreeMap::new(),
            BTreeSet::from(["paper".to_owned()]),
            1,
        )
        .unwrap()
        .with_theme_modules(BTreeMap::from([("paper".to_owned(), "c".repeat(64))]))
        .unwrap();
        assert_eq!(String::from_utf8(render(&of(themed))).unwrap(), written);
        assert!(parse(
            written
                .replace("\"themes\"", "\"theme_modules\": {}, \"themes\"")
                .as_bytes()
        )
        .is_err());
    }

    #[test]
    fn a_record_this_version_cannot_read_is_an_error_to_every_reader() {
        for (written, newer) in [
            ("{ not json", false),
            (r#"{"schema": 0, "repositories": {}}"#, false),
            (r#"{"schema": 1, "repositories": {}, "extra": true}"#, false),
            (r#"{"schema": 2, "repositories": {}}"#, true),
            (
                r#"{"schema": 1, "repositories": {"tools": {"commit": "main", "highest_risk": "isolated_offline", "approved_unix_ms": 1}}}"#,
                false,
            ),
            (
                r#"{"schema": 1, "repositories": {"Tools": {"commit": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "highest_risk": "isolated_offline", "approved_unix_ms": 1}}}"#,
                false,
            ),
        ] {
            let error = parse(written.as_bytes()).unwrap_err();
            assert_eq!(
                matches!(error, ApprovalsError::NewerSchema(_)),
                newer,
                "{written}: {error}"
            );
        }
        assert!(ApprovedRepository::new(
            "main",
            RiskLevel::IsolatedOffline,
            BTreeMap::new(),
            BTreeSet::new(),
            1
        )
        .is_err());
    }

    #[test]
    fn a_missing_file_approves_nothing_and_what_is_not_a_file_is_unreadable() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(read_under_home(home.path()).unwrap(), Approvals::default());
        let path = home.path().join(APPROVALS_UNDER_HOME);
        std::fs::create_dir_all(&path).unwrap();
        assert!(matches!(
            read_under_home(home.path()),
            Err(ApprovalsError::Unreadable(_))
        ));
        std::fs::remove_dir(&path).unwrap();
        let name = RepositoryName::parse("tools").unwrap();
        let approvals = Approvals {
            repositories: BTreeMap::from([(name, record())]),
        };
        seeddesk_atomic_file::write(&path, render(&approvals)).unwrap();
        assert_eq!(read_under_home(home.path()).unwrap(), approvals);
        assert!(path.ends_with(APPROVALS_FILE));
    }

    #[test]
    fn an_installed_build_runs_at_the_approved_commit_or_within_its_record() {
        const OLDER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let approved = record();
        let asks = approved.apps["notes"].clone();
        let may_run =
            |commit: Option<&str>, record: Option<&ApprovedRepository>, app, build, asks| {
                installed_build_may_run(commit, record, app, build, asks)
            };
        assert!(!may_run(Some(COMMIT), None, "notes", COMMIT, &asks));
        assert!(may_run(
            Some(COMMIT),
            Some(&approved),
            "notes",
            COMMIT,
            &asks
        ));
        let host_access = ApprovedAppCapabilities {
            capabilities: AppCapabilities {
                host_access: true,
                ..asks.capabilities.clone()
            },
            ..asks.clone()
        };
        assert!(!may_run(
            Some(COMMIT),
            Some(&approved),
            "notes",
            COMMIT,
            &host_access
        ));
        let mut foreground = approved.clone();
        foreground.apps.get_mut("notes").unwrap().background = false;
        assert!(asks.background);
        assert!(!may_run(
            Some(COMMIT),
            Some(&foreground),
            "notes",
            COMMIT,
            &asks
        ));
        // An older build runs while it asks for no more than the record allows.
        assert!(may_run(
            Some(COMMIT),
            Some(&approved),
            "notes",
            OLDER,
            &asks
        ));
        let less = ApprovedAppCapabilities::default();
        assert!(may_run(
            Some(COMMIT),
            Some(&approved),
            "notes",
            OLDER,
            &less
        ));
        // It stops when the approved commit narrowed what the app may do.
        let more = ApprovedAppCapabilities {
            noninteractive: true,
            ..asks.clone()
        };
        assert!(!may_run(
            Some(COMMIT),
            Some(&approved),
            "notes",
            OLDER,
            &more
        ));
        let internet = ApprovedAppCapabilities {
            capabilities: AppCapabilities {
                network: NetworkCapability::Internet,
                ..AppCapabilities::default()
            },
            ..asks.clone()
        };
        assert!(!may_run(
            Some(COMMIT),
            Some(&approved),
            "notes",
            OLDER,
            &internet
        ));
        assert!(!may_run(None, Some(&approved), "notes", COMMIT, &asks));
        assert!(!may_run(
            Some("main"),
            Some(&approved),
            "notes",
            "main",
            &asks
        ));
        assert!(!may_run(Some(COMMIT), None, "notes", OLDER, &asks));
        assert!(!may_run(
            Some(OLDER),
            Some(&approved),
            "notes",
            COMMIT,
            &asks
        ));
        assert!(!may_run(
            Some(COMMIT),
            Some(&approved),
            "other",
            OLDER,
            &less
        ));
    }
}

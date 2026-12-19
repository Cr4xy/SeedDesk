//! What became of each repository: the store's `.status.json`.
//!
//! ```json
//! {
//!   "schema": 4,
//!   "repositories": {
//!     "our-apps": {
//!       "url": "https://example.invalid/team/our-apps.git",
//!       "branch": "main",
//!       "state": "ready",
//!       "updated_unix_ms": 1790000000000,
//!       "fetched_unix_ms": 1790000000000,
//!       "head": "<commit>",
//!       "upstream": "<commit>"
//!     }
//!   }
//! }
//! ```
//!
//! Whoever keeps the clones writes [`RepositoryStatus::state`]: cloning,
//! ready, a failed clone or fetch, or retiring — removed from the list but
//! kept because something still holds it — with a `message` a person reads and
//! the bounded `detail` Git gave. `head` is the checked-out branch's commit,
//! absent while that branch has none; `upstream` is the commit last fetched
//! for it.
//!
//! `history_rewritten`, when present, says the repository's branch no longer
//! continues the commit SeedDesk last knew it at: somebody rewrote its
//! history, so what was checked against that commit no longer describes it.
//!
//! `candidate_profile`, when present for an external repository, holds the
//! statically inspected [`RepositoryRiskProfile`] of the candidate commit
//! offered for approval in Settings.
//!
//! Format 1 had neither `history_rewritten` nor `candidate_profile`, format 2
//! had no `candidate_profile`, and format 3's did not say which themes bring a
//! module. All remain readable, the last without its profiles, which the
//! guardian then inspects again, and the next writer writes format 4.
//!
//! Later work reports on a repository under [`RepositoryStatus::reports`], one
//! entry per kind of work — `push` and `build`, say — without a new format:
//! the page shows every failed report beside the clone's state.
//!
//! The file is written whole, under [`LockPurpose::StatusWrite`], readable
//! only by the person's account, and read without a lock. Messages and
//! details never keep a sign-in an address held ([`credentials::redact`]).
//! It is derived state: a file this version cannot parse is started afresh
//! by the next writer, except one a newer SeedDesk wrote, which is left
//! alone.

use crate::{
    bounded_text,
    capabilities::RepositoryRiskProfile,
    credentials,
    locations::Locations,
    lock::{self, LockPurpose, Wait},
    name::RepositoryName,
    private_files,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt, fs,
    io::{self, Read},
};

pub const STATUS_SCHEMA: u32 = 4;

/// The format before `history_rewritten` existed, still read.
const STATUS_SCHEMA_V1: u32 = 1;

/// The format before `candidate_profile` existed, still read.
const STATUS_SCHEMA_V2: u32 = 2;

/// The format whose profiles did not say which themes bring a module, still
/// read without them.
const STATUS_SCHEMA_V3: u32 = 3;

pub const MAX_STATUS_BYTES: u64 = 2 * 1024 * 1024;

pub const MAX_MESSAGE_BYTES: usize = 1024;

pub const MAX_DETAIL_BYTES: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloneState {
    Cloning,
    Ready,
    /// Its clone could not be made, or is not a clone of what the list says.
    CloneFailed,
    /// Its clone is there, but the last fetch failed, so it may be behind.
    FetchFailed,
    /// It was removed from the list, and its clone is kept until nothing
    /// holds it any more.
    Retiring,
}

/// One kind of later work's last word on a repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub failed: bool,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub at_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryRewritten {
    pub expected: String,
    /// The commit the branch was found at instead, which does not descend
    /// from `expected`.
    pub found: String,
    pub at_unix_ms: u64,
}

/// Static capability risk profile inspected for an external repository's
/// candidate commit without compiling or executing any repository code.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateProfile {
    pub commit: String,
    pub profile: RepositoryRiskProfile,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryStatus {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub state: CloneState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// When the state last changed.
    pub updated_unix_ms: u64,
    /// When the clone was last made or fetched successfully.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_unix_ms: Option<u64>,
    /// The checked-out branch's commit; absent while the branch has none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    /// The commit last fetched for that branch; absent while the repository
    /// has none on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub reports: BTreeMap<String, Report>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_rewritten: Option<HistoryRewritten>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_profile: Option<CandidateProfile>,
}

impl RepositoryStatus {
    pub fn new(url: &str, state: CloneState, now_unix_ms: u64) -> Self {
        Self {
            url: url.to_owned(),
            branch: None,
            state,
            message: None,
            detail: None,
            updated_unix_ms: now_unix_ms,
            fetched_unix_ms: None,
            head: None,
            upstream: None,
            reports: BTreeMap::new(),
            history_rewritten: None,
            candidate_profile: None,
        }
    }

    pub fn set(
        &mut self,
        state: CloneState,
        message: Option<&str>,
        detail: Option<&str>,
        now_unix_ms: u64,
    ) {
        self.state = state;
        self.message =
            message.map(|message| bounded_text(&credentials::redact(message), MAX_MESSAGE_BYTES));
        self.detail = detail
            .map(|detail| bounded_text(&credentials::redact(detail), MAX_DETAIL_BYTES))
            .filter(|detail| !detail.is_empty());
        self.updated_unix_ms = now_unix_ms;
    }

    pub fn report(
        &mut self,
        kind: &str,
        failed: bool,
        message: &str,
        detail: Option<&str>,
        now_unix_ms: u64,
    ) {
        self.reports.insert(
            kind.to_owned(),
            Report {
                failed,
                message: bounded_text(&credentials::redact(message), MAX_MESSAGE_BYTES),
                detail: detail
                    .map(|detail| bounded_text(&credentials::redact(detail), MAX_DETAIL_BYTES))
                    .filter(|detail| !detail.is_empty()),
                at_unix_ms: now_unix_ms,
            },
        );
    }

    /// Take every sign-in out of the address and the texts, as an earlier
    /// SeedDesk may have recorded them, and bound/redact candidate profile
    /// problem messages.
    pub fn redact(&mut self) {
        fn redacted(text: &mut String) {
            if let std::borrow::Cow::Owned(clean) = credentials::redact(text) {
                *text = clean;
            }
        }
        redacted(&mut self.url);
        for text in [self.message.as_mut(), self.detail.as_mut()]
            .into_iter()
            .flatten()
        {
            redacted(text);
        }
        for report in self.reports.values_mut() {
            redacted(&mut report.message);
            if let Some(detail) = report.detail.as_mut() {
                redacted(detail);
            }
        }
        self.sanitize_candidate_profile();
    }

    fn sanitize_candidate_profile(&mut self) {
        if let Some(candidate) = self.candidate_profile.as_mut() {
            for problem in &mut candidate.profile.problems {
                problem.message =
                    bounded_text(&credentials::redact(&problem.message), MAX_MESSAGE_BYTES);
            }
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub repositories: BTreeMap<RepositoryName, RepositoryStatus>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema: u32,
    repositories: BTreeMap<RepositoryName, RepositoryStatus>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyV1Document {
    #[allow(dead_code)]
    schema: u32,
    repositories: BTreeMap<RepositoryName, LegacyV1RepositoryStatus>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyV1RepositoryStatus {
    url: String,
    #[serde(default)]
    branch: Option<String>,
    state: CloneState,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    detail: Option<String>,
    updated_unix_ms: u64,
    #[serde(default)]
    fetched_unix_ms: Option<u64>,
    #[serde(default)]
    head: Option<String>,
    #[serde(default)]
    upstream: Option<String>,
    #[serde(default)]
    reports: BTreeMap<String, Report>,
}

impl From<LegacyV1RepositoryStatus> for RepositoryStatus {
    fn from(legacy: LegacyV1RepositoryStatus) -> Self {
        Self {
            url: legacy.url,
            branch: legacy.branch,
            state: legacy.state,
            message: legacy.message,
            detail: legacy.detail,
            updated_unix_ms: legacy.updated_unix_ms,
            fetched_unix_ms: legacy.fetched_unix_ms,
            head: legacy.head,
            upstream: legacy.upstream,
            reports: legacy.reports,
            history_rewritten: None,
            candidate_profile: None,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyV2Document {
    #[allow(dead_code)]
    schema: u32,
    repositories: BTreeMap<RepositoryName, LegacyV2RepositoryStatus>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyV2RepositoryStatus {
    url: String,
    #[serde(default)]
    branch: Option<String>,
    state: CloneState,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    detail: Option<String>,
    updated_unix_ms: u64,
    #[serde(default)]
    fetched_unix_ms: Option<u64>,
    #[serde(default)]
    head: Option<String>,
    #[serde(default)]
    upstream: Option<String>,
    #[serde(default)]
    reports: BTreeMap<String, Report>,
    #[serde(default)]
    history_rewritten: Option<HistoryRewritten>,
}

impl From<LegacyV2RepositoryStatus> for RepositoryStatus {
    fn from(legacy: LegacyV2RepositoryStatus) -> Self {
        Self {
            url: legacy.url,
            branch: legacy.branch,
            state: legacy.state,
            message: legacy.message,
            detail: legacy.detail,
            updated_unix_ms: legacy.updated_unix_ms,
            fetched_unix_ms: legacy.fetched_unix_ms,
            head: legacy.head,
            upstream: legacy.upstream,
            reports: legacy.reports,
            history_rewritten: legacy.history_rewritten,
            candidate_profile: None,
        }
    }
}

#[derive(Deserialize)]
struct Schema {
    schema: u32,
}

#[derive(Debug)]
pub enum StatusError {
    Unreadable(io::Error),
    TooLarge,
    Malformed(String),
    NewerSchema(u32),
}

impl fmt::Display for StatusError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable(error) => write!(formatter, "it could not be read ({error})"),
            Self::TooLarge => write!(
                formatter,
                "it is larger than the {MAX_STATUS_BYTES} bytes SeedDesk reads"
            ),
            Self::Malformed(detail) => write!(formatter, "it is not valid ({detail})"),
            Self::NewerSchema(schema) => write!(
                formatter,
                "it was written by a newer SeedDesk (format {schema}, this one reads format {STATUS_SCHEMA})"
            ),
        }
    }
}

impl std::error::Error for StatusError {}

pub fn read(locations: &Locations) -> Result<Status, StatusError> {
    let file = match fs::File::open(locations.status_file()) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Status::default()),
        Err(error) => return Err(StatusError::Unreadable(error)),
    };
    let mut bytes = Vec::new();
    file.take(MAX_STATUS_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(StatusError::Unreadable)?;
    if bytes.len() as u64 > MAX_STATUS_BYTES {
        return Err(StatusError::TooLarge);
    }
    parse(&bytes)
}

/// The status `bytes` hold. Files of every earlier format are read with
/// `candidate_profile: None` (and format-1 with `history_rewritten: None`).
pub fn parse(bytes: &[u8]) -> Result<Status, StatusError> {
    let malformed = |error: serde_json::Error| StatusError::Malformed(error.to_string());
    let schema: Schema = serde_json::from_slice(bytes).map_err(malformed)?;
    let repositories = match schema.schema {
        STATUS_SCHEMA => {
            serde_json::from_slice::<Document>(bytes)
                .map_err(malformed)?
                .repositories
        }
        STATUS_SCHEMA_V3 => {
            let mut repositories = serde_json::from_slice::<Document>(bytes)
                .map_err(malformed)?
                .repositories;
            // A profile that says nothing of modules would pass for one that
            // found none, and its commit would never be inspected again.
            for repository in repositories.values_mut() {
                repository.candidate_profile = None;
            }
            repositories
        }
        STATUS_SCHEMA_V2 => serde_json::from_slice::<LegacyV2Document>(bytes)
            .map_err(malformed)?
            .repositories
            .into_iter()
            .map(|(name, legacy)| (name, RepositoryStatus::from(legacy)))
            .collect(),
        STATUS_SCHEMA_V1 => serde_json::from_slice::<LegacyV1Document>(bytes)
            .map_err(malformed)?
            .repositories
            .into_iter()
            .map(|(name, legacy)| (name, RepositoryStatus::from(legacy)))
            .collect(),
        newer if newer > STATUS_SCHEMA => return Err(StatusError::NewerSchema(newer)),
        other => {
            return Err(StatusError::Malformed(format!(
                "format {other} is not one SeedDesk wrote"
            )))
        }
    };
    Ok(Status { repositories })
}

/// Updates status under its lock and writes it back whole only if changed.
/// Leaves NewerSchema files untouched (returning StatusError::NewerSchema), but resets any other
/// unreadable file since writers repopulate it on the next pass.
pub fn update<T>(
    locations: &Locations,
    change: impl FnOnce(&mut Status) -> T,
) -> Result<T, StatusError> {
    let _held = lock::acquire(
        &lock::status_lock(locations),
        LockPurpose::StatusWrite,
        Wait::Yes,
    )
    .map_err(StatusError::Unreadable)?;
    let mut status = match read(locations) {
        Ok(status) => status,
        Err(StatusError::NewerSchema(schema)) => return Err(StatusError::NewerSchema(schema)),
        Err(_) => Status::default(),
    };
    let before = status.clone();
    let answer = change(&mut status);
    for repository in status.repositories.values_mut() {
        repository.sanitize_candidate_profile();
    }
    if status != before {
        let document = Document {
            schema: STATUS_SCHEMA,
            repositories: status.repositories,
        };
        let mut bytes = serde_json::to_vec_pretty(&document).expect("a status is plain data");
        bytes.push(b'\n');
        fs::create_dir_all(locations.store()).map_err(StatusError::Unreadable)?;
        private_files::replace(&locations.status_file(), &bytes, false)
            .map_err(StatusError::Unreadable)?;
    }
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locations() -> (tempfile::TempDir, Locations) {
        let home = tempfile::tempdir().unwrap();
        let locations = Locations::under_home(home.path());
        (home, locations)
    }

    #[test]
    fn a_status_is_written_whole_and_read_back_with_later_work_reports() {
        let (_home, locations) = locations();
        assert_eq!(read(&locations).unwrap(), Status::default());
        let name = RepositoryName::parse("apps").unwrap();
        update(&locations, |status| {
            let mut repository =
                RepositoryStatus::new("file:///srv/apps.git", CloneState::Cloning, 10);
            repository.set(
                CloneState::FetchFailed,
                Some("The last fetch failed."),
                Some(&"x".repeat(MAX_DETAIL_BYTES * 2)),
                20,
            );
            repository.report("push", true, "The push was refused.", None, 30);
            status.repositories.insert(name.clone(), repository);
        })
        .unwrap();
        let read_back = read(&locations).unwrap();
        let repository = &read_back.repositories[&name];
        assert_eq!(repository.state, CloneState::FetchFailed);
        assert_eq!(repository.updated_unix_ms, 20);
        assert!(repository.detail.as_ref().unwrap().len() <= MAX_DETAIL_BYTES);
        assert!(repository.reports["push"].failed);
        let text = fs::read_to_string(locations.status_file()).unwrap();
        assert!(text.contains("\"state\": \"fetch_failed\""), "{text}");
    }

    #[test]
    fn an_unchanged_status_is_not_written_and_a_newer_one_is_left_alone() {
        let (_home, locations) = locations();
        update(&locations, |_| ()).unwrap();
        assert!(!locations.status_file().exists());
        fs::create_dir_all(locations.store()).unwrap();
        let newer = "{\"schema\": 5, \"repositories\": {}, \"more\": []}";
        seeddesk_atomic_file::write(locations.status_file(), newer).unwrap();
        assert!(matches!(read(&locations), Err(StatusError::NewerSchema(5))));
        let refused = update(&locations, |status| {
            status.repositories.insert(
                RepositoryName::parse("apps").unwrap(),
                RepositoryStatus::new("x", CloneState::Ready, 1),
            );
        });
        assert!(matches!(refused, Err(StatusError::NewerSchema(5))));
        assert_eq!(fs::read_to_string(locations.status_file()).unwrap(), newer);
    }

    #[test]
    fn a_rewritten_history_is_kept_and_format_one_and_two_read_cleanly() {
        let (_home, locations) = locations();
        let name = RepositoryName::parse("apps").unwrap();
        let rewritten = HistoryRewritten {
            expected: "a".repeat(40),
            found: "b".repeat(40),
            at_unix_ms: 40,
        };
        update(&locations, |status| {
            let mut repository = RepositoryStatus::new("x", CloneState::Ready, 1);
            assert_eq!(repository.history_rewritten, None);
            assert_eq!(repository.candidate_profile, None);
            repository.history_rewritten = Some(rewritten.clone());
            status.repositories.insert(name.clone(), repository);
        })
        .unwrap();
        let text = fs::read_to_string(locations.status_file()).unwrap();
        assert!(text.contains("\"schema\": 4"), "{text}");
        assert_eq!(
            read(&locations).unwrap().repositories[&name].history_rewritten,
            Some(rewritten.clone())
        );

        let legacy_v1 = r#"{"schema": 1, "repositories": {"apps": {
            "url": "x", "branch": "main", "state": "ready", "updated_unix_ms": 1,
            "head": "c", "reports": {"push": {"failed": true, "message": "m", "at_unix_ms": 2}}
        }}}"#;
        let status = parse(legacy_v1.as_bytes()).unwrap();
        let repository = &status.repositories[&name];
        assert_eq!(repository.history_rewritten, None);
        assert_eq!(repository.candidate_profile, None);
        assert_eq!(repository.branch.as_deref(), Some("main"));
        assert_eq!(repository.head.as_deref(), Some("c"));
        assert!(repository.reports["push"].failed);

        let legacy_v2 = format!(
            r#"{{"schema": 2, "repositories": {{"apps": {{
                "url": "x", "branch": "main", "state": "ready", "updated_unix_ms": 1,
                "head": "c", "history_rewritten": {{"expected": "{}", "found": "{}", "at_unix_ms": 40}}
            }}}}}}"#,
            rewritten.expected, rewritten.found
        );
        let status_v2 = parse(legacy_v2.as_bytes()).unwrap();
        let repo_v2 = &status_v2.repositories[&name];
        assert_eq!(repo_v2.history_rewritten, Some(rewritten));
        assert_eq!(repo_v2.candidate_profile, None);

        fs::create_dir_all(locations.store()).unwrap();
        seeddesk_atomic_file::write(locations.status_file(), legacy_v1).unwrap();
        update(&locations, |status| {
            status.repositories.get_mut(&name).unwrap().updated_unix_ms = 3;
        })
        .unwrap();
        let text = fs::read_to_string(locations.status_file()).unwrap();
        assert!(text.contains("\"schema\": 4"), "{text}");
        assert_eq!(
            read(&locations).unwrap().repositories[&name]
                .head
                .as_deref(),
            Some("c")
        );

        for refused in [
            r#"{"schema": 1, "repositories": {"apps": {"url": "x", "state": "ready", "updated_unix_ms": 1, "history_rewritten": null}}}"#,
            r#"{"schema": 1, "repositories": {"apps": {"url": "x", "state": "ready", "updated_unix_ms": 1, "candidate_profile": null}}}"#,
            r#"{"schema": 2, "repositories": {"apps": {"url": "x", "state": "ready", "updated_unix_ms": 1, "history_rewritten": {"expected": "a", "found": "b", "at_unix_ms": 1, "more": 1}}}}"#,
            r#"{"schema": 2, "repositories": {"apps": {"url": "x", "state": "ready", "updated_unix_ms": 1, "candidate_profile": null}}}"#,
            r#"{"schema": 3, "repositories": {"apps": {"url": "x", "state": "ready", "updated_unix_ms": 1, "candidate_profile": {"commit": "a", "profile": {"highest_risk": "isolated_offline"}, "extra": 1}}}}"#,
            r#"{"schema": 4, "repositories": {"apps": {"url": "x", "state": "ready", "updated_unix_ms": 1, "candidate_profile": {"commit": "a", "profile": {"highest_risk": "isolated_offline"}, "extra": 1}}}}"#,
            r#"{"schema": 0, "repositories": {}}"#,
        ] {
            assert!(
                matches!(parse(refused.as_bytes()), Err(StatusError::Malformed(_))),
                "{refused}"
            );
        }
    }

    #[test]
    fn a_format_three_profile_is_dropped_so_its_commit_is_inspected_again() {
        let written = |schema: u32| {
            format!(
                r#"{{"schema": {schema}, "repositories": {{"apps": {{
                    "url": "x", "branch": "main", "state": "ready", "updated_unix_ms": 1,
                    "head": "c", "candidate_profile": {{"commit": "c", "profile": {{
                        "highest_risk": "isolated_offline", "themes": ["paper"]
                    }}}}
                }}}}}}"#
            )
        };
        let name = RepositoryName::parse("apps").unwrap();
        let read = |schema| parse(written(schema).as_bytes()).unwrap().repositories[&name].clone();
        assert_eq!(read(3).candidate_profile, None);
        assert_eq!(read(3).head.as_deref(), Some("c"));
        assert!(read(4).candidate_profile.is_some());
    }

    #[test]
    fn candidate_profile_roundtrips_and_bounds_and_redacts_problem_messages() {
        use crate::{
            assets::PackageProblem,
            capabilities::{
                AppCapabilities, AppManifestSummary, NetworkCapability,
                RepositoryCapabilitySummary, RiskLevel,
            },
        };
        use std::path::PathBuf;

        let (_home, locations) = locations();
        let name = RepositoryName::parse("apps").unwrap();
        let mut apps = BTreeMap::new();
        apps.insert(
            "clock".to_owned(),
            AppManifestSummary {
                id: "clock".to_owned(),
                title: "Clock".to_owned(),
                background: false,
                open_path: false,
                noninteractive: false,
                capabilities: AppCapabilities {
                    network: NetworkCapability::Internet,
                    ..AppCapabilities::default()
                },
            },
        );
        let mut profile = RepositoryCapabilitySummary {
            apps,
            themes: vec!["paper".to_owned()],
            theme_modules: BTreeMap::new(),
            theme_permissions: Default::default(),
            theme_effects: Default::default(),
            problems: vec![PackageProblem {
                directory: PathBuf::from("broken"),
                message: format!(
                    "failed at https://user:secret_tok@example.invalid/repo.git {}",
                    "z".repeat(MAX_MESSAGE_BYTES * 2)
                ),
            }],
        }
        .risk_profile();
        assert_eq!(profile.highest_risk, RiskLevel::NetworkAccess);

        let mut direct = RepositoryStatus::new(
            "https://user:secret_tok@example.invalid/r.git",
            CloneState::Ready,
            1,
        );
        direct.candidate_profile = Some(CandidateProfile {
            commit: "a".repeat(40),
            profile: profile.clone(),
        });
        direct.redact();
        let direct_msg = &direct.candidate_profile.as_ref().unwrap().profile.problems[0].message;
        assert!(!direct_msg.contains("secret_tok"), "{direct_msg}");
        assert!(
            direct_msg.len() <= MAX_MESSAGE_BYTES,
            "{}",
            direct_msg.len()
        );

        profile.problems[0].message = format!(
            "cannot read https://me:top_secret@example.invalid/repo.git {}",
            "w".repeat(MAX_MESSAGE_BYTES * 2)
        );
        update(&locations, |status| {
            let mut repo =
                RepositoryStatus::new("https://example.invalid/repo.git", CloneState::Ready, 5);
            repo.candidate_profile = Some(CandidateProfile {
                commit: "c".repeat(40),
                profile: profile.clone(),
            });
            status.repositories.insert(name.clone(), repo);
        })
        .unwrap();

        let disk = fs::read_to_string(locations.status_file()).unwrap();
        assert!(!disk.contains("top_secret"), "{disk}");
        let loaded = read(&locations).unwrap();
        let candidate = loaded.repositories[&name]
            .candidate_profile
            .as_ref()
            .expect("candidate_profile persisted");
        assert_eq!(candidate.commit, "c".repeat(40));
        assert_eq!(candidate.profile.highest_risk, RiskLevel::NetworkAccess);
        assert!(candidate.profile.apps.contains_key("clock"));
        assert_eq!(candidate.profile.themes, vec!["paper".to_owned()]);
        let saved_msg = &candidate.profile.problems[0].message;
        assert!(!saved_msg.contains("top_secret"), "{saved_msg}");
        assert!(saved_msg.len() <= MAX_MESSAGE_BYTES, "{}", saved_msg.len());
    }

    #[test]
    fn a_damaged_status_is_started_afresh_by_the_next_writer() {
        let (_home, locations) = locations();
        fs::create_dir_all(locations.store()).unwrap();
        seeddesk_atomic_file::write(locations.status_file(), "{ damaged").unwrap();
        assert!(matches!(read(&locations), Err(StatusError::Malformed(_))));
        update(&locations, |status| {
            status.repositories.insert(
                RepositoryName::parse("apps").unwrap(),
                RepositoryStatus::new("x", CloneState::Ready, 1),
            );
        })
        .unwrap();
        assert_eq!(read(&locations).unwrap().repositories.len(), 1);
    }
}

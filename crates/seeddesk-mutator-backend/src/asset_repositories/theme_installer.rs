//! Durable theme installation, independent of executable app installation.
//! Only exact committed Git objects enter the UI-owned complete catalogue.

use super::{
    committed_assets::Committed, git, log, own_text, record, repository_text, text, GitSetup,
    BUSY_RETRY, FETCH_INTERVAL, LOCAL_GIT_TIMEOUT,
};
use crate::gate::theme_preview::{
    bundle::{self, Offered, ProgramRefusal},
    PreviewHeld,
};
use seeddesk_asset_repositories::{
    approvals::{approved_theme_module, approved_theme_sight, Approvals, ApprovedRepository},
    assets::{self, AssetKind, Source, SourceError},
    configuration,
    holds::{self, Binding, HoldKind, HoldOutcome},
    lock::{self, LockPurpose, Wait},
    snapshot::{self, Snapshot},
    theme_installation::{self as metadata, ThemeAttempt},
    Locations, RepositoryName, RepositoryTrust,
};
use seeddesk_ui::appearance::theme::{
    bundle::{
        validate_relative_asset_path, ApprovedThemeModule, AssetThemeSource, ModuleDigest,
        WasmTrustContext,
    },
    repository::{self, RepositoryTheme, RepositoryThemes},
    Theme,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs,
    io::{self, Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    time::Duration,
};

use repository::{MAX_CATALOGUE_BYTES, MAX_THEMES};

pub(super) fn keep(locations: &Locations, now_unix_ms: u64) -> Duration {
    keep_unless_changing(locations, now_unix_ms, Wait::Yes)
}

/// [`keep`]. With [`Wait::No`], a pass that finds what the person lists and
/// approved being changed does nothing at all and is made again.
fn keep_unless_changing(locations: &Locations, now_unix_ms: u64, changing: Wait) -> Duration {
    let held = match lock::acquire(
        &lock::installation_lock(locations),
        LockPurpose::Installation,
        Wait::No,
    ) {
        Ok(Some(held)) => held,
        Ok(None) => return BUSY_RETRY,
        Err(error) => {
            failed(&error.to_string());
            return BUSY_RETRY;
        }
    };
    let snapshot = match snapshot::read(locations, changing) {
        Ok(Some(snapshot)) => snapshot,
        Ok(None) => return BUSY_RETRY,
        Err(error) => {
            failed(&error.to_string());
            return BUSY_RETRY;
        }
    };
    match install(
        locations,
        snapshot,
        &held,
        now_unix_ms,
        &mut || snapshot::read_whole(locations),
        &mut crate::gate::theme_preview::service,
    ) {
        Ok(()) => FETCH_INTERVAL,
        Err(error) => {
            failed(&error);
            BUSY_RETRY
        }
    }
}

fn failed(error: &str) {
    log(format!(
        "asset_themes_installation_failed reason={}",
        own_text(error)
    ));
}

fn read_catalogue(locations: &Locations) -> Result<RepositoryThemes, String> {
    let path = repository::catalogue_path(locations.home());
    let file = match fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(RepositoryThemes::default())
        }
        Err(error) => return Err(error.to_string()),
    };
    let info = file.metadata().map_err(|e| e.to_string())?;
    if !info.is_file() || info.len() > MAX_CATALOGUE_BYTES as u64 {
        return Err("The installed theme catalogue is too large or is not a regular file.".into());
    }
    let mut bytes = Vec::new();
    file.take(MAX_CATALOGUE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > MAX_CATALOGUE_BYTES {
        return Err("The installed theme catalogue exceeds 32 MiB.".into());
    }
    RepositoryThemes::read(&bytes)
}

// The I/O seam of catalogue publication, including a post-rename sync error.
trait CatalogueIo {
    fn replace(&self, path: &Path, bytes: &[u8]) -> Result<(), String>;
    fn settle(&self, file: &fs::File, path: &Path) -> Result<(), String>;
}
struct DurableCatalogueIo;
impl CatalogueIo for DurableCatalogueIo {
    fn replace(&self, path: &Path, bytes: &[u8]) -> Result<(), String> {
        let mut replacing =
            seeddesk_atomic_file::Replacing::create_with_parent_directories(path, None, false)
                .map_err(|e| e.to_string())?;
        // A new catalogue is owner-only; an existing one keeps its
        // permissions through Replacing.
        replacing
            .file()
            .set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(|e| e.to_string())?;
        replacing.write_all(bytes).map_err(|e| e.to_string())?;
        replacing
            .commit_synced_with_ancestors()
            .map_err(|e| e.to_string())
    }
    fn settle(&self, file: &fs::File, path: &Path) -> Result<(), String> {
        seeddesk_atomic_file::sync_file_with_ancestors(file, path).map_err(|e| e.to_string())
    }
}

fn publish_catalogue(
    path: &Path,
    before: &RepositoryThemes,
    candidate: &RepositoryThemes,
    io: &impl CatalogueIo,
) -> Result<(), String> {
    let bytes = candidate.to_bytes()?;
    if before.themes != candidate.themes {
        io.replace(path, &bytes)?;
    } else if path.exists() {
        let file = fs::File::open(path).map_err(|e| e.to_string())?;
        io.settle(&file, path)?;
    }
    Ok(())
}

struct Reconciliation {
    attempt: metadata::RepositoryThemes,
    retry_discovery: bool,
}

const ENDED_PREVIEW_MESSAGE: &str =
    "A theme preview was ended because SeedDesk no longer shows its theme from this repository.";

/// Which of what the person approved a pass could read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Readable {
    #[default]
    All,
    /// All but the theme programs, of which none is approved then.
    NoPrograms,
    /// Not even the approvals record: nothing is approved.
    Nothing,
}

impl Readable {
    fn of(snapshot: &Snapshot) -> Self {
        match (&snapshot.approvals, &snapshot.theme_modules) {
            (Err(_), _) => Self::Nothing,
            (Ok(_), Err(_)) => Self::NoPrograms,
            (Ok(_), Ok(())) => Self::All,
        }
    }
}

/// What the person's list and approvals say about a repository, as far as
/// the trust its themes are applied with depends on it: its kind and, for an
/// external one, the commit the person approved and the record of that.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Listed<'a> {
    trust: RepositoryTrust,
    approved_commit: Option<&'a str>,
    record: Option<&'a ApprovedRepository>,
    readable: Readable,
}

impl<'a> Listed<'a> {
    /// `approvals` are the record's, or nothing while it cannot be read,
    /// which approves nothing.
    fn of(
        entry: &'a configuration::RepositoryEntry,
        approvals: Option<&'a Approvals>,
        readable: Readable,
    ) -> Self {
        let external = entry.trust.is_external();
        Self {
            trust: entry.trust,
            approved_commit: entry.approved_commit.as_deref().filter(|_| external),
            record: approvals
                .filter(|_| external)
                .and_then(|approvals| approvals.repository(&entry.name)),
            readable: if external { readable } else { Readable::All },
        }
    }

    fn still_said_by(&self, name: &RepositoryName, snapshot: &Snapshot) -> bool {
        let readable = Readable::of(snapshot);
        snapshot.configuration.as_ref().is_ok_and(|configuration| {
            configuration.repository(name).is_some_and(|entry| {
                Listed::of(entry, snapshot.approvals.as_ref().ok(), readable) == *self
            })
        })
    }

    /// The trust the theme `id` installed from `commit` is applied with: the
    /// broker's own reading (`resolve_render_daemon_theme_bundle`) and the
    /// renderer's, and with it the budgets its bundle is held to and which
    /// program it may run.
    fn trust_of(&self, id: &str, commit: &str) -> WasmTrustContext {
        let approved = approved_theme_module(self.approved_commit, self.record, id).and_then(
            |(commit, module)| {
                Some(ApprovedThemeModule {
                    commit,
                    module: ModuleDigest::parse(module)?,
                })
            },
        );
        WasmTrustContext::for_asset_repository(AssetThemeSource {
            co_developed: self.trust.is_co_dev(),
            preview: false,
            commit,
            approved,
            approved_commit: self.approved_commit,
            sighted: approved_theme_sight(self.approved_commit, self.record, id),
        })
    }

    /// [`trust_of`](Self::trust_of), with why a program may not run under it.
    fn offered(&self, id: &str, commit: &str) -> Offered {
        Offered {
            trust: self.trust_of(id, commit),
            program: if self.readable != Readable::All {
                ProgramRefusal::Unreadable
            } else if self.recorded() == Some(commit) {
                ProgramRefusal::Unrecorded
            } else {
                ProgramRefusal::NotApproved
            },
        }
    }

    fn recorded(&self) -> Option<&'a str> {
        self.approved_commit
            .filter(|commit| self.record.is_some_and(|record| record.commit == *commit))
    }

    /// True if the clone at `head` has not yet reached the approved commit, meaning another
    /// commit's theme is only awaiting update. Its program does not run meanwhile: the broker runs
    /// programs only from the approved commit itself.
    fn awaits_update(&self, commit: &str, head: Option<&str>) -> bool {
        self.trust.is_external()
            && self.readable == Readable::All
            && self
                .recorded()
                .is_some_and(|approved| approved != commit && head != Some(approved))
    }

    fn removal(&self, id: &str, commit: &str) -> String {
        const AGAIN: &str = "in Settings, under Asset Repositories, to install it again.";
        let why = match self.readable {
            Readable::Nothing => {
                "SeedDesk cannot read what you approved, so the small program it brings is not \
                 approved. It is installed again once that can be read."
                    .to_owned()
            }
            Readable::NoPrograms => {
                "SeedDesk cannot read which small programs of themes you approved, and it brings \
                 one. It is installed again once that can be read."
                    .to_owned()
            }
            Readable::All => match (self.approved_commit, self.recorded()) {
                (None, _) => format!(
                    "no commit of its repository is approved, and it brings a small program. \
                     Approve a commit holding it {AGAIN}"
                ),
                (Some(_), None) => format!(
                    "SeedDesk has no record of you approving the commit its repository is listed \
                     with, and it brings a small program. Approve the commit again {AGAIN}"
                ),
                (Some(_), Some(approved)) if approved != commit => {
                    "it brings a small program, which runs only from the commit you approved, and \
                     its version from that commit was not installed."
                        .to_owned()
                }
                _ => match approved_theme_module(self.approved_commit, self.record, id) {
                    Some(_) => format!(
                        "SeedDesk has a record of you approving another small program than the \
                         one it brings. Approve its commit again {AGAIN}"
                    ),
                    None => format!(
                        "SeedDesk has no record of you approving the small program it brings. \
                         Approve its commit again {AGAIN}"
                    ),
                },
            },
        };
        format!("{id}: The installed theme was removed because {why}")
    }

    /// Cache key binding validation attempts to build ID (fixes checks), repository trust (fixes
    /// bundle budgets), and approved commit/programs (decides what may run). Hashed to a digest so
    /// it fits the attempt record regardless of build ID length.
    fn validator(&self) -> String {
        let mut digest = Sha256::new();
        digest.update(seeddesk_core::build_identity::build_id().as_bytes());
        digest.update([0, u8::from(self.trust.is_external())]);
        if self.readable != Readable::All {
            digest.update([1]);
        }
        if let Some(commit) = self.approved_commit {
            digest.update([0]);
            digest.update(commit.as_bytes());
            for (theme, module) in self
                .record
                .filter(|record| record.commit == commit)
                .into_iter()
                .flat_map(|record| &record.theme_modules)
            {
                digest.update([0]);
                digest.update(theme.as_bytes());
                digest.update([0]);
                digest.update(module.as_bytes());
            }
        }
        seeddesk_core::digest::hex(digest.finalize())
    }
}

/// What [`validator`](Listed::validator) says for a previewed theme's
/// repository, whose approvals decide nothing about it.
fn preview_validator(co_developed: bool) -> String {
    Listed {
        trust: if co_developed {
            RepositoryTrust::CoDev
        } else {
            RepositoryTrust::External
        },
        approved_commit: None,
        record: None,
        readable: Readable::All,
    }
    .validator()
}

/// Under what an installed theme only waiting for its update is recorded as
/// kept: never what `validator` settles, so it is checked again once the
/// clone has reached the approved commit.
fn waiting_validator(validator: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(validator.as_bytes());
    digest.update(b" waiting for its update");
    seeddesk_core::digest::hex(digest.finalize())
}

/// The problem lines of themes [`drop_themes_beyond_trust`] removed, by id.
type Removals = BTreeMap<String, String>;

fn waits(id: &str) -> String {
    format!(
        "{id}: The installed theme stays until the commit you approved is installed. Until then \
         the small program it brings does not run, and it draws without the pictures, fonts and \
         materials it brings."
    )
}

#[derive(Default)]
struct Dropped {
    removed: Removals,
    passed: BTreeMap<String, metadata::KeptTheme>,
    waiting: Vec<String>,
}

/// Prunes installed themes of `name` whose materialized bundles fail current `listed` trust,
/// approval, or SeedDesk limits, so keeping a last working version never bypasses tightened checks.
/// Skips re-reading themes `recorded` as passing `validator` at that exact commit; unreadable
/// bundles are left to presence checks and not recorded.
fn drop_themes_beyond_trust(
    catalogue: &mut RepositoryThemes,
    name: &RepositoryName,
    listed: Listed<'_>,
    validator: &str,
    head: Option<&str>,
    recorded: Option<&metadata::RepositoryThemes>,
    home: &Path,
) -> Dropped {
    let mut dropped = Dropped::default();
    catalogue.themes.retain(|theme| {
        let Some(spec) = theme
            .theme
            .bundle
            .as_ref()
            .filter(|_| theme.repository == name.as_str())
        else {
            return true;
        };
        let kept = metadata::KeptTheme {
            commit: theme.commit.clone(),
            validator: validator.to_owned(),
        };
        let recorded = recorded.and_then(|record| record.kept.get(&theme.id));
        if recorded == Some(&kept) {
            dropped.passed.insert(theme.id.clone(), kept);
            return true;
        }
        let waiting = listed
            .awaits_update(&theme.commit, head)
            .then(|| metadata::KeptTheme {
                commit: theme.commit.clone(),
                validator: waiting_validator(validator),
            });
        if let Some(waiting) = waiting
            .as_ref()
            .filter(|waiting| recorded == Some(*waiting))
        {
            dropped.passed.insert(theme.id.clone(), waiting.clone());
            dropped.waiting.push(theme.id.clone());
            return true;
        }
        let target = repository::bundle_dir(home, &theme.repository, &theme.id, &theme.commit);
        let trust = listed.trust_of(&theme.id, &theme.commit);
        let (reason, program) = match bundle::check_materialized_for_sounds(
            &target,
            spec,
            Some(&theme.theme.sounds),
            trust,
        ) {
            bundle::Materialized::Passes => {
                dropped.passed.insert(theme.id.clone(), kept);
                return true;
            }
            // Not recorded: its presence checks repair it, and looking at it
            // again finds a missing or oversized file before reading any.
            bundle::Materialized::Unreadable => return true,
            bundle::Materialized::Refused { reason, program } => (reason, program),
        };
        if let (true, Some(waiting), Some(module)) = (program, waiting, &spec.wasm) {
            let approved = WasmTrustContext::ExternalRepository {
                approved_module: ModuleDigest::parse(&module.sha256),
                sighted: false,
            };
            if bundle::check_materialized_for_sounds(
                &target,
                spec,
                Some(&theme.theme.sounds),
                approved,
            ) == bundle::Materialized::Passes
            {
                dropped.passed.insert(theme.id.clone(), waiting);
                dropped.waiting.push(theme.id.clone());
                return true;
            }
        }
        log(format!(
            "asset_themes_removed_beyond_trust reference={} commit={} reason={}",
            own_text(&format!("{}:{}", theme.repository, theme.id)),
            theme.commit,
            repository_text(listed.trust, &reason)
        ));
        let line = if program {
            listed.removal(&theme.id, &theme.commit)
        } else {
            format!(
                "{}: The installed theme was removed because it no longer fits SeedDesk's limits \
                 for its repository: {reason}",
                theme.id
            )
        };
        dropped.removed.insert(
            theme.id.clone(),
            seeddesk_asset_repositories::bounded_text(&line, 1024),
        );
        false
    });
    dropped
}

fn bundle_materialized(home: &Path, theme: &RepositoryTheme) -> bool {
    theme.theme.bundle.is_none()
        || bundle::is_present(&repository::bundle_dir(
            home,
            &theme.repository,
            &theme.id,
            &theme.commit,
        ))
}

/// A removed bundle directory unsettles its repository, so the next pass
/// materializes it again even though nothing in the repository changed.
fn attempt_is_settled(
    old: &metadata::RepositoryThemes,
    commit: &str,
    validator: &str,
    catalogue: &RepositoryThemes,
    name: &RepositoryName,
    home: &Path,
) -> bool {
    old.commit == commit
        && old.validator == validator
        && old.assets.iter().all(|(id, attempt)| {
            !attempt.retry
                && (attempt.problem.is_some()
                    || catalogue.themes.iter().any(|theme| {
                        theme.repository == name.as_str()
                            && &theme.id == id
                            && bundle_materialized(home, theme)
                    }))
        })
}

fn remember_attempt(
    attempts: &mut metadata::Record,
    name: &RepositoryName,
    result: Reconciliation,
) {
    if result.retry_discovery {
        // Preserve kept themes under an unsettled attempt on retry_discovery so partial discoveries
        // aren't cached across restarts while avoiding re-reads.
        let kept = attempts
            .repositories
            .get(name)
            .map(|record| record.kept.clone())
            .unwrap_or_default();
        match kept.values().next().map(|kept| kept.commit.clone()) {
            Some(commit) => {
                attempts.repositories.insert(
                    name.clone(),
                    metadata::RepositoryThemes {
                        commit,
                        kept,
                        ..Default::default()
                    },
                );
            }
            None => {
                attempts.repositories.remove(name);
            }
        }
    } else {
        attempts.repositories.insert(name.clone(), result.attempt);
    }
}

trait ThemeSource: Source {
    fn fingerprint(&self, package: &assets::Package) -> String;
    /// Look up these repository-relative paths together before they are read.
    fn prefetch(&self, _paths: &[PathBuf]) -> Result<(), String> {
        Ok(())
    }
    /// The exact bytes of one declared bundle file inside the package
    /// directory: never a link, a folder or more than its limit.
    fn read_bundle_file(
        &self,
        package: &assets::Package,
        declared: &bundle::Declared,
    ) -> Result<Vec<u8>, SourceError> {
        let described = |message: String| {
            format!(
                "The theme bundle file {:?} cannot be installed: {message}",
                declared.path
            )
        };
        validate_relative_asset_path(&declared.path)
            .map_err(|reason| SourceError::Refused(described(reason)))?;
        let limit = usize::try_from(declared.read_limit)
            .map_err(|_| SourceError::Refused(described("it is too large.".into())))?;
        self.read_classified(&package.directory.join(&declared.path), limit)
            .map_err(|error| match error {
                SourceError::Operational(message) => SourceError::Operational(described(message)),
                SourceError::Refused(message) => SourceError::Refused(described(message)),
            })
    }
}
impl ThemeSource for Committed<'_> {
    fn fingerprint(&self, package: &assets::Package) -> String {
        Committed::fingerprint(self, package)
    }
    fn prefetch(&self, paths: &[PathBuf]) -> Result<(), String> {
        Committed::prefetch(self, paths)
    }
}

/// Runs one installation pass: `again` re-reads config and approvals right before installing from
/// an approved commit, deferring the repository to the next pass if they changed. `call` reaches
/// the desktop appearance service to restore the prior selection when a preview is withdrawn.
fn install(
    locations: &Locations,
    snapshot: Snapshot,
    held: &lock::HeldLock,
    now: u64,
    again: &mut dyn FnMut() -> io::Result<Snapshot>,
    call: &mut dyn FnMut(
        seeddesk_ui::appearance::service::Operation,
    ) -> anyhow::Result<seeddesk_ui::appearance::service::Reply>,
) -> Result<(), String> {
    let readable = Readable::of(&snapshot);
    let configuration = snapshot.configuration.map_err(|e| e.to_string())?;
    let approvals = snapshot
        .approvals
        .inspect_err(|error| {
            log(format!(
                "asset_themes_approvals_unreadable reason={}",
                own_text(&error.to_string())
            ));
        })
        .ok();
    if let Err(error) = snapshot.theme_modules {
        log(format!(
            "asset_themes_programs_unreadable reason={}",
            own_text(&error.to_string())
        ));
    }
    let before = read_catalogue(locations)?;
    let (previous, rebuild_cache) = match metadata::read(locations) {
        Ok(previous) => (previous, false),
        Err(error) => {
            // Validation attempts are derived cache. The durable catalogue,
            // rather than this cache, owns installed data and repository holds.
            log(format!(
                "asset_themes_cache_unreadable reason={}",
                own_text(&error)
            ));
            (metadata::Record::default(), true)
        }
    };
    let mut attempts = previous.clone();
    let mut catalogue = before.clone();
    let mut known = previous
        .repositories
        .keys()
        .cloned()
        .collect::<BTreeSet<_>>();
    // Includes holds left before a publication failed, even if it never made
    // an attempt record. This holder never owns an application's hold.
    if let Ok(entries) = fs::read_dir(locations.store().join(".holds")) {
        known.extend(entries.flatten().filter_map(|entry| {
            entry
                .file_name()
                .to_str()
                .and_then(|name| RepositoryName::parse(name).ok())
        }));
    }
    for theme in &before.themes {
        known.insert(RepositoryName::parse(&theme.repository).map_err(|e| e.to_string())?);
    }
    catalogue.themes.retain(|theme| {
        configuration
            .repositories
            .iter()
            .any(|entry| entry.name.as_str() == theme.repository)
    });
    attempts
        .repositories
        .retain(|name, _| configuration.repository(name).is_some());
    let mut reports = BTreeMap::new();
    let mut removed: BTreeMap<RepositoryName, Removals> = BTreeMap::new();
    let mut waiting: BTreeMap<RepositoryName, Vec<String>> = BTreeMap::new();
    for entry in &configuration.repositories {
        known.insert(entry.name.clone());
        let listed = Listed::of(entry, approvals.as_ref(), readable);
        let validator = listed.validator();
        let validator = validator.as_str();
        let directory = locations.clone_directory(&entry.name);
        let head = if (entry.trust.is_co_dev() || entry.approved_commit.is_some())
            && directory.exists()
            && holds::hold(
                locations,
                &entry.name,
                HoldKind::Installation,
                metadata::THEME_HOLDER,
                Binding::Durable,
                now,
            )
            .map_err(|e| e.to_string())?
                == HoldOutcome::Held
        {
            Some(
                text(git(
                    locations,
                    GitSetup::of(entry.trust),
                    Some(&directory),
                    ["rev-parse", "--verify", "HEAD^{commit}"].map(OsStr::new),
                    LOCAL_GIT_TIMEOUT,
                ))
                .map(|commit| commit.trim().to_owned()),
            )
        } else {
            None
        };
        // Asked before anything of the repository is touched, so one whose
        // approval was changed meanwhile is left exactly as it was.
        let approved_head = head
            .as_ref()
            .and_then(|head| head.as_ref().ok())
            .filter(|head| {
                entry.trust.is_external() && entry.approved_commit.as_ref() == Some(*head)
            });
        let verified = match approved_head {
            None => None,
            Some(head) => {
                let Some(snapshot) = again()
                    .ok()
                    .filter(|again| listed.still_said_by(&entry.name, again))
                else {
                    continue;
                };
                match super::verify_external_capability_approval_in(
                    snapshot,
                    locations,
                    &directory,
                    &entry.name,
                    head,
                ) {
                    Ok(super::Verified::Superseded) => continue,
                    verified => Some(verified),
                }
            }
        };
        // Themes kept from checks made under another trust, another approval
        // or another SeedDesk are held to the current ones first, whether or
        // not this pass reaches the repository's commit.
        let recorded = attempts.repositories.get(&entry.name);
        if recorded.is_none_or(|old| old.validator != validator) {
            let dropped = drop_themes_beyond_trust(
                &mut catalogue,
                &entry.name,
                listed,
                validator,
                head.as_ref()
                    .and_then(|head| head.as_ref().ok())
                    .map(String::as_str),
                recorded,
                locations.home(),
            );
            if !dropped.removed.is_empty() {
                removed.insert(entry.name.clone(), dropped.removed);
            }
            if !dropped.waiting.is_empty() {
                waiting.insert(entry.name.clone(), dropped.waiting);
            }
            let passed = dropped.passed;
            // Recorded like a validation, so the next pass reads none of
            // them again until the validator or the commit changes.
            match attempts.repositories.get_mut(&entry.name) {
                Some(record) => record.kept = passed,
                None => {
                    if let Some(commit) = passed.values().next().map(|kept| kept.commit.clone()) {
                        attempts.repositories.insert(
                            entry.name.clone(),
                            metadata::RepositoryThemes {
                                commit,
                                kept: passed,
                                ..Default::default()
                            },
                        );
                    }
                }
            }
        }
        let commit = match head {
            None => continue,
            Some(Ok(commit)) => commit,
            Some(Err(error)) => {
                if !entry.trust.is_external() {
                    reports.insert(entry.name.clone(), vec![error]);
                }
                continue;
            }
        };
        if entry.trust.is_external() {
            if entry.approved_commit.as_deref() != Some(commit.as_str()) {
                continue;
            }
            match verified {
                Some(Ok(_)) => super::clear_ratchet_report(locations, &entry.name),
                None => continue,
                Some(Err(reason)) => {
                    log(format!(
                        "asset_themes_ratchet_refused name={} commit={commit} reason={}",
                        entry.name,
                        repository_text(entry.trust, &reason)
                    ));
                    super::record_ratchet_failure(locations, &entry.name, &reason, now);
                    continue;
                }
            }
        }
        let result = (|| {
            let old = attempts.repositories.get(&entry.name);
            if let Some(old) = old.filter(|old| {
                attempt_is_settled(
                    old,
                    &commit,
                    validator,
                    &catalogue,
                    &entry.name,
                    locations.home(),
                )
            }) {
                return Ok(Reconciliation {
                    attempt: old.clone(),
                    retry_discovery: false,
                });
            }
            let source = Committed::open(locations, &directory, &commit)?;
            reconcile(
                &source,
                &entry.name,
                &|id| listed.offered(id, &commit),
                &commit,
                validator,
                old,
                &mut catalogue,
                &repository::validate_theme,
                locations.home(),
            )
        })();
        match result {
            Ok(result) => {
                // A theme the approved commit simply no longer holds was not
                // refused, and goes as quietly as any other does.
                if let Some(removed) = removed
                    .get_mut(&entry.name)
                    .filter(|_| !result.retry_discovery && result.attempt.commit == commit)
                {
                    removed.retain(|id, _| {
                        result.attempt.assets.contains_key(id)
                            || result
                                .attempt
                                .problems
                                .iter()
                                .any(|problem| problem.starts_with(&format!("{id}: ")))
                    });
                }
                reports.insert(entry.name.clone(), result.attempt.problems.clone());
                remember_attempt(&mut attempts, &entry.name, result);
            }
            Err(error) => {
                reports.insert(entry.name.clone(), vec![error]);
            }
        }
    }
    let mut removed_lines = BTreeMap::new();
    for (name, problems) in removed {
        // A theme the same pass installed again, as from a newly approved
        // commit, was updated rather than removed.
        let problems = problems
            .into_iter()
            .filter(|(id, _)| {
                !catalogue
                    .themes
                    .iter()
                    .any(|theme| theme.repository == name.as_str() && &theme.id == id)
            })
            .map(|(_, problem)| problem)
            .collect::<Vec<_>>();
        if !problems.is_empty() {
            removed_lines.insert(name.clone(), problems.clone());
            reports
                .entry(name)
                .or_insert_with(Vec::new)
                .extend(problems);
        }
    }
    // What the last attempt reported stands while a repository's update waits,
    // with what that means for its themes until then beside it.
    for name in waiting.keys() {
        reports.entry(name.clone()).or_insert_with(|| {
            attempts
                .repositories
                .get(name)
                .map(|record| record.problems.clone())
                .unwrap_or_default()
        });
    }
    catalogue
        .themes
        .sort_by(|a, b| (&a.repository, &a.id).cmp(&(&b.repository, &b.id)));
    let path = repository::catalogue_path(locations.home());
    publish_catalogue(&path, &before, &catalogue, &DurableCatalogueIo)?;
    // Only once the catalogue no longer names them may retired bundles go.
    let keep = catalogue
        .themes
        .iter()
        .filter(|theme| theme.theme.bundle.is_some())
        .map(|theme| {
            (
                theme.repository.clone(),
                theme.id.clone(),
                theme.commit.clone(),
            )
        })
        .collect();
    if let Err(error) = bundle::retain_only(&repository::bundles_root(locations.home()), &keep) {
        log(format!(
            "asset_themes_bundles_uncollected reason={}",
            own_text(&error.to_string())
        ));
    }
    // A preview Try shows is held to its repository's current trust too,
    // its earlier selection judged against the catalogue just published.
    let mut ended_previews = BTreeMap::new();
    match crate::gate::theme_preview::hold_preview_to_trust(
        locations.home(),
        &mut attempts.preview,
        &preview_validator,
        call,
    ) {
        PreviewHeld::Withdrawn(withdrawn) => {
            if let Ok(repository) = RepositoryName::parse(&withdrawn.repository) {
                attempts.ended_preview = Some(metadata::EndedPreview {
                    repository,
                    message: seeddesk_asset_repositories::bounded_text(
                        &format!(
                            "{}: {} {}{}",
                            withdrawn.id,
                            if withdrawn.program {
                                "The theme preview was ended."
                            } else {
                                "The theme preview was ended because the theme no longer fits \
                                 SeedDesk's limits for its repository:"
                            },
                            withdrawn.reason,
                            if withdrawn.restore_failed.is_some() {
                                " The theme chosen before it could not be chosen again; choose \
                                 a theme in Settings."
                            } else {
                                ""
                            }
                        ),
                        1024,
                    ),
                });
            }
        }
        // A later preview is a state of its own: the earlier ending is no
        // longer what the person needs to read.
        PreviewHeld::Shown => attempts.ended_preview = None,
        PreviewHeld::Absent | PreviewHeld::Unknown => {}
    }
    // Reported with its repository on every pass until then, whatever else
    // the pass reports for it.
    if let Some(ended) = attempts.ended_preview.as_ref().filter(|ended| {
        configuration
            .repositories
            .iter()
            .any(|entry| entry.name == ended.repository)
    }) {
        ended_previews.insert(ended.repository.clone(), ended.message.clone());
    } else {
        attempts.ended_preview = None;
    }
    if rebuild_cache || attempts != previous {
        if let Err(error) = metadata::write(locations, &attempts, held) {
            // This is derived validation cache, never catalogue ownership.
            // The durable catalogue already decides which holds can end.
            log(format!(
                "asset_themes_cache_unwritten reason={}",
                own_text(&error.to_string())
            ));
        }
    }
    for name in known {
        if !catalogue
            .themes
            .iter()
            .any(|theme| theme.repository == name.as_str())
        {
            holds::release(
                locations,
                &name,
                HoldKind::Installation,
                metadata::THEME_HOLDER,
            )
            .map_err(|e| e.to_string())?;
        }
    }
    // A repository this pass did not reach keeps its report, but a change of
    // the ended preview it names is written into that report at once.
    let ended_changed = previous.ended_preview != attempts.ended_preview;
    let unreached = [&previous.ended_preview, &attempts.ended_preview]
        .into_iter()
        .flatten()
        .map(|ended| ended.repository.clone())
        .filter(|name| ended_changed && !reports.contains_key(name))
        .collect::<BTreeSet<_>>();
    for name in &unreached {
        let count = catalogue
            .themes
            .iter()
            .filter(|theme| theme.repository == name.as_str())
            .count();
        let earlier = previous
            .ended_preview
            .as_ref()
            .filter(|ended| &ended.repository == name);
        let ended = ended_previews.get(name);
        record(locations, name, |status| {
            let Some(status) = status else {
                return;
            };
            let old = status.reports.get("themes");
            let mut lines = old
                .and_then(|old| old.detail.as_deref())
                .map(|detail| detail.lines().map(str::to_owned).collect::<Vec<_>>())
                .unwrap_or_default();
            // The ended line leads the detail, where bounding it never cuts
            // it, so it is found by the whole message the record keeps.
            lines.retain(|line| earlier.is_none_or(|earlier| line != &earlier.message));
            let others = !lines.is_empty();
            if let Some(ended) = ended {
                lines.insert(0, ended.clone());
            }
            let failed = !lines.is_empty();
            let message = match old.filter(|_| others) {
                Some(old) => old.message.clone(),
                None if ended.is_some() => ENDED_PREVIEW_MESSAGE.into(),
                None => format!("{count} repository themes installed."),
            };
            let detail =
                failed.then(|| seeddesk_asset_repositories::bounded_text(&lines.join("\n"), 4096));
            status.report("themes", failed, &message, detail.as_deref(), now);
        });
    }
    for (name, problems) in reports {
        let count = catalogue
            .themes
            .iter()
            .filter(|theme| theme.repository == name.as_str())
            .count();
        let ended = ended_previews.get(&name);
        let failed = !problems.is_empty() || ended.is_some();
        let removed = removed_lines.remove(&name).unwrap_or_default();
        let waiting: Vec<String> = waiting
            .get(&name)
            .into_iter()
            .flatten()
            .map(|id| waits(id))
            .collect();
        let mut message = Vec::new();
        if problems.len() > removed.len() {
            message.push(
                "Some theme packages could not be installed. Their last working versions were kept where available."
                    .to_owned(),
            );
        } else if problems.is_empty() {
            message.push(if ended.is_some() {
                ENDED_PREVIEW_MESSAGE.to_owned()
            } else {
                format!("{count} repository themes installed.")
            });
        }
        // What was taken from the person, and what differs until an update
        // is installed, is what Settings shows; the detail names the rest.
        message.extend(removed);
        message.extend(waiting.iter().cloned());
        let message = seeddesk_asset_repositories::bounded_text(&message.join(" "), 1024);
        let detail = (failed || !waiting.is_empty()).then(|| {
            seeddesk_asset_repositories::bounded_text(
                // The ended line leads, so bounding the detail never cuts it
                // and a later pass finds it whole to remove.
                &ended
                    .into_iter()
                    .chain(&problems)
                    .chain(&waiting)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("\n"),
                4096,
            )
        });
        record(locations, &name, |status| {
            if let Some(status) = status {
                if !status.reports.get("themes").is_some_and(|old| {
                    old.failed == failed && old.message == message && old.detail == detail
                }) {
                    status.report("themes", failed, &message, detail.as_deref(), now);
                }
            }
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn reconcile(
    source: &impl ThemeSource,
    name: &RepositoryName,
    offered: &dyn Fn(&str) -> Offered,
    commit: &str,
    validator: &str,
    old: Option<&metadata::RepositoryThemes>,
    catalogue: &mut RepositoryThemes,
    validate: &impl Fn(&str, &str) -> Result<Theme, String>,
    home: &Path,
) -> Result<Reconciliation, String> {
    let detailed = assets::discover_source_detailed(source)?;
    let retry_discovery = !detailed.retryable.is_empty();
    let discovered = detailed.discovery;
    let themes = discovered
        .packages
        .iter()
        .filter(|p| p.kind == AssetKind::Theme)
        .collect::<Vec<_>>();
    let keep = themes
        .iter()
        .map(|p| p.id.clone())
        .chain(
            discovered
                .problems
                .iter()
                .filter_map(|p| p.directory.to_str().map(str::to_owned)),
        )
        .collect::<BTreeSet<_>>();
    catalogue
        .themes
        .retain(|theme| theme.repository != name.as_str() || keep.contains(&theme.id));
    let mut attempt = metadata::RepositoryThemes {
        commit: commit.into(),
        validator: validator.into(),
        kept: BTreeMap::new(),
        assets: BTreeMap::new(),
        problems: discovered
            .problems
            .iter()
            .take(MAX_THEMES)
            .map(|p| {
                seeddesk_asset_repositories::bounded_text(
                    &format!("{}: {}", p.directory.display(), p.message),
                    1024,
                )
            })
            .collect(),
    };
    for package in themes {
        let offered = offered(&package.id);
        let trust = offered.trust;
        let inputs = source.fingerprint(package);
        let cached = old
            .filter(|old| old.validator == validator)
            .and_then(|old| old.assets.get(&package.id))
            .filter(|old| old.inputs == inputs && !old.retry);
        // A cached success stands only while its bundle is still on disk.
        let installed = catalogue.themes.iter().any(|theme| {
            theme.repository == name.as_str()
                && theme.id == package.id
                && bundle_materialized(home, theme)
        });
        let mut retry = false;
        let problem = if let Some(cached) =
            cached.filter(|cached| cached.problem.is_some() || installed)
        {
            cached.problem.clone()
        } else {
            let result = (|| {
                let bytes = source
                    .read(
                        &package.directory.join(&package.file),
                        assets::MAX_THEME_BYTES,
                    )
                    .inspect_err(|_| {
                        retry = true;
                    })?;
                let written = std::str::from_utf8(&bytes)
                    .map_err(|_| "The theme file is not UTF-8.".to_owned())?;
                let theme = validate(&package.id, written)?;
                let bundled = match &theme.bundle {
                    Some(spec) => Some((
                        spec.clone(),
                        read_bundle(source, package, spec, &theme.sounds, offered).map_err(
                            |error| match error {
                                SourceError::Operational(message) => {
                                    retry = true;
                                    message
                                }
                                SourceError::Refused(message) => message,
                            },
                        )?,
                    )),
                    None => None,
                };
                let entry = RepositoryTheme {
                    repository: name.to_string(),
                    id: package.id.clone(),
                    commit: commit.into(),
                    request: bundle::requested_access(&package.theme_permissions, &bytes),
                    theme,
                };
                let mut candidate = catalogue.clone();
                candidate
                    .themes
                    .retain(|theme| theme.repository != name.as_str() || theme.id != package.id);
                if candidate.themes.len() >= MAX_THEMES {
                    retry = true;
                    return Err("The installed theme catalogue already has 128 themes.".into());
                }
                candidate.themes.push(entry);
                candidate.to_bytes().inspect_err(|_| {
                    retry = true;
                })?;
                if let Some((spec, files)) = &bundled {
                    // On disk before the catalogue that names it is published.
                    let target = repository::bundle_dir(home, name.as_str(), &package.id, commit);
                    bundle::materialize(&target, &bytes, spec, trust, files).map_err(|error| {
                        retry = true;
                        format!("The theme bundle could not be written: {error}")
                    })?;
                }
                *catalogue = candidate;
                Ok::<(), String>(())
            })();
            result
                .err()
                .map(|problem| seeddesk_asset_repositories::bounded_text(&problem, 1024))
        };
        if let Some(problem) = &problem {
            if attempt.problems.len() < MAX_THEMES {
                attempt
                    .problems
                    .push(seeddesk_asset_repositories::bounded_text(
                        &format!("{}: {problem}", package.id),
                        1024,
                    ));
            }
        }
        if attempt.assets.len() < MAX_THEMES {
            attempt.assets.insert(
                package.id.clone(),
                ThemeAttempt {
                    inputs,
                    problem,
                    retry,
                },
            );
        }
    }
    Ok(Reconciliation {
        attempt,
        retry_discovery,
    })
}

fn read_bundle(
    source: &impl ThemeSource,
    package: &assets::Package,
    spec: &seeddesk_ui::appearance::theme::bundle::ThemeBundleSpec,
    sounds: &seeddesk_ui::appearance::theme::sounds::Sounds,
    offered: Offered,
) -> Result<bundle::Files, SourceError> {
    let declared = bundle::declared(spec, offered.trust).map_err(SourceError::Refused)?;
    source
        .prefetch(
            &declared
                .iter()
                .map(|declared| package.directory.join(&declared.path))
                .collect::<Vec<_>>(),
        )
        .map_err(SourceError::Operational)?;
    bundle::collect_for_sounds(spec, Some(sounds), offered, |declared| {
        source.read_bundle_file(package, declared)
    })
}

#[cfg(test)]
#[path = "theme_installer_tests.rs"]
mod tests;

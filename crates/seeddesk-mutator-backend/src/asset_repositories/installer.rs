//! Installing repositories' built apps, and keeping each app's last good
//! build.
//!
//! Whatever builds a repository's apps hands each build over with
//! [`hand_over`]: the commit it built, the repository catalog of the apps
//! that built (the repository catalog schema, whose build identity is that commit), each of their
//! executables with the keys of their own gate build jobs, and why each
//! other app did not build. The installer keeps
//! the built executables in the store's `.installed/<name>/` — each app's
//! last good build, recorded through `seeddesk_asset_repositories::installation`
//! — and installs them into SeedDesk's user application layer through
//! [`MutatorLayer`]. An app that failed to build keeps the build it had, in the
//! layer and in the store, and the page says what failed; an app the
//! repository no longer has is taken out of the layer.
//!
//! The guardian's keeper brings the layer into line with that record on
//! every pass ([`Installer::keep`]), so an app the layer lost is installed
//! again from its kept build, a change the broker was too busy for is asked
//! for again, and a repository removed from the list has its apps taken out
//! before its clone retires.
//!
//! The layer is one for every repository, so what each gets is decided for
//! all of them at once: in the order the person listed the repositories, an
//! app is installed unless one listed before it has an app with the same ID,
//! the same name, or a claim on the same kind of file, which the layer
//! cannot hold twice. Every change is made under the installation lock, so
//! several Mutators of the same person never interleave theirs.
//!
//! No app of a repository stands in for one of SeedDesk's own. An app asking
//! to be left out of Start, search and Open with, which only SeedDesk's own
//! programs may, is never installed. An app with the ID or the name of one of
//! SeedDesk's own is refused by the broker, which alone knows the running
//! desktop's apps; the installer tells the person why on the repository's
//! row and installs the build's other apps.
//!
//! The layer holds at most [`MAX_REPOSITORY_APPLICATIONS`] entries, and the
//! desktop has room for only so many apps beside its own: a change that does
//! not fit installs what does — an app replacing one already installed takes
//! no room — and leaves a plain line on the Asset Repositories page for the rest.

use super::user_layer::{
    refused_beside_own, BuildConfirmation, ControlSocket, Layer, LayerChange, LayerRefusal,
    MutatorLayer,
};
use super::{log, own_text, repository_text, FETCH_INTERVAL};
use crate::{bounded_command_output, now_unix_ms, MAX_AUXILIARY_COMMAND_STDOUT_BYTES};
use seeddesk_asset_repositories::{
    bounded_text, configuration,
    holds::{self, Binding, HoldKind, HoldOutcome},
    installation::{
        self, owns, Installation, InstallationError, InstalledApplication, RefusedChange,
        INSTALLATION_HOLDER,
    },
    lock::{self, HeldLock, LockPurpose, Wait},
    status::{self, MAX_DETAIL_BYTES, MAX_MESSAGE_BYTES},
    Locations, RepositoryName, RepositoryTrust,
};
use seeddesk_core::desktop_protocol::{
    validate_repository_catalog, RepositoryApplication, RepositoryCatalog,
    MAX_REPOSITORY_APPLICATIONS, REPOSITORY_CATALOG_SCHEMA,
};
use seeddesk_core::repository_apps::{own_program_title, valid_repository_app_id};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs,
    io::{self, Read},
    os::{fd::AsFd, unix::fs::PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

pub const BUILD_REPORT: &str = "build";

pub const INSTALL_REPORT: &str = "install";

/// How long to wait before asking a busy broker again, one after another;
/// once they are spent, the keeper asks again on its next pass.
const BUSY_RETRIES: [Duration; 8] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
    Duration::from_secs(15),
    Duration::from_secs(15),
    Duration::from_secs(15),
    Duration::from_secs(15),
];

/// When the keeper looks again after the broker stayed busy.
pub const BUSY_LOOK: Duration = Duration::from_secs(30);

/// When the keeper looks again after another Mutator was installing.
const LOCKED_LOOK: Duration = Duration::from_secs(60);

/// How long a change the layer refused is not asked for again while nothing
/// about it changed. Asking costs the broker a copy of every executable the
/// change installs, so it is not asked on every pass.
const REFUSED_RETRY: Duration = Duration::from_secs(60 * 60);

/// The largest catalog document read: the catalog's own limits, icons
/// included, which base64 makes a third larger.
const MAX_CATALOG_DOCUMENT_BYTES: u64 = 8 * 1024 * 1024;

const COPY_TIMEOUT: Duration = Duration::from_secs(5 * 60);

const KEPT_CATALOG: &str = "catalog.json";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepositoryBuild {
    pub repository: RepositoryName,
    /// The commit built, in full: the build identity every executable
    /// answers and the catalog names.
    pub commit: String,
    /// The SeedDesk commit it was built against, which says which SeedDesk
    /// builds its apps may run on ([`made_for`]).
    pub seeddesk: String,
    pub outcome: BuildOutcome,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuildOutcome {
    /// All apps in the repo at this commit (top-level dirs with `seeddesk-app.toml`), built or not;
    /// any previously installed app omitted here was removed from the repo and is uninstalled.
    Applications {
        /// The repository catalog document describing exactly the
        /// apps that built, whose build identity is the commit; absent when
        /// none did.
        catalog: Option<PathBuf>,
        applications: BTreeMap<String, AppBuild>,
    },
    /// Nothing could be built, so which apps the repository has at the
    /// commit is not known: everything installed stays as it is.
    Failed(BuildFailure),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppBuild {
    /// Its release executable, `seeddesk-app-<id>`, answering the repository
    /// commit, and the identity of the inputs its own build job used.
    Built {
        executable: PathBuf,
        build_inputs: String,
    },
    Failed(BuildFailure),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildFailure {
    pub message: String,
    /// What the build said, bounded when it is kept.
    pub detail: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallOutcome {
    /// The layer holds everything it can; what it cannot is on the Asset Repositories
    /// page.
    Settled,
    /// SeedDesk was busy with another change, or could not be reached. The
    /// build is kept, and the guardian installs it on a later pass.
    Waiting,
}

/// Why a build was not taken. Nothing about the layer or the store changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HandoverRefusal {
    Invalid(String),
    /// The repository is not on the list, or the list cannot be read.
    NotListed(String),
    Unkept(String),
}

impl fmt::Display for HandoverRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(why) => write!(formatter, "the build cannot be installed: {why}"),
            Self::NotListed(why) => write!(formatter, "the repository is not listed: {why}"),
            Self::Unkept(why) => write!(formatter, "the build could not be kept: {why}"),
        }
    }
}

impl std::error::Error for HandoverRefusal {}

/// Copies build into store before returning; hand over repository commits in order.
pub fn hand_over(
    build: &RepositoryBuild,
    seeddesk: &Path,
    stop: &seeddesk_wait::Flag,
) -> Result<InstallOutcome, HandoverRefusal> {
    let locations =
        Locations::of_this_user().map_err(|error| HandoverRefusal::Unkept(error.to_string()))?;
    let layer = ControlSocket::of_this_session();
    let pause = |delay| pause_unless_stopped(stop, delay);
    Installer {
        locations: &locations,
        layer: &layer,
        pause: &pause,
        seeddesk: Some(seeddesk),
    }
    .hand_over(build, now_unix_ms())
}

pub fn pause_unless_stopped(stop: &seeddesk_wait::Flag, delay: Duration) -> bool {
    // A cadence that only says when to ask a busy broker again: it offers no
    // event saying the change in its way is over.
    !stop.is_raised()
        && matches!(
            seeddesk_wait::ready(
                stop.as_fd(),
                seeddesk_wait::Interest::Readable,
                &seeddesk_wait::Once::after(delay),
            ),
            Ok(false)
        )
}

// Semantic record settlements are process-local; keeper passes need no recurring
// fsync. Every failed save invalidates the settlement before any cleanup.
static SETTLED_RECORDS: std::sync::OnceLock<std::sync::Mutex<BTreeSet<PathBuf>>> =
    std::sync::OnceLock::new();
fn record_settlement(locations: &Locations, name: &RepositoryName, durable: bool) {
    let mut records = SETTLED_RECORDS
        .get_or_init(Default::default)
        .lock()
        .unwrap();
    let path = locations.installation_directory(name);
    if durable {
        records.insert(path);
    } else {
        records.remove(&path);
    }
}
fn settle_record(locations: &Locations, name: &RepositoryName, held: &HeldLock) -> io::Result<()> {
    let mut records = SETTLED_RECORDS
        .get_or_init(Default::default)
        .lock()
        .unwrap();
    let path = locations.installation_directory(name);
    if !records.contains(&path) {
        installation::settle(locations, name, held)?;
        records.insert(path);
    }
    Ok(())
}
fn write_record(
    locations: &Locations,
    name: &RepositoryName,
    record: &mut Installation,
    held: &HeldLock,
) -> io::Result<()> {
    let written = installation::write(locations, name, record, held);
    record_settlement(locations, name, written.is_ok());
    written
}

pub struct Installer<'a> {
    pub locations: &'a Locations,
    pub layer: &'a dyn MutatorLayer,
    /// Waits the given time before a busy broker is asked again; `false`
    /// when the installer is to stop instead.
    pub pause: &'a dyn Fn(Duration) -> bool,
    /// The canonical SeedDesk checkout, in whose history the installer
    /// judges which builds are made for the SeedDesk build the broker runs
    /// ([`made_for`]); with none, only a build against that very commit is.
    pub seeddesk: Option<&'a Path>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Waiting {
    Busy(String),
    Unreachable(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Settled {
    Done,
    Busy,
    Unreachable,
}

struct Repository {
    name: RepositoryName,
    listed: bool,
    /// Its trust on the list; one no longer listed counts as external.
    trust: RepositoryTrust,
    installation: Installation,
    before: Installation,
    /// Each recorded app's entry out of its kept build, by ID; an app whose
    /// kept build cannot be read has none.
    entries: BTreeMap<String, RepositoryApplication>,
    /// What the page is to say about installing it, sentence by sentence,
    /// with what SeedDesk answered.
    problems: Vec<(String, Option<String>)>,
}

impl Repository {
    fn follow(&mut self, layer: &Layer) {
        self.installation.follow(layer);
    }
}

impl Installer<'_> {
    /// Reconcile the layer with recorded installations on each keeper pass and return the max delay
    /// until the next check; skips immediately if another Mutator holds the installation lock.
    pub fn keep(&self, now_unix_ms: u64) -> Duration {
        let lock_path = lock::installation_lock(self.locations);
        match lock::acquire(&lock_path, LockPurpose::Installation, Wait::No) {
            Ok(Some(held)) => {
                let settled = self.settle(&held, now_unix_ms);
                self.confirm_made_for();
                match settled {
                    Settled::Done | Settled::Unreachable => FETCH_INTERVAL,
                    Settled::Busy => BUSY_LOOK,
                }
            }
            Ok(None) => {
                log(format!(
                    "asset_repositories_installation_busy requested={} published={}",
                    LockPurpose::Installation.as_str(),
                    own_text(&lock::published_acquisition(&lock_path).unwrap_or_default())
                ));
                LOCKED_LOOK
            }
            Err(error) => {
                log(format!(
                    "asset_repositories_lock_failed purpose={} reason={}",
                    LockPurpose::Installation.as_str(),
                    own_text(&error.to_string())
                ));
                LOCKED_LOOK
            }
        }
    }

    pub fn hand_over(
        &self,
        build: &RepositoryBuild,
        now_unix_ms: u64,
    ) -> Result<InstallOutcome, HandoverRefusal> {
        let checked = check(build)?;
        let held = lock::acquire(
            &lock::installation_lock(self.locations),
            LockPurpose::Installation,
            Wait::Yes,
        )
        .map_err(|error| HandoverRefusal::Unkept(error.to_string()))?
        .ok_or_else(|| HandoverRefusal::Unkept("the installation lock was not taken".to_owned()))?;
        let listed = configuration::read(self.locations).map_err(|error| {
            HandoverRefusal::NotListed(format!("the list cannot be used: {error}"))
        })?;
        let name = &build.repository;
        if listed.repository(name).is_none() {
            return Err(HandoverRefusal::NotListed(format!(
                "“{name}” is not on the list"
            )));
        }
        let mut recorded = match installation::read(self.locations, name) {
            Ok(recorded) => recorded.unwrap_or_default(),
            Err(InstallationError::NewerSchema(schema)) => {
                return Err(HandoverRefusal::Unkept(format!(
                    "a newer SeedDesk keeps this repository's apps (format {schema})"
                )))
            }
            Err(error @ InstallationError::TooLarge) => {
                log(format!(
                    "asset_repositories_installation_unreadable name={name} reason={}",
                    own_text(&error.to_string())
                ));
                return Err(HandoverRefusal::Unkept(format!(
                    "the installation record is unreadable: {error}; its record and kept builds were preserved"
                )));
            }
            Err(error) => {
                // What it said cannot be known any more; the next build is
                // what this repository has.
                log(format!(
                    "asset_repositories_installation_unreadable name={name} reason={}",
                    own_text(&error.to_string())
                ));
                Installation::default()
            }
        };
        let short = short_commit(&build.commit);
        let report = match &checked {
            Checked::Failed(failure) => Some((
                format!(
                    "This repository could not be built from commit {short}: {} Its installed apps stay as they are.",
                    sentence(&failure.message)
                ),
                failure.detail.clone(),
            )),
            Checked::Applications {
                catalog,
                built,
                failed,
            } => {
                let kept = match catalog {
                    Some(catalog) => {
                        Some(match keep_build(self.locations, name, catalog, built) {
                            Ok(kept) => kept,
                            Err(refusal) => {
                                if let HandoverRefusal::Invalid(why) = &refusal {
                                    report_on(
                                        self.locations,
                                        name,
                                        BUILD_REPORT,
                                        true,
                                        &format!(
                                            "Nothing from commit {short} was installed: {} \
                                             Its installed apps stay as they are.",
                                            sentence(why)
                                        ),
                                        None,
                                        now_unix_ms,
                                    );
                                }
                                return Err(refusal);
                            }
                        })
                    }
                    None => None,
                };
                let entries = catalog
                    .iter()
                    .flat_map(|catalog| &catalog.applications)
                    .map(|application| (application.id.as_str(), application))
                    .collect::<BTreeMap<_, _>>();
                for (identifier, application) in &entries {
                    let before = recorded.applications.remove(*identifier);
                    let installed_inputs = before.as_ref().and_then(|app| app.installed_inputs.clone())
                        .or_else(|| recorded.removed_inputs.remove(*identifier));
                    let installed = before
                        .as_ref()
                        .and_then(|before| before.installed.clone())
                        .or_else(|| recorded.removed.remove(*identifier));
                    recorded.applications.insert(
                        (*identifier).to_owned(),
                        InstalledApplication {
                            title: application.title.clone(),
                            build: build.commit.clone(),
                            build_inputs: Some(match &build.outcome {
                                BuildOutcome::Applications { applications, .. } => match &applications[*identifier] {
                                    AppBuild::Built { build_inputs, .. } => build_inputs.clone(),
                                    AppBuild::Failed(_) => unreachable!("the catalog contains built apps"),
                                },
                                BuildOutcome::Failed(_) => unreachable!(),
                            }),
                            installed_inputs,
                            kept: kept.clone().expect("a catalog was kept"),
                            installed,
                            offered: before.is_none_or(|before| before.offered),
                        },
                    );
                }
                let gone = recorded
                    .applications
                    .keys()
                    .filter(|identifier| {
                        !entries.contains_key(identifier.as_str())
                            && !failed.contains_key(identifier.as_str())
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                for identifier in gone {
                    if let Some(application) = recorded.applications.remove(&identifier) {
                        if let Some(installed) = application.installed {
                            if let Some(inputs) = application.installed_inputs {
                                recorded.removed_inputs.insert(identifier.clone(), inputs);
                            }
                            recorded.removed.insert(identifier, installed);
                        }
                    }
                }
                build_report(&recorded, &short, failed)
            }
        };
        write_record(self.locations, name, &mut recorded, &held)
            .map_err(|error| HandoverRefusal::Unkept(error.to_string()))?;
        collect_kept_builds(self.locations, name, &recorded);
        if let Some(made_for) =
            made_for::MadeFor::of(build, &checked, recorded.applications.keys().cloned())
        {
            // Unkept, the halves of its apps wait until the next handover.
            if let Err(error) = made_for::write(self.locations, name, &made_for) {
                log(format!(
                    "asset_repositories_made_for_unkept name={name} reason={}",
                    own_text(&error.to_string())
                ));
            }
        }
        let (message, detail) =
            report.unwrap_or_else(|| (format!("Built from commit {short}."), None));
        let failed = !matches!(&checked, Checked::Applications { failed, .. } if failed.is_empty());
        report_on(
            self.locations,
            name,
            BUILD_REPORT,
            failed,
            &message,
            detail.as_deref(),
            now_unix_ms,
        );
        log(format!(
            "asset_repositories_build_handed_over name={name} commit={} failed={failed}",
            build.commit
        ));
        let settled = self.settle(&held, now_unix_ms);
        self.confirm_made_for();
        Ok(match settled {
            Settled::Done => InstallOutcome::Settled,
            Settled::Busy | Settled::Unreachable => InstallOutcome::Waiting,
        })
    }

    fn settle(&self, held: &HeldLock, now_unix_ms: u64) -> Settled {
        let mut retries = BUSY_RETRIES.iter();
        loop {
            match self.pass(held, now_unix_ms) {
                None => return Settled::Done,
                Some(Waiting::Unreachable(detail)) => {
                    log(format!(
                        "asset_repositories_layer_unreachable reason={}",
                        own_text(&detail)
                    ));
                    return Settled::Unreachable;
                }
                Some(Waiting::Busy(detail)) => {
                    let Some(delay) = retries.next() else {
                        log(format!(
                            "asset_repositories_layer_busy reason={}",
                            own_text(&detail)
                        ));
                        return Settled::Busy;
                    };
                    if !(self.pause)(*delay) {
                        return Settled::Busy;
                    }
                }
            }
        }
    }

    fn pass(&self, held: &HeldLock, now_unix_ms: u64) -> Option<Waiting> {
        // An unreadable list changes nothing, so a typo never uninstalls.
        let listed = match configuration::read(self.locations) {
            Ok(listed) => listed,
            Err(_) => return None,
        };
        let mut repositories = self.load(&listed);
        if repositories.is_empty() {
            return None;
        }
        let mut layer = match self.layer.read() {
            Ok(layer) => layer,
            Err(LayerRefusal::Busy(detail)) => return Some(Waiting::Busy(detail)),
            Err(refusal) => {
                for repository in repositories.iter().filter(|repository| repository.listed) {
                    let waiting = repository
                        .installation
                        .applications
                        .iter()
                        .filter(|(_, application)| !installed_at_desired_build(application))
                        .map(|(identifier, _)| identifier.clone())
                        .collect::<Vec<_>>();
                    if !waiting.is_empty() {
                        report_on(
                            self.locations,
                            &repository.name,
                            INSTALL_REPORT,
                            true,
                            &format!(
                                "SeedDesk could not say which apps it has installed, so {} {} to be installed.",
                                listing(&waiting),
                                if waiting.len() == 1 { "waits" } else { "wait" }
                            ),
                            Some(refusal.detail()),
                            now_unix_ms,
                        );
                    }
                }
                return Some(Waiting::Unreachable(refusal.detail().to_owned()));
            }
        };
        for repository in &mut repositories {
            repository.follow(&layer);
        }
        let accepted = accept(&mut repositories, &layer);
        let waiting = self
            .remove_unaccepted(&mut repositories, &accepted, &mut layer)
            .or_else(|| self.install(&mut repositories, &accepted, &mut layer, now_unix_ms));
        self.finish(held, &mut repositories, waiting.is_none(), now_unix_ms);
        waiting
    }

    /// Every repository something is recorded as installed from: the listed
    /// ones in the order of the list, then the rest. A record this version
    /// cannot read is left alone, and so is its repository.
    fn load(&self, listed: &configuration::Configuration) -> Vec<Repository> {
        let recorded = installation::recorded(self.locations).unwrap_or_else(|error| {
            log(format!(
                "asset_repositories_installations_unlisted reason={}",
                own_text(&error.to_string())
            ));
            Vec::new()
        });
        let mut order = listed
            .repositories
            .iter()
            .map(|entry| entry.name.clone())
            .filter(|name| recorded.contains(name))
            .collect::<Vec<_>>();
        order.extend(
            recorded
                .iter()
                .filter(|name| listed.repository(name).is_none())
                .cloned(),
        );
        let mut repositories = Vec::new();
        for name in order {
            let installation = match installation::read(self.locations, &name) {
                Ok(installation) => installation.unwrap_or_default(),
                Err(error) => {
                    log(format!(
                        "asset_repositories_installation_unreadable name={name} reason={}",
                        own_text(&error.to_string())
                    ));
                    continue;
                }
            };
            let entries = kept_entries(self.locations, &name, &installation);
            repositories.push(Repository {
                listed: listed.repository(&name).is_some(),
                trust: listed
                    .repository(&name)
                    .map_or(RepositoryTrust::External, |entry| entry.trust),
                name,
                before: installation.clone(),
                installation,
                entries,
                problems: Vec::new(),
            });
        }
        repositories
    }

    /// Take every entry of the layer the repositories own but are not to
    /// have any more out of it, in one change, so the room and the names they
    /// held are free for what follows.
    fn remove_unaccepted(
        &self,
        repositories: &mut [Repository],
        accepted: &BTreeSet<(usize, String)>,
        layer: &mut Layer,
    ) -> Option<Waiting> {
        let mut removed = BTreeSet::new();
        for (index, repository) in repositories.iter().enumerate() {
            for (identifier, application) in &repository.installation.applications {
                if application.installed.is_some()
                    && !accepted.contains(&(index, identifier.clone()))
                {
                    removed.insert(identifier.clone());
                }
            }
            removed.extend(repository.installation.removed.keys().cloned());
        }
        if removed.is_empty() {
            return None;
        }
        let change = LayerChange {
            removed,
            ..LayerChange::default()
        };
        match self.layer.change(&change) {
            Ok(changed) => {
                log(format!(
                    "asset_repositories_applications_removed count={}",
                    change.removed.len()
                ));
                *layer = changed;
                for repository in repositories.iter_mut() {
                    repository.follow(layer);
                }
                None
            }
            Err(LayerRefusal::Busy(detail)) => Some(Waiting::Busy(detail)),
            Err(LayerRefusal::Unreachable(detail)) => Some(Waiting::Unreachable(detail)),
            Err(refusal) => {
                log(format!(
                    "asset_repositories_removal_refused reason={}",
                    own_text(refusal.detail())
                ));
                for repository in repositories
                    .iter_mut()
                    .filter(|repository| repository.listed)
                {
                    let identifiers = change
                        .removed
                        .iter()
                        .filter(|identifier| {
                            repository.installation.removed.contains_key(*identifier)
                                || repository
                                    .installation
                                    .applications
                                    .get(*identifier)
                                    .is_some_and(|application| application.installed.is_some())
                        })
                        .cloned()
                        .collect::<Vec<_>>();
                    if !identifiers.is_empty() {
                        repository.problems.push((
                            format!("SeedDesk could not take {} out.", listing(&identifiers)),
                            Some(refusal.detail().to_owned()),
                        ));
                    }
                }
                None
            }
        }
    }

    /// Install accepted apps not yet at their last good build in one change per repository and
    /// build; pre-existing layer entries of the same ID not installed by any repository are left
    /// untouched.
    fn install(
        &self,
        repositories: &mut [Repository],
        accepted: &BTreeSet<(usize, String)>,
        layer: &mut Layer,
        now_unix_ms: u64,
    ) -> Option<Waiting> {
        for index in 0..repositories.len() {
            let repository = &mut repositories[index];
            // A catalog names one repository commit; each member carries its
            // own input key. Only entries whose full identity needs replacing
            // join that commit's change, even when their keys differ.
            let mut groups = BTreeMap::<String, Vec<String>>::new();
            let mut elsewhere = Vec::new();
            for (identifier, application) in &repository.installation.applications {
                if !accepted.contains(&(index, identifier.clone()))
                    || !repository.entries.contains_key(identifier)
                {
                    continue;
                }
                match layer.get(identifier) {
                    Some(entry) if desired(application, entry, &repository.name) => {}
                    Some(entry) if !owns(application, entry) => {
                        elsewhere.push(identifier.clone());
                    }
                    _ => groups
                        .entry(application.build.clone())
                        .or_default()
                        .push(identifier.clone()),
                }
            }
            for identifier in elsewhere {
                repository.problems.push((
                    format!("{identifier} is not installed: an app with the same ID that did not come from this repository is installed, and SeedDesk leaves it as it is."),
                    None,
                ));
            }
            for (build, identifiers) in groups {
                if let Some(waiting) =
                    self.install_group(repositories, index, &build, identifiers, layer, now_unix_ms)
                {
                    return Some(waiting);
                }
            }
        }
        None
    }

    fn install_group(
        &self,
        repositories: &mut [Repository],
        index: usize,
        build: &str,
        mut identifiers: Vec<String>,
        layer: &mut Layer,
        now_unix_ms: u64,
    ) -> Option<Waiting> {
        let new = identifiers
            .iter()
            .filter(|identifier| !layer.contains_key(*identifier))
            .cloned()
            .collect::<Vec<_>>();
        let repository = &mut repositories[index];
        if layer.len() + new.len() > MAX_REPOSITORY_APPLICATIONS {
            repository.problems.push((
                format!(
                    "There is no room to install {}: SeedDesk installs at most {MAX_REPOSITORY_APPLICATIONS} apps from asset repositories, and {} are installed. Remove a repository you no longer need to make room.",
                    listing(&new),
                    layer.len()
                ),
                None,
            ));
            identifiers.retain(|identifier| !new.contains(identifier));
            if identifiers.is_empty() {
                return None;
            }
        }
        let fingerprint = fingerprint(repository, build, &identifiers, layer);
        if let Some(refused) = repository.installation.refused.get(build) {
            let recent = now_unix_ms.saturating_sub(refused.at_unix_ms)
                < u64::try_from(REFUSED_RETRY.as_millis()).unwrap_or(u64::MAX);
            if refused.change == fingerprint && recent {
                repository
                    .problems
                    .push((refused.message.clone(), refused.detail.clone()));
                return None;
            }
        }
        match holds::hold(
            self.locations,
            &repository.name,
            HoldKind::Installation,
            INSTALLATION_HOLDER,
            Binding::Durable,
            now_unix_ms,
        ) {
            Ok(HoldOutcome::Held) => {}
            Ok(HoldOutcome::NoClone) => {
                repository.problems.push((
                    format!(
                        "{} {} to be installed until this repository's clone is there again.",
                        listing(&identifiers),
                        if identifiers.len() == 1 {
                            "waits"
                        } else {
                            "wait"
                        }
                    ),
                    None,
                ));
                return None;
            }
            Err(error) => {
                repository.problems.push((
                    "SeedDesk could not keep this repository's clone for its apps.".to_owned(),
                    Some(error.to_string()),
                ));
                return None;
            }
        }
        let mut attempt = identifiers.clone();
        loop {
            let asked = self.ask(repository, build, &attempt);
            match asked {
                Ok(changed) => {
                    *layer = changed;
                    for identifier in &attempt {
                        if let Some(application) =
                            repository.installation.applications.get_mut(identifier)
                        {
                            application.installed = Some(build.to_owned());
                            application.installed_inputs = application.build_inputs.clone();
                            if let Some(entry) = layer.get(identifier) {
                                if !entry.preview_suppressed {
                                    application.offered = entry.offered;
                                }
                            }
                        }
                    }
                    log(format!(
                        "asset_repositories_applications_installed name={} build={build} count={}",
                        repository.name,
                        attempt.len()
                    ));
                    if attempt.len() == identifiers.len() {
                        repository.installation.refused.remove(build);
                    }
                    for other in repositories.iter_mut() {
                        other.follow(layer);
                    }
                    return None;
                }
                Err(LayerRefusal::Busy(detail)) => return Some(Waiting::Busy(detail)),
                Err(LayerRefusal::Unreachable(detail)) => {
                    return Some(Waiting::Unreachable(detail))
                }
                Err(LayerRefusal::BesideOwn(detail)) => {
                    let refused = refused_beside_own(&detail);
                    let messages = attempt
                        .iter()
                        .filter_map(|identifier| {
                            let why = refused.get(identifier)?;
                            Some(format!(
                                "{identifier} from this repository is not installed: {}",
                                sentence(why),
                            ))
                        })
                        .collect::<Vec<_>>();
                    let detail = bounded_text(&detail, MAX_DETAIL_BYTES);
                    log(format!(
                        "asset_repositories_installation_refused name={} build={build} reason={}",
                        repository.name,
                        repository_text(repository.trust, &detail)
                    ));
                    let message = if messages.is_empty() {
                        format!("SeedDesk could not install {}.", listing(&attempt))
                    } else {
                        messages.join(" ")
                    };
                    repository.installation.refused.insert(
                        build.to_owned(),
                        RefusedChange {
                            change: fingerprint.clone(),
                            at_unix_ms: now_unix_ms,
                            message: bounded_text(&message, MAX_MESSAGE_BYTES),
                            detail: Some(detail.clone()),
                        },
                    );
                    repository.problems.push((message, Some(detail)));
                    // The build's other apps stand beside SeedDesk's own.
                    let rest = attempt
                        .iter()
                        .filter(|identifier| !refused.contains_key(*identifier))
                        .cloned()
                        .collect::<Vec<_>>();
                    if rest.is_empty() || rest.len() == attempt.len() {
                        return None;
                    }
                    attempt = rest;
                }
                Err(refusal) => {
                    let without_new = attempt
                        .iter()
                        .filter(|identifier| layer.contains_key(*identifier))
                        .cloned()
                        .collect::<Vec<_>>();
                    let refused_ids = attempt
                        .iter()
                        .filter(|identifier| {
                            matches!(refusal, LayerRefusal::Refused(_))
                                || !without_new.contains(identifier)
                        })
                        .cloned()
                        .collect::<Vec<_>>();
                    let message = match refusal {
                        LayerRefusal::NoRoom(_) => format!(
                            "This desktop has no room for {}: it offers at most {MAX_REPOSITORY_APPLICATIONS} apps beside its own programs.",
                            listing(&refused_ids)
                        ),
                        _ => format!("SeedDesk could not install {}.", listing(&refused_ids)),
                    };
                    let detail = bounded_text(refusal.detail(), MAX_DETAIL_BYTES);
                    log(format!(
                        "asset_repositories_installation_refused name={} build={build} reason={}",
                        repository.name,
                        repository_text(repository.trust, &detail)
                    ));
                    repository.installation.refused.insert(
                        build.to_owned(),
                        RefusedChange {
                            change: fingerprint.clone(),
                            at_unix_ms: now_unix_ms,
                            message: bounded_text(&message, MAX_MESSAGE_BYTES),
                            detail: Some(detail.clone()),
                        },
                    );
                    repository.problems.push((message, Some(detail)));
                    // A desktop with no room for what is new may still take
                    // the new builds of what is already installed.
                    if matches!(refusal, LayerRefusal::NoRoom(_))
                        && !without_new.is_empty()
                        && without_new.len() < attempt.len()
                    {
                        attempt = without_new;
                        continue;
                    }
                    return None;
                }
            }
        }
    }

    fn ask(
        &self,
        repository: &Repository,
        build: &str,
        identifiers: &[String],
    ) -> Result<Layer, LayerRefusal> {
        let builds = installation::builds(self.locations, &repository.name);
        let mut applications = BTreeMap::new();
        let mut entries = Vec::new();
        for identifier in identifiers {
            let (Some(application), Some(entry)) = (
                repository.installation.applications.get(identifier),
                repository.entries.get(identifier),
            ) else {
                continue;
            };
            applications.insert(
                identifier.clone(),
                builds
                    .join(&application.kept)
                    .join(executable_name(identifier)),
            );
            let mut entry = entry.clone();
            entry.repository = Some(repository.name.as_str().to_owned());
            entries.push(entry);
        }
        let build_inputs = identifiers.iter().map(|id| {
                repository.installation.applications[id].build_inputs.clone()
                    .map(|key| (id.clone(), key))
                    .ok_or_else(|| LayerRefusal::Refused(format!("the kept build of {id} has no build-input identity; it needs a new build")))
            }).collect::<Result<_, _>>()?;
        let catalog = RepositoryCatalog {
            schema: REPOSITORY_CATALOG_SCHEMA,
            build_id: build.to_owned(),
            applications: entries,
        };
        let path = self
            .locations
            .installation_directory(&repository.name)
            .join(format!(".change-{}.json", uuid::Uuid::new_v4().simple()));
        let written = serde_json::to_vec(&catalog)
            .map_err(io::Error::other)
            .and_then(|bytes| seeddesk_atomic_file::write(&path, bytes));
        if let Err(error) = written {
            return Err(LayerRefusal::Refused(format!(
                "write the catalog of the change: {error}"
            )));
        }
        let asked = self.layer.change(&LayerChange {
            catalog: Some(path.clone()),
            build_inputs,
            applications,
            removed: BTreeSet::new(),
        });
        let _ = fs::remove_file(&path);
        asked
    }

    /// Persist changed records, retain clones only for repos still holding layer entries (releasing
    /// the rest and forgetting unlisted repos once empty), and update page install reports.
    fn finish(
        &self,
        held: &HeldLock,
        repositories: &mut [Repository],
        complete: bool,
        now_unix_ms: u64,
    ) {
        for repository in repositories.iter_mut() {
            let name = &repository.name;
            if !repository.listed && !repository.installation.holds_any() {
                match installation::forget_removed(self.locations, name, held) {
                    Ok(forgotten) => {
                        record_settlement(self.locations, name, false);
                        log(format!(
                            "asset_repositories_installation_forgotten name={name}"
                        ));
                        if let Some(error) = forgotten.hold_unreleased {
                            log(format!(
                                "asset_repositories_installation_hold_unreleased name={name} reason={}",
                                own_text(&error.to_string())
                            ));
                        }
                    }
                    Err(installation::ForgetError::Unsettled(error)) => log(format!(
                        "asset_repositories_installation_unsettled name={name} reason={}",
                        own_text(&error.to_string())
                    )),
                    Err(installation::ForgetError::Unforgotten(error)) => log(format!(
                        "asset_repositories_installation_unforgotten name={name} reason={}",
                        own_text(&error.to_string())
                    )),
                }
                continue;
            }
            repository.installation.prune_refusals();
            if repository.installation != repository.before {
                if let Err(error) =
                    write_record(self.locations, name, &mut repository.installation, held)
                {
                    log(format!(
                        "asset_repositories_installation_unwritten name={name} reason={}",
                        own_text(&error.to_string())
                    ));
                    continue;
                }
            }
            if let Err(error) = settle_record(self.locations, name, held) {
                log(format!(
                    "asset_repositories_installation_unsettled name={name} reason={}",
                    own_text(&error.to_string())
                ));
                continue;
            }
            if !repository.installation.holds_any() {
                release(self.locations, name);
            }
            if repository.listed {
                collect_kept_builds(self.locations, name, &repository.installation);
            }
            // A pass left half done says only what it found; the next one
            // says the rest.
            if repository.listed && (complete || !repository.problems.is_empty()) {
                let failed = !repository.problems.is_empty();
                let message = if failed {
                    repository
                        .problems
                        .iter()
                        .map(|(message, _)| message.as_str())
                        .collect::<Vec<_>>()
                        .join(" ")
                } else {
                    "Every app that built is installed.".to_owned()
                };
                let detail = repository
                    .problems
                    .iter()
                    .filter_map(|(_, detail)| detail.as_deref())
                    .collect::<Vec<_>>()
                    .join("\n");
                report_on(
                    self.locations,
                    name,
                    INSTALL_REPORT,
                    failed,
                    &message,
                    Some(&detail),
                    now_unix_ms,
                );
            }
        }
    }
}

/// Select accepted apps with readable kept builds in listed repo order, resolving conflicts (ID,
/// name, or file-type claim) by earlier listing; mark already-present layer builds as installed to
/// recover lost change replies.
fn accept(repositories: &mut [Repository], layer: &Layer) -> BTreeSet<(usize, String)> {
    #[derive(Default)]
    struct Claims {
        identifiers: BTreeMap<String, (usize, String)>,
        titles: BTreeMap<String, (usize, String)>,
        types: BTreeMap<String, (usize, String)>,
        extensions: BTreeMap<String, (usize, String)>,
    }
    let names = repositories
        .iter()
        .map(|repository| repository.name.clone())
        .collect::<Vec<_>>();
    let mut claims = Claims::default();
    let mut accepted = BTreeSet::new();
    for (index, repository) in repositories.iter_mut().enumerate() {
        if !repository.listed {
            continue;
        }
        let identifiers = repository
            .installation
            .applications
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        for identifier in identifiers {
            let Some(entry) = repository.entries.get(&identifier) else {
                repository.problems.push((
                    format!(
                        "The kept build of {identifier} cannot be read, so it is installed again from this repository's next build."
                    ),
                    None,
                ));
                // What the layer holds of it stays until then.
                if repository.installation.applications[&identifier]
                    .installed
                    .is_some()
                {
                    accepted.insert((index, identifier));
                }
                continue;
            };
            if entry.unlisted {
                repository.problems.push((
                    format!(
                        "{identifier} is not installed: it asks to be left out of Start, search and Open with, which only SeedDesk's own programs may do."
                    ),
                    None,
                ));
                continue;
            }
            // A row in Start with the name of one of the desktop's own
            // programs is always that program.
            if let Some(own) = std::iter::once(&entry.title)
                .chain(
                    entry
                        .locales
                        .values()
                        .filter_map(|locale| locale.title.as_ref()),
                )
                .find_map(|shown| own_program_title(shown))
            {
                repository.problems.push((
                    format!(
                        "{identifier} is not installed: SeedDesk's own program \u{201c}{own}\u{201d} has the same name, which an app from elsewhere may not take."
                    ),
                    None,
                ));
                continue;
            }
            let clash = claims
                .identifiers
                .get(&identifier)
                .map(|owner| (owner, "the same ID"))
                .or_else(|| {
                    claims
                        .titles
                        .get(&entry.title.to_lowercase())
                        .map(|owner| (owner, "the same name"))
                })
                .or_else(|| {
                    entry
                        .open_types
                        .iter()
                        .find_map(|declared| claims.types.get(declared))
                        .or_else(|| {
                            entry
                                .open_extensions
                                .iter()
                                .find_map(|declared| claims.extensions.get(declared))
                        })
                        .map(|owner| (owner, "a claim on the same kind of file"))
                });
            if let Some(((owner, owner_identifier), what)) = clash {
                let message = if *owner == index {
                    format!(
                        "{identifier} is not installed: another app of this repository, {owner_identifier}, has {what}."
                    )
                } else {
                    format!(
                        "{identifier} is not installed: {owner_identifier}, an app of “{}”, which is listed before this repository, has {what}.",
                        names[*owner]
                    )
                };
                repository.problems.push((message, None));
                continue;
            }
            let claim = (index, identifier.clone());
            claims.identifiers.insert(identifier.clone(), claim.clone());
            claims
                .titles
                .insert(entry.title.to_lowercase(), claim.clone());
            for declared in &entry.open_types {
                claims.types.insert(declared.clone(), claim.clone());
            }
            for declared in &entry.open_extensions {
                claims.extensions.insert(declared.clone(), claim.clone());
            }
            if let Some(application) = repository.installation.applications.get_mut(&identifier) {
                if let Some(held) = layer
                    .get(&identifier)
                    .filter(|held| desired(application, held, &repository.name))
                {
                    application.installed = Some(held.build_id.clone());
                    application.installed_inputs = held.build_inputs.clone();
                    if !held.preview_suppressed {
                        application.offered = held.offered;
                    }
                }
            }
            accepted.insert((index, identifier));
        }
    }
    accepted
}

/// What one change asks of which layer, so a refused change is not asked
/// for again while nothing about it changed.
fn fingerprint(
    repository: &Repository,
    build: &str,
    identifiers: &[String],
    layer: &Layer,
) -> String {
    let mut digest = Sha256::new();
    digest.update(b"seeddesk-app-repository-installation-v2\0");
    digest.update(repository.name.as_str().as_bytes());
    digest.update(b"\0");
    digest.update(build.as_bytes());
    for identifier in identifiers {
        let kept = repository
            .installation
            .applications
            .get(identifier)
            .map_or("", |application| application.kept.as_str());
        let inputs = repository
            .installation
            .applications
            .get(identifier)
            .and_then(|app| app.build_inputs.as_deref())
            .unwrap_or("");
        digest.update(format!("\0{identifier}={kept}:{inputs}").as_bytes());
    }
    digest.update(b"\0layer");
    for (identifier, entry) in layer {
        digest.update(
            format!(
                "\0{identifier}={}:{}",
                entry.build_id,
                entry.build_inputs.as_deref().unwrap_or("")
            )
            .as_bytes(),
        );
    }
    digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A handed-over build, checked whole before anything is kept.
enum Checked {
    Applications {
        catalog: Option<RepositoryCatalog>,
        built: BTreeMap<String, PathBuf>,
        failed: BTreeMap<String, BuildFailure>,
    },
    Failed(BuildFailure),
}

/// Check that `build` is one the installer can take: a full commit, valid
/// app IDs, and a catalog of exactly the built apps whose build identity is
/// that commit, with an executable for each.
fn check(build: &RepositoryBuild) -> Result<Checked, HandoverRefusal> {
    let invalid = |why: String| HandoverRefusal::Invalid(why);
    if !valid_commit(&build.commit) {
        return Err(invalid(format!("{:?} is not a full commit", build.commit)));
    }
    let (catalog, applications) = match &build.outcome {
        BuildOutcome::Failed(failure) => return Ok(Checked::Failed(failure.clone())),
        BuildOutcome::Applications {
            catalog,
            applications,
        } => (catalog, applications),
    };
    if let Some(identifier) = applications
        .keys()
        .find(|identifier| !valid_repository_app_id(identifier))
    {
        return Err(invalid(format!("{identifier:?} is not an app ID")));
    }
    let mut built = BTreeMap::new();
    let mut failed = BTreeMap::new();
    for (identifier, outcome) in applications {
        match outcome {
            AppBuild::Built {
                executable,
                build_inputs,
            } => {
                if !valid_build_inputs(build_inputs) {
                    return Err(invalid(format!(
                        "the build-input identity of {identifier:?} is not a job key"
                    )));
                }
                let regular = executable.is_absolute()
                    && fs::symlink_metadata(executable)
                        .is_ok_and(|metadata| metadata.file_type().is_file());
                if !regular {
                    return Err(invalid(format!(
                        "the executable of {identifier:?} is not an absolute path to a file"
                    )));
                }
                built.insert(identifier.clone(), executable.clone());
            }
            AppBuild::Failed(failure) => {
                failed.insert(identifier.clone(), failure.clone());
            }
        }
    }
    let catalog = match (catalog, built.is_empty()) {
        (None, true) => None,
        (None, false) => return Err(invalid("the built apps have no catalog".to_owned())),
        (Some(_), true) => {
            return Err(invalid(
                "a catalog was handed over, but no app was built".to_owned(),
            ))
        }
        (Some(path), false) => {
            let catalog = read_catalog(path).map_err(|error| invalid(format!("{error:#}")))?;
            if catalog.build_id != build.commit {
                return Err(invalid(format!(
                    "the catalog names build {:?}, not the commit {:?}",
                    catalog.build_id, build.commit
                )));
            }
            let catalogued = catalog
                .applications
                .iter()
                .map(|application| application.id.as_str())
                .collect::<BTreeSet<_>>();
            let named = built.keys().map(String::as_str).collect::<BTreeSet<_>>();
            if catalogued != named {
                return Err(invalid(format!(
                    "the catalog describes {catalogued:?}, but {named:?} were built"
                )));
            }
            Some(catalog)
        }
    };
    Ok(Checked::Applications {
        catalog,
        built,
        failed,
    })
}

fn valid_commit(commit: &str) -> bool {
    matches!(commit.len(), 40 | 64)
        && commit
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn short_commit(commit: &str) -> String {
    commit.chars().take(10).collect()
}

fn read_catalog(path: &Path) -> anyhow::Result<RepositoryCatalog> {
    use anyhow::Context as _;
    let mut bytes = Vec::new();
    fs::File::open(path)
        .with_context(|| format!("open the catalog {}", path.display()))?
        .take(MAX_CATALOG_DOCUMENT_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read the catalog {}", path.display()))?;
    anyhow::ensure!(
        bytes.len() as u64 <= MAX_CATALOG_DOCUMENT_BYTES,
        "the catalog is larger than {MAX_CATALOG_DOCUMENT_BYTES} bytes"
    );
    let catalog: RepositoryCatalog =
        serde_json::from_slice(&bytes).context("the catalog is not a repository catalog")?;
    validate_repository_catalog(&catalog).context("the catalog is not valid")?;
    Ok(catalog)
}

fn executable_name(identifier: &str) -> String {
    format!("seeddesk-app-{identifier}")
}

/// Copies executables via child process so no fd of this process writes a file the broker later
/// runs.
fn keep_build(
    locations: &Locations,
    name: &RepositoryName,
    catalog: &RepositoryCatalog,
    built: &BTreeMap<String, PathBuf>,
) -> Result<String, HandoverRefusal> {
    let mut refusal = None;
    keep_build_files(locations, name, catalog, built, &mut refusal).map_err(|error| {
        refusal
            .take()
            .unwrap_or_else(|| HandoverRefusal::Unkept(format!("{error:#}")))
    })
}

/// Why the kept copy of the executable of `identifier` is not the build
/// `build`, or nothing when its slot names it.
fn build_slot_problem(target: &Path, identifier: &str, build: &str) -> Option<String> {
    let identity = fs::File::open(target)
        .map_err(anyhow::Error::from)
        .and_then(|file| seeddesk_core::build_identity::stamped_build_id_of(&file));
    match identity {
        Ok(Some(identity)) if identity == build => None,
        Ok(Some(identity)) => Some(format!(
            "the program of {identifier:?} says it is build {identity:?}, not the commit {build:?}"
        )),
        Ok(None) => Some(format!(
            "the program of {identifier:?} does not carry the build it came from, so SeedDesk \
             cannot tell what it is; build it with SeedDesk's app recipe, which stamps it"
        )),
        Err(error) => Some(format!(
            "the build the program of {identifier:?} carries cannot be read: {error:#}"
        )),
    }
}

fn keep_build_files(
    locations: &Locations,
    name: &RepositoryName,
    catalog: &RepositoryCatalog,
    built: &BTreeMap<String, PathBuf>,
    refusal: &mut Option<HandoverRefusal>,
) -> anyhow::Result<String> {
    use anyhow::Context as _;
    let builds = installation::builds(locations, name);
    fs::create_dir_all(&builds).context("make the directory of kept builds")?;
    let kept = uuid::Uuid::new_v4().simple().to_string()[..16].to_owned();
    let staging = builds.join(format!(".{kept}"));
    fs::create_dir(&staging).context("make the directory of the new build")?;
    let made = (|| -> anyhow::Result<()> {
        for (identifier, executable) in built {
            let target = staging.join(executable_name(identifier));
            // Copies a link as a link, which the check below refuses, whatever a
            // job put at this path since the build ended.
            let mut copy = Command::new("cp");
            copy.arg("--no-dereference")
                .arg("--")
                .arg(executable)
                .arg(&target)
                .stdin(Stdio::null());
            let output = bounded_command_output(
                &mut copy,
                "Asset Repositories executable copy",
                COPY_TIMEOUT,
                MAX_AUXILIARY_COMMAND_STDOUT_BYTES,
            )?;
            anyhow::ensure!(
                output.status.success(),
                "copy the executable of {identifier:?}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
            anyhow::ensure!(
                fs::symlink_metadata(&target)?.is_file(),
                "the executable of {identifier:?} is not a regular file"
            );
            if let Some(problem) = build_slot_problem(&target, identifier, &catalog.build_id) {
                *refusal = Some(HandoverRefusal::Invalid(problem.clone()));
                anyhow::bail!(problem);
            }
            fs::set_permissions(&target, fs::Permissions::from_mode(0o755))
                .with_context(|| format!("make the executable of {identifier:?} runnable"))?;
            seeddesk_atomic_file::sync_file(&fs::File::open(&target)?, &target)
                .with_context(|| format!("flush the executable of {identifier:?}"))?;
        }
        let mut bytes = serde_json::to_vec_pretty(catalog)?;
        bytes.push(b'\n');
        let mut replacement = seeddesk_atomic_file::Replacing::create(staging.join(KEPT_CATALOG))?;
        std::io::Write::write_all(&mut replacement, &bytes)?;
        replacement
            .commit_synced()
            .context("keep the build's catalog")?;
        seeddesk_atomic_file::sync_directory(&staging).context("flush the staged build")?;
        fs::rename(&staging, builds.join(&kept)).context("put the new build in place")?;
        seeddesk_atomic_file::sync_directory_with_ancestors(&builds)
            .context("flush the published build")?;
        Ok(())
    })();
    if let Err(error) = made {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }
    Ok(kept)
}

/// Every recorded app's entry out of its kept build, by ID. An app whose
/// kept build or executable is not there, or cannot be read, has none.
fn kept_entries(
    locations: &Locations,
    name: &RepositoryName,
    recorded: &Installation,
) -> BTreeMap<String, RepositoryApplication> {
    let builds = installation::builds(locations, name);
    let mut catalogs = BTreeMap::<&str, Option<RepositoryCatalog>>::new();
    let mut entries = BTreeMap::new();
    for (identifier, application) in &recorded.applications {
        let directory = builds.join(&application.kept);
        let catalog = catalogs
            .entry(application.kept.as_str())
            .or_insert_with(|| read_catalog(&directory.join(KEPT_CATALOG)).ok());
        let entry = catalog
            .as_ref()
            .filter(|catalog| catalog.build_id == application.build)
            .and_then(|catalog| {
                catalog
                    .applications
                    .iter()
                    .find(|entry| &entry.id == identifier)
            });
        let runnable = fs::symlink_metadata(directory.join(executable_name(identifier)))
            .is_ok_and(|metadata| metadata.file_type().is_file());
        if let Some(entry) = entry.filter(|_| runnable) {
            entries.insert(identifier.clone(), entry.clone());
        }
    }
    entries
}

/// Delete every kept build of the repository called `name` that is no
/// recorded app's last good build, and whatever an interrupted handover left
/// half made. The caller holds the installation lock.
fn collect_kept_builds(locations: &Locations, name: &RepositoryName, recorded: &Installation) {
    let builds = installation::builds(locations, name);
    let Ok(entries) = fs::read_dir(&builds) else {
        return;
    };
    let kept = recorded
        .applications
        .values()
        .map(|application| application.kept.as_str())
        .collect::<BTreeSet<_>>();
    for entry in entries.flatten() {
        let leaf = entry.file_name();
        if leaf.to_str().is_some_and(|leaf| kept.contains(leaf)) {
            continue;
        }
        if let Err(error) = fs::remove_dir_all(entry.path()) {
            log(format!(
                "asset_repositories_kept_build_unremoved name={name} reason={}",
                own_text(&error.to_string())
            ));
        }
    }
}

fn build_report(
    recorded: &Installation,
    short: &str,
    failed: &BTreeMap<String, BuildFailure>,
) -> Option<(String, Option<String>)> {
    if failed.is_empty() {
        return None;
    }
    let mut sentences = Vec::new();
    let mut details = Vec::new();
    for (identifier, failure) in failed {
        let kept = recorded.applications.get(identifier);
        let stays = match kept.and_then(|application| application.installed.as_deref()) {
            Some(installed) => format!(
                "Its build from commit {} stays installed.",
                short_commit(installed)
            ),
            None => "It is not installed.".to_owned(),
        };
        sentences.push(format!(
            "{identifier} could not be built from commit {short}: {} {stays}",
            sentence(&failure.message)
        ));
        if let Some(detail) = &failure.detail {
            details.push(format!("{identifier}: {}", detail.trim()));
        }
    }
    Some((
        sentences.join(" "),
        (!details.is_empty()).then(|| details.join("\n")),
    ))
}

fn sentence(text: &str) -> String {
    let text = text.trim();
    if text.ends_with(['.', '!', '?']) {
        text.to_owned()
    } else {
        format!("{text}.")
    }
}

fn listing(identifiers: &[String]) -> String {
    match identifiers {
        [] => "nothing".to_owned(),
        [only] => only.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Let the clone of the repository called `name` go, as far as installing
/// is concerned.
fn release(locations: &Locations, name: &RepositoryName) {
    if let Err(error) = holds::release(locations, name, HoldKind::Installation, INSTALLATION_HOLDER)
    {
        log(format!(
            "asset_repositories_installation_hold_unreleased name={name} reason={}",
            own_text(&error.to_string())
        ));
    }
}

/// Say `kind` of work's last word on the repository called `name`, unless it
/// says exactly that already. A repository the status does not know yet
/// gets no report: its clone is still being made.
pub(super) fn report_on(
    locations: &Locations,
    name: &RepositoryName,
    kind: &str,
    failed: bool,
    message: &str,
    detail: Option<&str>,
    now_unix_ms: u64,
) {
    let message = bounded_text(message, MAX_MESSAGE_BYTES);
    let detail = detail
        .map(|detail| bounded_text(detail, MAX_DETAIL_BYTES))
        .filter(|detail| !detail.is_empty());
    let updated = status::update(locations, |recorded| {
        let Some(repository) = recorded.repositories.get_mut(name) else {
            return;
        };
        let same = repository.reports.get(kind).is_some_and(|report| {
            report.failed == failed && report.message == message && report.detail == detail
        });
        if !same {
            repository.report(kind, failed, &message, detail.as_deref(), now_unix_ms);
        }
    });
    if let Err(error) = updated {
        log(format!(
            "asset_repositories_status_unwritten name={name} reason={}",
            own_text(&error.to_string())
        ));
    }
}

/// The canonical SHA-256 key of an app build job.
pub(super) fn valid_build_inputs(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn desired(
    app: &InstalledApplication,
    entry: &super::user_layer::LayerEntry,
    repository: &RepositoryName,
) -> bool {
    app.build == entry.build_id
        && app.build_inputs.is_some()
        && app.build_inputs == entry.build_inputs
        && entry.repository.as_deref() == Some(repository.as_str())
}
fn installed_at_desired_build(app: &InstalledApplication) -> bool {
    app.installed.as_ref() == Some(&app.build)
        && app.build_inputs.is_some()
        && app.installed_inputs == app.build_inputs
}

mod made_for;

#[cfg(test)]
pub(super) mod tests;

//! Keeps clones on a dedicated guardian thread (clones take minutes), fetching every
//! [`FETCH_INTERVAL`] into `refs/remotes/origin/` only so landings/merges alone move checked-out
//! files. Shares store/config across checkouts via locks/status, uninstalls apps via [`installer`]
//! before retiring clones, and builds via [`builder`].

pub mod builder;
mod committed_assets;
pub mod gates;
pub mod installer;
mod lfs;
pub(crate) mod sandbox_root;
mod theme_installer;
pub mod user_layer;

/// The rules the Quarantine review card shares with the Git LFS download.
pub(crate) use lfs::{is_lfs_pointer, is_program_source, MAX_POINTER_BYTES};

use crate::{
    bounded_command_output, diagnostic_line, external_repository_text, now_unix_ms,
    BoundedCommandOutput, MAX_AUXILIARY_COMMAND_STDOUT_BYTES,
};
use installer::Installer;
use seeddesk_asset_repositories::{
    assets::{self, Source},
    capabilities::{self, CapabilityEscalation, RepositoryCapabilityDiff},
    configuration::{self, Configuration},
    credentials,
    holds::{self, RetiredRemoved, Retirement},
    local_work,
    lock::{self, LockPurpose, Wait},
    remote,
    snapshot::{self, Snapshot},
    status::{self, CandidateProfile, CloneState, HistoryRewritten, RepositoryStatus},
    Locations, RepositoryEntry, RepositoryName, RepositoryTrust,
};
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs,
    io::{self, Read},
    os::{fd::AsFd, unix::fs::DirBuilderExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    thread,
    time::Duration,
};

/// How often a clone is fetched, and how long a failed clone or fetch waits
/// before it is tried again.
pub const FETCH_INTERVAL: Duration = Duration::from_secs(10 * 60);

/// How soon to look again at a clone another program was busy with.
const BUSY_RETRY: Duration = Duration::from_secs(60);

const CLONE_TIMEOUT: Duration = Duration::from_secs(60 * 60);

const FETCH_TIMEOUT: Duration = Duration::from_secs(20 * 60);

const LOCAL_GIT_TIMEOUT: Duration = Duration::from_secs(120);

/// The git-lfs a chat's app worktree's Git names as its filter: the one
/// `PATH` finds, the way a download finds it, or a test's stand-in. `None`
/// while git-lfs is not installed.
pub(crate) fn installed_git_lfs() -> Option<std::path::PathBuf> {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(stand_in) = TEST_GIT_LFS.with(|program| program.borrow().clone()) {
        return stand_in;
    }
    lfs::find_program("git-lfs")
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_GIT_LFS: std::cell::RefCell<Option<Option<std::path::PathBuf>>> =
        const { std::cell::RefCell::new(None) };
}

/// Make this thread's [`installed_git_lfs`] answer `program` (`Some(None)`:
/// not installed), or find git-lfs again (`None`).
#[cfg(any(test, feature = "test-support"))]
pub fn git_lfs_for_test(program: Option<Option<std::path::PathBuf>>) {
    TEST_GIT_LFS.with(|stand_in| *stand_in.borrow_mut() = program);
}

/// Scratch reference where an external repository's remote branch is fetched
/// before verifying it descends from the commit SeedDesk last saw.
const FETCH_CANDIDATE_REF: &str = "refs/seeddesk/fetch-candidate";

/// Status report key recording a fail-closed capability-ratchet refusal for an
/// external repository.
pub(super) const RATCHET_REPORT: &str = "ratchet";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GitSetup {
    /// The person's own: their configuration, hooks, attributes and filters.
    /// A co-developed repository is theirs, and works as it does for them.
    Person,
    /// Runs without the person's Git setup, hooks, fsmonitor, filters, or git-lfs so unapproved
    /// repos cannot start code or contact remotes. Checkout writes raw pointer files, and placed
    /// LFS files for approved commits carry `assume-unchanged` so the clone stays clean ([`lfs`]).
    Hermetic,
}

impl GitSetup {
    pub(super) fn of(trust: RepositoryTrust) -> Self {
        if trust.is_external() {
            Self::Hermetic
        } else {
            Self::Person
        }
    }
}

const HERMETIC_GIT_SETTINGS: [&str; 4] = [
    "core.hooksPath=/dev/null",
    "core.fsmonitor=false",
    "core.attributesFile=/dev/null",
    "core.excludesFile=/dev/null",
];

/// The attributes checkout maintenance keeps in an external clone's
/// `.git/info/attributes`, which take precedence over the repository's own
/// `.gitattributes`: no end-of-line conversion, no `$Id$` expansion and no
/// working-tree encoding, so each file is checked out as exactly the bytes
/// its commit holds, the bytes the person approved. These five are every
/// attribute that changes a file's bytes at checkout apart from a filter,
/// and hermetic Git names no filter driver at all, Git LFS's included.
/// `-text` rather than `!text`, so no `core.autocrlf` in the clone's own
/// configuration brings end-of-line conversion back; `!working-tree-encoding`,
/// since Git takes a set or unset value for an encoding name and refuses it.
const CHECKOUT_ATTRIBUTES: &str = "* -text !eol !crlf !ident !working-tree-encoding\n";

/// File in an external clone's Git directory holding [`CHECKOUT_ATTRIBUTES`]
/// once its working tree was written with them in force.
const CHECKOUT_ATTRIBUTES_MARKER: &str = "seeddesk-checkout-attributes";

/// The most of a small file SeedDesk keeps in a clone's Git directory that
/// [`holds_exactly`] reads.
const MAX_KEPT_FILE_BYTES: u64 = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pass {
    /// When to look again, at the latest, if the configuration does not
    /// change meanwhile.
    pub next_look: Duration,
}

/// Reconciles clones, fetches, installations (via `installer`), and retirements at `now_unix_ms`.
/// An unreadable configuration changes nothing at all so a hand-edit typo never retires a clone or
/// uninstalls an app.
pub fn keep_clones(
    locations: &Locations,
    installer: Option<&Installer<'_>>,
    now_unix_ms: u64,
) -> Pass {
    let mut next_look = FETCH_INTERVAL;
    forget_orphan_signins(locations);
    let configuration = match configuration::read(locations) {
        Ok(configuration) => configuration,
        Err(error) => {
            log(format!(
                "asset_repositories_configuration_unreadable reason={}",
                own_text(&error.to_string())
            ));
            return Pass { next_look };
        }
    };
    for entry in &configuration.repositories {
        let look = keep(locations, entry, now_unix_ms);
        next_look = next_look.min(look);
    }
    if let Some(installer) = installer {
        next_look = next_look.min(installer.keep(now_unix_ms));
        next_look = next_look.min(theme_installer::keep(locations, now_unix_ms));
    }
    for name in unlisted(locations, &configuration) {
        let look = retire(locations, &name, now_unix_ms);
        next_look = next_look.min(look);
    }
    Pass { next_look }
}

/// Spawns the clone-keeper thread checking immediately, on config changes, and when fetches are due
/// while `stop` is unset. Nothing joins it on shutdown: in-flight clones run in child processes
/// that die with the guardian, and staging leftovers are swept by the next Mutator pass.
pub fn start_keeper(
    stop: Arc<seeddesk_wait::Flag>,
    seeddesk: PathBuf,
) -> Option<thread::JoinHandle<()>> {
    match Locations::of_this_user() {
        Ok(locations) => start_keeper_at(locations, stop, Some(seeddesk)),
        Err(error) => {
            log(format!(
                "asset_repositories_keeper_unavailable reason={}",
                own_text(&error.to_string())
            ));
            None
        }
    }
}

fn start_keeper_at(
    locations: Locations,
    stop: Arc<seeddesk_wait::Flag>,
    seeddesk: Option<PathBuf>,
) -> Option<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("mutator-asset-repositories".to_owned())
        .spawn(move || run_keeper(&locations, &stop, seeddesk.as_deref()))
        .map_err(|error| {
            log(format!(
                "asset_repositories_keeper_start_failed reason={}",
                own_text(&error.to_string())
            ));
        })
        .ok()
}

fn run_keeper(locations: &Locations, stop: &seeddesk_wait::Flag, seeddesk: Option<&Path>) {
    // Watching the directory, not the file: the configuration is replaced
    // whole, by a rename into it, and may not exist yet.
    let changes = fs::create_dir_all(locations.configuration_directory())
        .and_then(|()| seeddesk_wait::Changes::of(locations.configuration_directory()));
    let changes = match changes {
        Ok(changes) => Some(changes),
        Err(error) => {
            log(format!(
                "asset_repositories_watch_unavailable reason={}",
                own_text(&error.to_string())
            ));
            None
        }
    };
    let layer = user_layer::ControlSocket::of_this_session();
    let pause = |delay| installer::pause_unless_stopped(stop, delay);
    let installer = Installer {
        locations,
        layer: &layer,
        pause: &pause,
        seeddesk,
    };
    while !stop.is_raised() {
        let pass = keep_clones(locations, Some(&installer), now_unix_ms());
        let mut pruning = HoldsPruning::start(locations);
        let mut waited = vec![(stop.as_fd(), seeddesk_wait::Interest::Readable)];
        if let Some(changes) = &changes {
            waited.push((changes.as_fd(), seeddesk_wait::Interest::Readable));
        }
        // A cadence that only says when to look again: a fetch is due, or a
        // failed one may be tried again. Until then, the holds of processes
        // that are gone are forgotten a bounded pass at a time.
        let mut remaining = pass.next_look;
        loop {
            let pause = if pruning.unfinished() {
                remaining.min(HOLDS_PRUNING_PAUSE)
            } else {
                remaining
            };
            match seeddesk_wait::first_ready(&waited, &seeddesk_wait::Once::after(pause)) {
                Ok(Some(1)) => {
                    if let Some(changes) = &changes {
                        let _ = changes.forget();
                    }
                    break;
                }
                Ok(Some(_)) => break,
                Ok(None) => {
                    remaining = remaining.saturating_sub(pause);
                    if remaining.is_zero() || !pruning.unfinished() {
                        break;
                    }
                    pruning.pass(locations);
                }
                Err(error) => {
                    // A wait that cannot be made would turn this loop into one
                    // that never waits; the next Mutator keeps the clones instead.
                    log(format!(
                        "asset_repositories_keeper_stopped reason={}",
                        own_text(&error.to_string())
                    ));
                    return;
                }
            }
        }
    }
}

const HOLDS_PRUNING_PAUSE: Duration = Duration::from_secs(2);

/// Drains dead-process holds across bounded passes (at most [`holds::PRUNE_RECORDS_PER_PASS`]
/// records per clone per pass) so tens of thousands of stale holds clear without holding anything
/// long.
struct HoldsPruning {
    unfinished: BTreeSet<RepositoryName>,
}

impl HoldsPruning {
    fn start(locations: &Locations) -> Self {
        let mut unfinished = BTreeSet::new();
        for entry in fs::read_dir(locations.store().join(".holds"))
            .into_iter()
            .flatten()
            .flatten()
        {
            if let Some(name) = entry
                .file_name()
                .to_str()
                .and_then(|name| RepositoryName::parse(name).ok())
            {
                unfinished.insert(name);
            }
        }
        let mut pruning = Self { unfinished };
        pruning.pass(locations);
        pruning
    }

    fn unfinished(&self) -> bool {
        !self.unfinished.is_empty()
    }

    fn pass(&mut self, locations: &Locations) {
        self.unfinished.retain(|name| {
            match holds::prune_dead_process_holds(locations, name, holds::PRUNE_RECORDS_PER_PASS) {
                Ok(pruned) => {
                    if pruned.removed > 0 {
                        log(format!(
                            "asset_repositories_holds_pruned name={name} removed={}",
                            pruned.removed
                        ));
                    }
                    !pruned.reached_end
                }
                Err(error) => {
                    log(format!(
                        "asset_repositories_holds_prune_failed name={name} reason={}",
                        own_text(&error.to_string())
                    ));
                    false
                }
            }
        });
    }
}

fn unlisted(locations: &Locations, configuration: &Configuration) -> BTreeSet<RepositoryName> {
    let mut known = BTreeSet::new();
    for directory in [locations.store().to_owned(), locations.staging()] {
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let leaf = entry.file_name();
            let Some(leaf) = leaf.to_str() else {
                continue;
            };
            let name = if directory == locations.staging() {
                holds::staged_name(leaf).map(|(_, name)| name)
            } else {
                // Only a clone is ever retired: a folder somebody else put
                // in the store is left exactly where it is.
                RepositoryName::parse(leaf)
                    .ok()
                    .filter(|_| entry.path().join(".git").is_dir())
            };
            known.extend(name);
        }
    }
    if let Ok(recorded) = status::read(locations) {
        known.extend(recorded.repositories.into_keys());
    }
    // A removal record left without a clone is forgotten by retiring.
    known.extend(local_work::recorded(locations).unwrap_or_default());
    known.retain(|name| configuration.repository(name).is_none());
    known
}

fn keep(locations: &Locations, entry: &RepositoryEntry, now_unix_ms: u64) -> Duration {
    let lock_path = lock::clone_lock(locations, &entry.name);
    let held = match lock::acquire(&lock_path, LockPurpose::CloneMaintenance, Wait::No) {
        Ok(Some(held)) => held,
        Ok(None) => {
            log(format!(
                "asset_repositories_clone_busy name={} requested={} published={}",
                entry.name,
                LockPurpose::CloneMaintenance.as_str(),
                own_text(&lock::published_acquisition(&lock_path).unwrap_or_default())
            ));
            return BUSY_RETRY;
        }
        Err(error) => {
            log(format!(
                "asset_repositories_lock_failed name={} reason={}",
                entry.name,
                own_text(&error.to_string())
            ));
            return BUSY_RETRY;
        }
    };
    sweep_staging(locations, &entry.name);
    // Read under the lock: another Mutator may have just fetched it.
    let known = status::read(locations)
        .ok()
        .and_then(|recorded| recorded.repositories.get(&entry.name).cloned());
    let directory = locations.clone_directory(&entry.name);
    if let Some(look) = refused(locations, entry, &directory, now_unix_ms) {
        drop(held);
        return look;
    }
    let look = if fs::symlink_metadata(&directory).is_ok() {
        keep_existing(locations, entry, known.as_ref(), &directory, now_unix_ms)
    } else {
        make(locations, entry, known.as_ref(), now_unix_ms)
    };
    // The approved commit's large files come once it is checked out, before
    // the builder builds it; nothing else ever downloads them.
    if let Some(approved) = entry
        .approved_commit
        .as_deref()
        .filter(|_| entry.trust.is_external())
    {
        if directory.join(".git").is_dir()
            && rev_parse_commit(locations, GitSetup::Hermetic, &directory, "HEAD").as_deref()
                == Some(approved)
        {
            lfs::settle(locations, entry, &directory, approved, now_unix_ms);
        }
    } else if entry.trust.is_co_dev()
        && known
            .as_ref()
            .is_some_and(|known| known.reports.contains_key(lfs::LFS_REPORT))
    {
        record(locations, &entry.name, |status| {
            if let Some(status) = status.as_mut() {
                status.reports.remove(lfs::LFS_REPORT);
            }
        });
    }
    drop(held);
    look
}

fn due_in(known: Option<&RepositoryStatus>, url: &str, now_unix_ms: u64) -> Duration {
    let Some(known) = known.filter(|known| known.url == url) else {
        return Duration::ZERO;
    };
    let last = match known.state {
        CloneState::Ready => known.fetched_unix_ms.unwrap_or(known.updated_unix_ms),
        CloneState::CloneFailed | CloneState::FetchFailed => known.updated_unix_ms,
        CloneState::Cloning | CloneState::Retiring => return Duration::ZERO,
    };
    let interval = u64::try_from(FETCH_INTERVAL.as_millis()).unwrap_or(u64::MAX);
    Duration::from_millis(last.saturating_add(interval).saturating_sub(now_unix_ms))
}

struct Failure {
    message: String,
    detail: Option<String>,
    /// What kind of failure it is, known without reading what Git said.
    class: &'static str,
    exit: Option<i32>,
}

impl Failure {
    fn new(message: impl Into<String>, detail: Option<String>) -> Self {
        Self {
            message: message.into(),
            detail,
            class: "local",
            exit: None,
        }
    }

    fn kind(&self) -> String {
        let exit = self
            .exit
            .map_or_else(|| "none".to_owned(), |exit| exit.to_string());
        format!("class={} exit={exit}", self.class)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Checkout {
    url: String,
    branch: String,
    head: Option<String>,
    upstream: Option<String>,
}

fn make(
    locations: &Locations,
    entry: &RepositoryEntry,
    known: Option<&RepositoryStatus>,
    now_unix_ms: u64,
) -> Duration {
    if known.is_some_and(|known| known.state == CloneState::CloneFailed) {
        let wait = due_in(known, &entry.url, now_unix_ms);
        if !wait.is_zero() {
            return wait;
        }
    }
    record(locations, &entry.name, |status| {
        let mut cloning = RepositoryStatus::new(&entry.url, CloneState::Cloning, now_unix_ms);
        cloning.branch = entry.branch.clone();
        cloning.message = Some("Cloning the repository.".to_owned());
        *status = Some(cloning);
    });
    log(format!(
        "asset_repositories_clone_started name={}",
        entry.name
    ));
    let result = holds::staging_path(locations, "clone", &entry.name)
        .map_err(|error| {
            Failure::new(
                "SeedDesk could not prepare a place for the clone.",
                Some(error.to_string()),
            )
        })
        .and_then(|staging| {
            let made = clone_into(locations, entry, &staging).and_then(|checkout| {
                fs::rename(&staging, locations.clone_directory(&entry.name))
                    .map(|()| checkout)
                    .map_err(|error| {
                        Failure::new(
                            "SeedDesk could not put the clone in place.",
                            Some(error.to_string()),
                        )
                    })
            });
            if made.is_err() {
                let _ = fs::remove_dir_all(&staging);
            }
            made
        });
    match result {
        Ok(mut checkout) => {
            log(format!(
                "asset_repositories_clone_ready name={}",
                entry.name
            ));
            let directory = locations.clone_directory(&entry.name);
            let advance = advance_approved_commit(locations, entry, &directory, &mut checkout);
            let candidate_profile =
                desired_candidate_profile(locations, entry, &directory, &checkout, false, None);
            record(locations, &entry.name, |status| {
                let mut next = ready(&checkout, None, candidate_profile, now_unix_ms);
                apply_ratchet_report(
                    &mut next,
                    advance.ratchet_failure.as_deref(),
                    advance.clear_ratchet,
                    now_unix_ms,
                );
                *status = Some(next);
            });
            FETCH_INTERVAL
        }
        Err(failure) => {
            log(format!(
                "asset_repositories_clone_failed name={} {} reason={}",
                entry.name,
                failure.kind(),
                repository_text(
                    entry.trust,
                    failure.detail.as_deref().unwrap_or(&failure.message)
                )
            ));
            record(locations, &entry.name, |status| {
                let mut failed =
                    RepositoryStatus::new(&entry.url, CloneState::CloneFailed, now_unix_ms);
                failed.branch = entry.branch.clone();
                failed.set(
                    CloneState::CloneFailed,
                    Some(&failure.message),
                    failure.detail.as_deref(),
                    now_unix_ms,
                );
                *status = Some(failed);
            });
            FETCH_INTERVAL
        }
    }
}

/// Clones `entry` into `staging` without checking out first because the requested branch may differ
/// from the remote default. Empty repos stay on the requested unborn branch or the remote `HEAD`.
fn clone_into(
    locations: &Locations,
    entry: &RepositoryEntry,
    staging: &Path,
) -> Result<Checkout, Failure> {
    fs::create_dir_all(locations.staging()).map_err(|error| {
        Failure::new(
            "SeedDesk could not prepare a place for the clone.",
            Some(error.to_string()),
        )
    })?;
    let mut arguments = vec![
        OsStr::new("clone"),
        OsStr::new("--quiet"),
        OsStr::new("--no-checkout"),
    ];
    if entry.trust.is_external() {
        // An external clone starts from none of the person's templates,
        // which may hold hooks.
        arguments.push(OsStr::new("--template="));
    }
    arguments.extend([
        OsStr::new("--origin"),
        OsStr::new("origin"),
        OsStr::new("--"),
        OsStr::new(&entry.url),
        staging.as_os_str(),
    ]);
    remote_git(
        locations,
        entry,
        None,
        arguments,
        CLONE_TIMEOUT,
    )
    .map_err(|failure| {
        failure.explained(
            "The repository could not be cloned. Check its address, and that this computer can reach it and may read it.",
        )
    })?;
    let local = |failure: &str| {
        let failure = failure.to_owned();
        move |detail: String| Failure::new(failure, Some(detail))
    };
    let remote_branches = text(git(
        locations,
        GitSetup::of(entry.trust),
        Some(staging),
        [
            "for-each-ref",
            "--format=%(refname:strip=3)",
            "refs/remotes/origin/",
        ]
        .map(OsStr::new),
        LOCAL_GIT_TIMEOUT,
    ))
    .map_err(local("SeedDesk could not read the new clone."))?;
    let remote_branches: BTreeSet<_> = remote_branches
        .lines()
        .filter(|branch| !branch.is_empty() && *branch != "HEAD")
        .map(str::to_owned)
        .collect();
    let chosen = text(git(
        locations,
        GitSetup::of(entry.trust),
        Some(staging),
        ["symbolic-ref", "--quiet", "--short", "HEAD"].map(OsStr::new),
        LOCAL_GIT_TIMEOUT,
    ))
    .map_err(local("SeedDesk could not read the new clone."))?;
    let chosen = chosen.trim().to_owned();
    let target = entry.branch.clone().unwrap_or_else(|| chosen.clone());
    if remote_branches.is_empty() {
        // Nothing is committed yet: keep the clone on the unborn branch, set
        // to follow the same branch of the repository once it has one.
        if target != chosen {
            let reference = format!("refs/heads/{target}");
            succeeded(git(
                locations,
                GitSetup::of(entry.trust),
                Some(staging),
                ["symbolic-ref", "HEAD", reference.as_str()].map(OsStr::new),
                LOCAL_GIT_TIMEOUT,
            ))
            .map_err(local("SeedDesk could not set up the new clone's branch."))?;
            let _ = git(
                locations,
                GitSetup::of(entry.trust),
                Some(staging),
                [
                    "config",
                    "--remove-section",
                    format!("branch.{chosen}").as_str(),
                ]
                .map(OsStr::new),
                LOCAL_GIT_TIMEOUT,
            );
        }
        for (key, value) in [
            (format!("branch.{target}.remote"), "origin".to_owned()),
            (
                format!("branch.{target}.merge"),
                format!("refs/heads/{target}"),
            ),
        ] {
            succeeded(git(
                locations,
                GitSetup::of(entry.trust),
                Some(staging),
                ["config", key.as_str(), value.as_str()].map(OsStr::new),
                LOCAL_GIT_TIMEOUT,
            ))
            .map_err(local("SeedDesk could not set up the new clone's branch."))?;
        }
    } else {
        if !remote_branches.contains(&target) {
            return Err(Failure::new(
                format!("The repository has no branch “{target}”. Remove it and add it again with a branch it has."),
                None,
            ));
        }
        let start = format!("origin/{target}");
        succeeded(git(
            locations,
            GitSetup::of(entry.trust),
            Some(staging),
            [
                "checkout",
                "--quiet",
                "--force",
                "--track",
                "-B",
                target.as_str(),
                start.as_str(),
            ]
            .map(OsStr::new),
            LOCAL_GIT_TIMEOUT,
        ))
        .map_err(local(
            "SeedDesk could not check out the new clone's branch.",
        ))?;
        if target != chosen && !chosen.is_empty() {
            // The clone made the default branch; only the chosen one stays.
            let _ = git(
                locations,
                GitSetup::of(entry.trust),
                Some(staging),
                ["branch", "--quiet", "-D", chosen.as_str()].map(OsStr::new),
                LOCAL_GIT_TIMEOUT,
            );
        }
    }
    checkout(locations, GitSetup::of(entry.trust), staging)
        .map_err(local("SeedDesk could not read the new clone."))
}

/// Keep an existing clone of `entry`: follow a changed address, refuse one on
/// another branch than the list asks for, and fetch when that is due.
fn keep_existing(
    locations: &Locations,
    entry: &RepositoryEntry,
    known: Option<&RepositoryStatus>,
    directory: &Path,
    now_unix_ms: u64,
) -> Duration {
    let fail = |message: &str, detail: Option<String>| {
        record(locations, &entry.name, |status| {
            let mut failed = status.take().unwrap_or_else(|| {
                RepositoryStatus::new(&entry.url, CloneState::CloneFailed, now_unix_ms)
            });
            failed.url = entry.url.clone();
            failed.candidate_profile = None;
            failed.set(
                CloneState::CloneFailed,
                Some(message),
                detail.as_deref(),
                now_unix_ms,
            );
            *status = Some(failed);
        });
        FETCH_INTERVAL
    };
    let mut current = match checkout(locations, GitSetup::of(entry.trust), directory) {
        Ok(current) => current,
        Err(detail) => {
            return fail(
                "The folder kept for this repository is not a clone SeedDesk can use. Remove the repository and add it again.",
                Some(detail),
            )
        }
    };
    if let Some(branch) = entry
        .branch
        .as_ref()
        .filter(|branch| **branch != current.branch)
    {
        return fail(
            &format!(
                "This clone has the branch “{}” checked out, but the list asks for “{branch}”. Remove the repository and add it again to change its branch.",
                current.branch
            ),
            None,
        );
    }
    if current.url != entry.url {
        if let Err(detail) = succeeded(git(
            locations,
            GitSetup::of(entry.trust),
            Some(directory),
            ["remote", "set-url", "origin", entry.url.as_str()].map(OsStr::new),
            LOCAL_GIT_TIMEOUT,
        )) {
            return fail(
                "SeedDesk could not change where this clone fetches from.",
                Some(detail),
            );
        }
        current.url.clone_from(&entry.url);
    }
    if entry.trust.is_co_dev()
        && known.is_some_and(|known| {
            known.history_rewritten.is_some()
                || known.candidate_profile.is_some()
                || known
                    .reports
                    .get(RATCHET_REPORT)
                    .is_some_and(|report| report.failed)
        })
    {
        record(locations, &entry.name, |status| {
            if let Some(status) = status.as_mut() {
                if status.history_rewritten.take().is_some() && status.state == CloneState::Ready {
                    status.message = None;
                    status.detail = None;
                }
                status.candidate_profile = None;
                apply_ratchet_report(status, None, true, now_unix_ms);
            }
        });
    }
    let advance_before_fetch = advance_approved_commit(locations, entry, directory, &mut current);
    // A clone last seen ready or failing to fetch waits for its turn; one
    // just put right, or kept for a repository added again, is fetched now.
    if known.is_some_and(|known| matches!(known.state, CloneState::Ready | CloneState::FetchFailed))
    {
        let wait = due_in(known, &entry.url, now_unix_ms);
        if !wait.is_zero() {
            let history_rewritten = entry.trust.is_external()
                && known.is_some_and(|known| known.history_rewritten.is_some());
            let candidate_profile = desired_candidate_profile(
                locations,
                entry,
                directory,
                &current,
                history_rewritten,
                known.and_then(|known| known.candidate_profile.as_ref()),
            );
            let needs_status_update = advance_before_fetch.advanced
                || advance_before_fetch.ratchet_failure.is_some()
                || advance_before_fetch.clear_ratchet
                || known.is_some_and(|known| known.candidate_profile != candidate_profile);
            if needs_status_update {
                record(locations, &entry.name, |status| {
                    if let Some(status) = status.as_mut() {
                        if advance_before_fetch.advanced {
                            status.head.clone_from(&current.head);
                        }
                        status.candidate_profile = candidate_profile;
                        apply_ratchet_report(
                            status,
                            advance_before_fetch.ratchet_failure.as_deref(),
                            advance_before_fetch.clear_ratchet,
                            now_unix_ms,
                        );
                    }
                });
            }
            return wait;
        }
    }
    if advance_before_fetch.ratchet_failure.is_some() || advance_before_fetch.clear_ratchet {
        record(locations, &entry.name, |status| {
            if let Some(status) = status.as_mut() {
                if advance_before_fetch.advanced {
                    status.head.clone_from(&current.head);
                }
                apply_ratchet_report(
                    status,
                    advance_before_fetch.ratchet_failure.as_deref(),
                    advance_before_fetch.clear_ratchet,
                    now_unix_ms,
                );
            }
        });
    }
    if entry.trust.is_external() {
        return fetch_external(locations, entry, known, directory, current, now_unix_ms);
    }
    let fetched = remote_git(
        locations,
        entry,
        Some(directory),
        ["fetch", "--quiet", "--prune", "origin"].map(OsStr::new),
        FETCH_TIMEOUT,
    )
    .map_err(|failure| {
        failure.explained(
            "The last fetch failed, so this clone may be behind the repository. SeedDesk tries again in a few minutes.",
        )
    });
    let after = checkout(locations, GitSetup::of(entry.trust), directory).unwrap_or(current);
    match fetched {
        Ok(()) => {
            record(locations, &entry.name, |status| {
                let mut next = ready(&after, status.take(), None, now_unix_ms);
                apply_ratchet_report(&mut next, None, true, now_unix_ms);
                *status = Some(next);
            });
        }
        Err(failure) => {
            record_fetch_failed(locations, entry, &after, &failure, now_unix_ms, true, None);
        }
    }
    FETCH_INTERVAL
}

/// Fetches an external branch into [`FETCH_CANDIDATE_REF`], verifies it descends from the last-seen
/// commit before updating `refs/remotes/origin/<branch>`, and records a history rewrite otherwise.
fn fetch_external(
    locations: &Locations,
    entry: &RepositoryEntry,
    known: Option<&RepositoryStatus>,
    directory: &Path,
    current: Checkout,
    now_unix_ms: u64,
) -> Duration {
    let previous_seen = known
        .and_then(|known| {
            known
                .history_rewritten
                .as_ref()
                .map(|rewritten| rewritten.expected.clone())
        })
        .or_else(|| current.upstream.clone())
        .or_else(|| known.and_then(|known| known.upstream.clone()))
        .or_else(|| current.head.clone());

    let _ = git(
        locations,
        GitSetup::of(entry.trust),
        Some(directory),
        ["update-ref", "-d", FETCH_CANDIDATE_REF].map(OsStr::new),
        LOCAL_GIT_TIMEOUT,
    );
    let refspec = format!("+refs/heads/{}:{FETCH_CANDIDATE_REF}", current.branch);
    // Fetch by URL rather than remote name `origin` so Git never applies
    // `remote.origin.fetch` as an opportunistic update to
    // `refs/remotes/origin/<branch>` before history ancestry is verified.
    let fetch_result = remote_git(
        locations,
        entry,
        Some(directory),
        [
            OsStr::new("fetch"),
            OsStr::new("--quiet"),
            OsStr::new("--no-tags"),
            OsStr::new("--"),
            OsStr::new(&entry.url),
            OsStr::new(refspec.as_str()),
        ],
        FETCH_TIMEOUT,
    );
    let fetched_commit = match fetch_result {
        Ok(()) => rev_parse_commit(
            locations,
            GitSetup::of(entry.trust),
            directory,
            FETCH_CANDIDATE_REF,
        ),
        Err(failure)
            if previous_seen.is_none()
                && failure.redirect.is_none()
                && !failure.keyring_locked
                && failure.detail.contains("couldn't find remote ref") =>
        {
            // An empty or unborn remote repository has no branch ref yet.
            None
        }
        Err(failure) => {
            let failure = failure.explained(
                "The last fetch failed, so this clone may be behind the repository. SeedDesk tries again in a few minutes.",
            );
            let mut after =
                checkout(locations, GitSetup::of(entry.trust), directory).unwrap_or(current);
            if after.upstream.is_none() {
                after.upstream = previous_seen;
            }
            let history_rewritten = known.is_some_and(|known| known.history_rewritten.is_some());
            let candidate_profile = desired_candidate_profile(
                locations,
                entry,
                directory,
                &after,
                history_rewritten,
                known.and_then(|known| known.candidate_profile.as_ref()),
            );
            record_fetch_failed(
                locations,
                entry,
                &after,
                &failure,
                now_unix_ms,
                false,
                candidate_profile,
            );
            return FETCH_INTERVAL;
        }
    };

    match (previous_seen, fetched_commit) {
        (Some(expected), Some(found)) => {
            let descends = if rev_parse_commit(
                locations,
                GitSetup::of(entry.trust),
                directory,
                &expected,
            )
            .is_some()
            {
                match is_ancestor(
                    locations,
                    GitSetup::of(entry.trust),
                    directory,
                    &expected,
                    &found,
                ) {
                    Ok(descends) => descends,
                    Err(detail) => {
                        let failure = Failure::new(
                            "SeedDesk could not verify the fetched commit's history. SeedDesk tries again in a few minutes.",
                            Some(detail),
                        );
                        let mut after = checkout(locations, GitSetup::of(entry.trust), directory)
                            .unwrap_or(current);
                        if after.upstream.is_none() {
                            after.upstream = Some(expected);
                        }
                        let history_rewritten =
                            known.is_some_and(|known| known.history_rewritten.is_some());
                        let candidate_profile = desired_candidate_profile(
                            locations,
                            entry,
                            directory,
                            &after,
                            history_rewritten,
                            known.and_then(|known| known.candidate_profile.as_ref()),
                        );
                        record_fetch_failed(
                            locations,
                            entry,
                            &after,
                            &failure,
                            now_unix_ms,
                            false,
                            candidate_profile,
                        );
                        return FETCH_INTERVAL;
                    }
                }
            } else {
                // `found` and all its ancestors were just fetched; if `expected`
                // is absent from the clone, `found` does not descend from it.
                false
            };

            if !descends {
                log(format!(
                    "asset_repositories_history_rewritten name={} branch={} expected={} found={}",
                    entry.name,
                    match entry.trust {
                        RepositoryTrust::CoDev => current.branch.clone(),
                        // The repository's own `HEAD` named it, unless the
                        // person's list does.
                        RepositoryTrust::External => external_repository_text(&current.branch),
                    },
                    expected,
                    found
                ));
                let mut after =
                    checkout(locations, GitSetup::of(entry.trust), directory).unwrap_or(current);
                after.upstream = Some(expected.clone());
                record(locations, &entry.name, |status| {
                    let before = status.take();
                    let at_unix_ms = before
                        .as_ref()
                        .and_then(|before| before.history_rewritten.as_ref())
                        .filter(|prior| prior.expected == expected && prior.found == found)
                        .map_or(now_unix_ms, |prior| prior.at_unix_ms);
                    let mut next = ready(&after, before, None, now_unix_ms);
                    next.history_rewritten = Some(HistoryRewritten {
                        expected: expected.clone(),
                        found: found.clone(),
                        at_unix_ms,
                    });
                    next.message = Some(
                        "The remote branch's history was rewritten, so SeedDesk kept the previous upstream commit instead of advancing it."
                            .to_owned(),
                    );
                    *status = Some(next);
                });
                return FETCH_INTERVAL;
            }

            let upstream_ref = format!("refs/remotes/origin/{}", current.branch);
            if let Err(detail) = succeeded(git(
                locations,
                GitSetup::of(entry.trust),
                Some(directory),
                ["update-ref", upstream_ref.as_str(), found.as_str()].map(OsStr::new),
                LOCAL_GIT_TIMEOUT,
            )) {
                let failure = Failure::new(
                    "SeedDesk could not record the fetched upstream commit. SeedDesk tries again in a few minutes.",
                    Some(detail),
                );
                let mut after =
                    checkout(locations, GitSetup::of(entry.trust), directory).unwrap_or(current);
                if after.upstream.is_none() {
                    after.upstream = Some(expected);
                }
                let history_rewritten =
                    known.is_some_and(|known| known.history_rewritten.is_some());
                let candidate_profile = desired_candidate_profile(
                    locations,
                    entry,
                    directory,
                    &after,
                    history_rewritten,
                    known.and_then(|known| known.candidate_profile.as_ref()),
                );
                record_fetch_failed(
                    locations,
                    entry,
                    &after,
                    &failure,
                    now_unix_ms,
                    false,
                    candidate_profile,
                );
                return FETCH_INTERVAL;
            }
            let _ = git(
                locations,
                GitSetup::of(entry.trust),
                Some(directory),
                ["update-ref", "-d", FETCH_CANDIDATE_REF].map(OsStr::new),
                LOCAL_GIT_TIMEOUT,
            );
            let mut after =
                checkout(locations, GitSetup::of(entry.trust), directory).unwrap_or(current);
            after.upstream = Some(found);
            let advance = advance_approved_commit(locations, entry, directory, &mut after);
            let candidate_profile = desired_candidate_profile(
                locations,
                entry,
                directory,
                &after,
                false,
                known.and_then(|known| known.candidate_profile.as_ref()),
            );
            record(locations, &entry.name, |status| {
                let mut next = ready(&after, status.take(), candidate_profile, now_unix_ms);
                apply_ratchet_report(
                    &mut next,
                    advance.ratchet_failure.as_deref(),
                    advance.clear_ratchet,
                    now_unix_ms,
                );
                *status = Some(next);
            });
        }
        (None, Some(found)) => {
            let upstream_ref = format!("refs/remotes/origin/{}", current.branch);
            if let Err(detail) = succeeded(git(
                locations,
                GitSetup::of(entry.trust),
                Some(directory),
                ["update-ref", upstream_ref.as_str(), found.as_str()].map(OsStr::new),
                LOCAL_GIT_TIMEOUT,
            )) {
                let failure = Failure::new(
                    "SeedDesk could not record the fetched upstream commit. SeedDesk tries again in a few minutes.",
                    Some(detail),
                );
                let after =
                    checkout(locations, GitSetup::of(entry.trust), directory).unwrap_or(current);
                let history_rewritten =
                    known.is_some_and(|known| known.history_rewritten.is_some());
                let candidate_profile = desired_candidate_profile(
                    locations,
                    entry,
                    directory,
                    &after,
                    history_rewritten,
                    known.and_then(|known| known.candidate_profile.as_ref()),
                );
                record_fetch_failed(
                    locations,
                    entry,
                    &after,
                    &failure,
                    now_unix_ms,
                    false,
                    candidate_profile,
                );
                return FETCH_INTERVAL;
            }
            let _ = git(
                locations,
                GitSetup::of(entry.trust),
                Some(directory),
                ["update-ref", "-d", FETCH_CANDIDATE_REF].map(OsStr::new),
                LOCAL_GIT_TIMEOUT,
            );
            let mut after =
                checkout(locations, GitSetup::of(entry.trust), directory).unwrap_or(current);
            after.upstream = Some(found);
            let advance = advance_approved_commit(locations, entry, directory, &mut after);
            let candidate_profile = desired_candidate_profile(
                locations,
                entry,
                directory,
                &after,
                false,
                known.and_then(|known| known.candidate_profile.as_ref()),
            );
            record(locations, &entry.name, |status| {
                let mut next = ready(&after, status.take(), candidate_profile, now_unix_ms);
                apply_ratchet_report(
                    &mut next,
                    advance.ratchet_failure.as_deref(),
                    advance.clear_ratchet,
                    now_unix_ms,
                );
                *status = Some(next);
            });
        }
        (Some(expected), None) => {
            let failure = Failure::new(
                "The last fetch did not find a commit on the remote branch, so this clone may be behind the repository. SeedDesk tries again in a few minutes.",
                None,
            );
            let mut after =
                checkout(locations, GitSetup::of(entry.trust), directory).unwrap_or(current);
            after.upstream = Some(expected);
            let history_rewritten = known.is_some_and(|known| known.history_rewritten.is_some());
            let candidate_profile = desired_candidate_profile(
                locations,
                entry,
                directory,
                &after,
                history_rewritten,
                known.and_then(|known| known.candidate_profile.as_ref()),
            );
            record_fetch_failed(
                locations,
                entry,
                &after,
                &failure,
                now_unix_ms,
                false,
                candidate_profile,
            );
        }
        (None, None) => {
            let after =
                checkout(locations, GitSetup::of(entry.trust), directory).unwrap_or(current);
            record(locations, &entry.name, |status| {
                *status = Some(ready(&after, status.take(), None, now_unix_ms));
            });
        }
    }
    FETCH_INTERVAL
}

/// Record a failed fetch while preserving existing reports and (for external
/// repositories) any active `history_rewritten` warning.
fn record_fetch_failed(
    locations: &Locations,
    entry: &RepositoryEntry,
    after: &Checkout,
    failure: &Failure,
    now_unix_ms: u64,
    clear_history_rewritten: bool,
    candidate_profile: Option<CandidateProfile>,
) {
    log(format!(
        "asset_repositories_fetch_failed name={} {} reason={}",
        entry.name,
        failure.kind(),
        repository_text(entry.trust, failure.detail.as_deref().unwrap_or_default())
    ));
    record(locations, &entry.name, |status| {
        let mut failed = status.take().unwrap_or_else(|| {
            RepositoryStatus::new(&entry.url, CloneState::FetchFailed, now_unix_ms)
        });
        failed.url.clone_from(&after.url);
        failed.branch = Some(after.branch.clone());
        failed.head.clone_from(&after.head);
        failed.upstream.clone_from(&after.upstream);
        if clear_history_rewritten {
            failed.history_rewritten = None;
            apply_ratchet_report(&mut failed, None, true, now_unix_ms);
        }
        failed.candidate_profile = candidate_profile;
        failed.set(
            CloneState::FetchFailed,
            Some(&failure.message),
            failure.detail.as_deref(),
            now_unix_ms,
        );
        *status = Some(failed);
    });
}

/// Statically inspects an external candidate commit (`upstream`, falling back to `head`) without
/// compiling or running foreign code. Returns `None` for co-developed repos, rewritten history, or
/// empty repos.
fn desired_candidate_profile(
    locations: &Locations,
    entry: &RepositoryEntry,
    directory: &Path,
    checkout: &Checkout,
    history_rewritten: bool,
    existing: Option<&CandidateProfile>,
) -> Option<CandidateProfile> {
    if !entry.trust.is_external() || history_rewritten {
        return None;
    }
    let commit = checkout.upstream.as_deref().or(checkout.head.as_deref())?;
    if !configuration::is_valid_commit(commit) {
        return None;
    }
    if existing.is_some_and(|cached| cached.commit == commit) {
        return existing.cloned();
    }
    if !directory.join(".git").exists() {
        return None;
    }
    match committed_assets::Committed::open(locations, directory, commit)
        .and_then(|source| capabilities::inspect_repository_risk(&source))
    {
        Ok(profile) => Some(CandidateProfile {
            commit: commit.to_owned(),
            profile,
        }),
        Err(error) => {
            log(format!(
                "asset_repositories_candidate_inspection_failed name={} commit={commit} reason={}",
                entry.name,
                repository_text(entry.trust, &error)
            ));
            None
        }
    }
}

/// Fail-closed capability-ratchet check for external `commit` via [`committed_assets::Committed`]
/// without executing foreign code: refuses missing approvals, unparseable manifests, or new
/// apps/themes/capabilities. Reads list and approval together; unlisted entries return
/// [`Verified::Superseded`].
pub(super) fn verify_external_capability_approval(
    locations: &Locations,
    clone_dir: &Path,
    name: &RepositoryName,
    commit: &str,
) -> Result<Verified, String> {
    match snapshot::read_whole(locations) {
        Ok(snapshot) => {
            verify_external_capability_approval_in(snapshot, locations, clone_dir, name, commit)
        }
        Err(error) => {
            log(format!(
                "asset_repositories_snapshot_unread name={name} reason={}",
                own_text(&error.to_string())
            ));
            Ok(Verified::Superseded)
        }
    }
}

pub(super) fn verify_external_capability_approval_in(
    snapshot: Snapshot,
    locations: &Locations,
    clone_dir: &Path,
    name: &RepositoryName,
    commit: &str,
) -> Result<Verified, String> {
    if !snapshot.configuration.is_ok_and(|configuration| {
        configuration.repository(name).is_some_and(|entry| {
            entry.trust.is_external() && entry.approved_commit.as_deref() == Some(commit)
        })
    }) {
        return Ok(Verified::Superseded);
    }
    let approvals = snapshot.approvals.map_err(|error| {
        format!(
            "SeedDesk could not read the capability approvals record ({error}), so external repository “{name}” cannot proceed."
        )
    })?;
    let Some(approved) = approvals.repositories.get(name) else {
        return Err(
            "No capability approval is recorded for this external repository commit; approve it in Settings first."
                .to_owned(),
        );
    };
    let source =
        committed_assets::Committed::open(locations, clone_dir, commit).map_err(|error| {
            format!(
                "SeedDesk could not inspect commit {commit} for capability verification: {error}"
            )
        })?;
    // Run on every pass of the installer and before every build: a program
    // decides nothing here, so none is read.
    let profile =
        capabilities::inspect_repository_risk_without_modules(&source).map_err(|error| {
            format!("SeedDesk could not inspect the capabilities of commit {commit}: {error}")
        })?;
    for problem in &profile.problems {
        let is_app_manifest = source
            .kind(&problem.directory.join(assets::APP_MANIFEST))
            .map_err(|error| {
                format!(
                    "SeedDesk could not verify package “{}” at commit {commit}: {error}",
                    problem.directory.display()
                )
            })?
            .is_some();
        if is_app_manifest {
            return Err(seeddesk_asset_repositories::bounded_text(
                &format!(
                    "App manifest in “{}” could not be verified: {}",
                    problem.directory.display(),
                    problem.message
                ),
                status::MAX_MESSAGE_BYTES,
            ));
        }
    }
    let diff = capabilities::diff_repository_capabilities(
        &approved.apps,
        &approved.themes,
        Some(&approved.theme_modules),
        &profile,
    );
    if diff.requires_approval() {
        return Err(format_ratchet_refusal(&diff));
    }
    Ok(Verified::Approved)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Verified {
    /// The commit asks for no more than was approved.
    Approved,
    /// It is not the approved commit any more, so whatever was about to be
    /// done with it is left to the next look.
    Superseded,
}

fn describe_escalation(escalation: &CapabilityEscalation) -> String {
    match escalation {
        CapabilityEscalation::NetworkNoneToDomains(domains) => {
            format!("network domains: {}", domains.join(", "))
        }
        CapabilityEscalation::NetworkDomainsAdded(domains) => {
            format!("added network domains: {}", domains.join(", "))
        }
        CapabilityEscalation::NetworkDomainsToInternet
        | CapabilityEscalation::NetworkNoneToInternet => {
            "internet and local network access".to_owned()
        }
        CapabilityEscalation::BackgroundAdded => "background execution".to_owned(),
        CapabilityEscalation::NoninteractiveAdded => "no window and no Start entry".to_owned(),
        CapabilityEscalation::MidiAdded => "MIDI access".to_owned(),
        CapabilityEscalation::RecordingAdded => "sound recording".to_owned(),
        CapabilityEscalation::InspectDesktopAdded => "desktop inspection".to_owned(),
        CapabilityEscalation::ControlDesktopAdded => "desktop control".to_owned(),
        CapabilityEscalation::TrayAdded => "system tray".to_owned(),
        CapabilityEscalation::HidDeviceAdded(device) => {
            format!(
                "USB HID device {:04x}:{:04x}",
                device.vendor, device.product
            )
        }
        CapabilityEscalation::MutatorAttentionAdded => "Mutator attention".to_owned(),
        CapabilityEscalation::KeyringAdded => "system keyring access".to_owned(),
        CapabilityEscalation::AppIpcAdded(channel) => format!("app IPC: {channel}"),
        CapabilityEscalation::HostAccessAdded => "unconfined host access".to_owned(),
    }
}

fn format_ratchet_refusal(diff: &RepositoryCapabilityDiff) -> String {
    let mut parts = Vec::new();
    if !diff.added_apps.is_empty() {
        parts.push(format!("new apps: {}", diff.added_apps.join(", ")));
    }
    if !diff.added_themes.is_empty() {
        parts.push(format!("new themes: {}", diff.added_themes.join(", ")));
    }
    if !diff.escalations.is_empty() {
        let apps: Vec<String> = diff
            .escalations
            .iter()
            .map(|(app, escalations)| {
                let kinds: Vec<String> = escalations.iter().map(describe_escalation).collect();
                format!("{app} ({})", kinds.join(", "))
            })
            .collect();
        parts.push(format!("expanded capabilities: {}", apps.join("; ")));
    }
    seeddesk_asset_repositories::bounded_text(
        &format!(
            "This external repository commit requests unapproved changes ({}). Review and approve it in Settings.",
            parts.join("; ")
        ),
        status::MAX_MESSAGE_BYTES,
    )
}

fn apply_ratchet_report(
    status: &mut RepositoryStatus,
    failure: Option<&str>,
    clear: bool,
    now_unix_ms: u64,
) {
    if let Some(reason) = failure {
        let message = seeddesk_asset_repositories::bounded_text(
            &credentials::redact(reason),
            status::MAX_MESSAGE_BYTES,
        );
        let same = status.reports.get(RATCHET_REPORT).is_some_and(|report| {
            report.failed && report.message == message && report.detail.is_none()
        });
        if !same {
            status.report(RATCHET_REPORT, true, &message, None, now_unix_ms);
        }
    } else if clear
        && status
            .reports
            .get(RATCHET_REPORT)
            .is_some_and(|report| report.failed)
    {
        status.reports.remove(RATCHET_REPORT);
    }
}

pub(super) fn record_ratchet_failure(
    locations: &Locations,
    name: &RepositoryName,
    reason: &str,
    now_unix_ms: u64,
) {
    installer::report_on(
        locations,
        name,
        RATCHET_REPORT,
        true,
        reason,
        None,
        now_unix_ms,
    );
}

pub(super) fn clear_ratchet_report(locations: &Locations, name: &RepositoryName) {
    let updated = status::update(locations, |recorded| {
        if let Some(repository) = recorded.repositories.get_mut(name) {
            if repository
                .reports
                .get(RATCHET_REPORT)
                .is_some_and(|report| report.failed)
            {
                repository.reports.remove(RATCHET_REPORT);
            }
        }
    });
    if let Err(error) = updated {
        log(format!(
            "asset_repositories_status_unwritten name={name} reason={}",
            own_text(&error.to_string())
        ));
    }
}

struct AdvanceOutcome {
    advanced: bool,
    ratchet_failure: Option<String>,
    clear_ratchet: bool,
}

/// Advance an external repository's checked-out branch cleanly (fast-forward
/// only) to its explicitly approved commit when it is already present in the
/// clone and passes capability-ratchet verification.
fn advance_approved_commit(
    locations: &Locations,
    entry: &RepositoryEntry,
    directory: &Path,
    current: &mut Checkout,
) -> AdvanceOutcome {
    if !entry.trust.is_external() {
        return AdvanceOutcome {
            advanced: false,
            ratchet_failure: None,
            clear_ratchet: true,
        };
    }
    let Some(target) = entry.approved_commit.as_deref() else {
        return AdvanceOutcome {
            advanced: false,
            ratchet_failure: None,
            clear_ratchet: true,
        };
    };
    let Some(resolved) = rev_parse_commit(locations, GitSetup::of(entry.trust), directory, target)
    else {
        return AdvanceOutcome {
            advanced: false,
            ratchet_failure: None,
            clear_ratchet: false,
        };
    };
    if resolved != target {
        return AdvanceOutcome {
            advanced: false,
            ratchet_failure: None,
            clear_ratchet: false,
        };
    }
    match verify_external_capability_approval(locations, directory, &entry.name, &resolved) {
        Ok(Verified::Approved) => {}
        Ok(Verified::Superseded) => {
            return AdvanceOutcome {
                advanced: false,
                ratchet_failure: None,
                clear_ratchet: false,
            }
        }
        Err(reason) => {
            log(format!(
                "asset_repositories_approve_advance_refused name={} target={resolved} reason={}",
                entry.name,
                repository_text(entry.trust, &reason)
            ));
            return AdvanceOutcome {
                advanced: false,
                ratchet_failure: Some(reason),
                clear_ratchet: false,
            };
        }
    }
    if current.head.as_deref() == Some(target) {
        return AdvanceOutcome {
            advanced: false,
            ratchet_failure: None,
            clear_ratchet: true,
        };
    }
    // The pointer files come back before Git moves the clone: a placed large
    // file the new commit changes would otherwise stop the fast-forward.
    if let Err(detail) = lfs::unplace(locations, directory) {
        log(format!(
            "asset_repositories_approve_advance_skipped name={} target={target} reason={}",
            entry.name,
            repository_text(entry.trust, &detail)
        ));
        return AdvanceOutcome {
            advanced: false,
            ratchet_failure: None,
            clear_ratchet: true,
        };
    }
    let porcelain = match text(git(
        locations,
        GitSetup::of(entry.trust),
        Some(directory),
        [
            "--no-optional-locks",
            "status",
            "--porcelain",
            "--untracked-files=normal",
        ]
        .map(OsStr::new),
        LOCAL_GIT_TIMEOUT,
    )) {
        Ok(output) => output,
        Err(detail) => {
            log(format!(
                "asset_repositories_approve_advance_skipped name={} target={target} reason={}",
                entry.name,
                repository_text(entry.trust, &detail)
            ));
            return AdvanceOutcome {
                advanced: false,
                ratchet_failure: None,
                clear_ratchet: true,
            };
        }
    };
    if !porcelain.trim().is_empty() {
        log(format!(
            "asset_repositories_approve_advance_skipped name={} target={target} reason=\"clone has uncommitted changes\"",
            entry.name
        ));
        return AdvanceOutcome {
            advanced: false,
            ratchet_failure: None,
            clear_ratchet: true,
        };
    }
    if let Some(head) = current.head.as_deref() {
        match is_ancestor(
            locations,
            GitSetup::of(entry.trust),
            directory,
            head,
            &resolved,
        ) {
            Ok(true) => {}
            Ok(false) => {
                log(format!(
                    "asset_repositories_approve_advance_skipped name={} head={head} target={resolved} reason=\"not a fast-forward\"",
                    entry.name
                ));
                return AdvanceOutcome {
                    advanced: false,
                    ratchet_failure: None,
                    clear_ratchet: true,
                };
            }
            Err(detail) => {
                log(format!(
                    "asset_repositories_approve_advance_skipped name={} target={resolved} reason={}",
                    entry.name,
                    repository_text(entry.trust, &detail)
                ));
                return AdvanceOutcome {
                    advanced: false,
                    ratchet_failure: None,
                    clear_ratchet: true,
                };
            }
        }
        if let Err(detail) = succeeded(git(
            locations,
            GitSetup::of(entry.trust),
            Some(directory),
            ["merge", "--ff-only", "--quiet", resolved.as_str()].map(OsStr::new),
            LOCAL_GIT_TIMEOUT,
        )) {
            log(format!(
                "asset_repositories_approve_advance_failed name={} target={resolved} reason={}",
                entry.name,
                repository_text(entry.trust, &detail)
            ));
            return AdvanceOutcome {
                advanced: false,
                ratchet_failure: None,
                clear_ratchet: true,
            };
        }
    } else if let Err(detail) = succeeded(git(
        locations,
        GitSetup::of(entry.trust),
        Some(directory),
        [
            "checkout",
            "--quiet",
            "-B",
            current.branch.as_str(),
            resolved.as_str(),
        ]
        .map(OsStr::new),
        LOCAL_GIT_TIMEOUT,
    )) {
        log(format!(
            "asset_repositories_approve_advance_failed name={} target={resolved} reason={}",
            entry.name,
            repository_text(entry.trust, &detail)
        ));
        return AdvanceOutcome {
            advanced: false,
            ratchet_failure: None,
            clear_ratchet: true,
        };
    }
    if rev_parse_commit(locations, GitSetup::of(entry.trust), directory, "HEAD").as_deref()
        != Some(resolved.as_str())
    {
        return AdvanceOutcome {
            advanced: false,
            ratchet_failure: None,
            clear_ratchet: true,
        };
    }
    log(format!(
        "asset_repositories_approved_commit_advanced name={} commit={resolved}",
        entry.name
    ));
    current.head = Some(resolved);
    AdvanceOutcome {
        advanced: true,
        ratchet_failure: None,
        clear_ratchet: true,
    }
}

fn is_ancestor(
    locations: &Locations,
    setup: GitSetup,
    directory: &Path,
    ancestor: &str,
    descendant: &str,
) -> Result<bool, String> {
    let output = git(
        locations,
        setup,
        Some(directory),
        ["merge-base", "--is-ancestor", ancestor, descendant].map(OsStr::new),
        LOCAL_GIT_TIMEOUT,
    )
    .map_err(|error| error.to_string())?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => {
            let stderr =
                credentials::redact(String::from_utf8_lossy(&output.stderr).trim()).into_owned();
            Err(if stderr.is_empty() {
                format!("git exited with {}", output.status)
            } else {
                stderr
            })
        }
    }
}

fn rev_parse_commit(
    locations: &Locations,
    setup: GitSetup,
    directory: &Path,
    reference: &str,
) -> Option<String> {
    text(git(
        locations,
        setup,
        Some(directory),
        [
            "rev-parse",
            "--quiet",
            "--verify",
            format!("{reference}^{{commit}}").as_str(),
        ]
        .map(OsStr::new),
        LOCAL_GIT_TIMEOUT,
    ))
    .ok()
    .map(|commit| commit.trim().to_owned())
    .filter(|commit| !commit.is_empty())
}

/// The status of a clone that was just made or fetched, keeping what later
/// work reported about it.
fn ready(
    checkout: &Checkout,
    before: Option<RepositoryStatus>,
    candidate_profile: Option<CandidateProfile>,
    now_unix_ms: u64,
) -> RepositoryStatus {
    let mut status = RepositoryStatus::new(&checkout.url, CloneState::Ready, now_unix_ms);
    if let Some(before) = before {
        status.reports = before.reports;
    }
    status.branch = Some(checkout.branch.clone());
    status.head.clone_from(&checkout.head);
    status.upstream.clone_from(&checkout.upstream);
    status.fetched_unix_ms = Some(now_unix_ms);
    status.candidate_profile = candidate_profile;
    status
}

fn retire(locations: &Locations, name: &RepositoryName, now_unix_ms: u64) -> Duration {
    let lock_path = lock::clone_lock(locations, name);
    let held = match lock::acquire(&lock_path, LockPurpose::CloneMaintenance, Wait::No) {
        Ok(Some(held)) => held,
        Ok(None) => return BUSY_RETRY,
        Err(error) => {
            log(format!(
                "asset_repositories_lock_failed name={name} reason={}",
                own_text(&error.to_string())
            ));
            return BUSY_RETRY;
        }
    };
    sweep_staging(locations, name);
    let look = match holds::retire_removed(locations, name, &held) {
        Ok(RetiredRemoved {
            retirement: Retirement::Retired(retired),
            status,
            signin,
        }) => {
            log(format!("asset_repositories_clone_retired name={name}"));
            log_forgetting(name, status, signin);
            if let Err(error) = fs::remove_dir_all(&retired) {
                // Swept by the next pass that holds this name's lock.
                log(format!(
                    "asset_repositories_retired_clone_kept name={name} reason={}",
                    own_text(&error.to_string())
                ));
            }
            FETCH_INTERVAL
        }
        Ok(RetiredRemoved {
            retirement: Retirement::Absent,
            status,
            signin,
        }) => {
            log_forgetting(name, status, signin);
            FETCH_INTERVAL
        }
        Ok(RetiredRemoved {
            retirement: Retirement::Held(holds),
            ..
        }) => {
            let message = if holds == 1 {
                "Removed from the list. Its clone is kept while one thing still uses it.".to_owned()
            } else {
                format!(
                    "Removed from the list. Its clone is kept while {holds} things still use it."
                )
            };
            keep_retiring(locations, name, Some(&message), now_unix_ms);
            FETCH_INTERVAL
        }
        Ok(RetiredRemoved {
            retirement: Retirement::Unconfirmed(commits),
            ..
        }) => {
            log(format!(
                "asset_repositories_clone_kept_for_local_work name={name} commits={commits}"
            ));
            // The removal record says how many commits keep it, and Settings
            // says so in the person's language beside the press that
            // confirms deleting them.
            keep_retiring(locations, name, None, now_unix_ms);
            FETCH_INTERVAL
        }
        Err(error) => {
            log(format!(
                "asset_repositories_retire_failed name={name} reason={}",
                own_text(&error.to_string())
            ));
            FETCH_INTERVAL
        }
    };
    drop(held);
    look
}

fn keep_retiring(
    locations: &Locations,
    name: &RepositoryName,
    message: Option<&str>,
    now_unix_ms: u64,
) {
    let url = checkout(
        locations,
        GitSetup::Hermetic,
        &locations.clone_directory(name),
    )
    .map(|checkout| checkout.url)
    .unwrap_or_default();
    record(locations, name, |status| {
        let mut kept = status
            .take()
            .unwrap_or_else(|| RepositoryStatus::new(&url, CloneState::Retiring, now_unix_ms));
        if kept.state != CloneState::Retiring || kept.message.as_deref() != message {
            kept.set(CloneState::Retiring, message, None, now_unix_ms);
        }
        *status = Some(kept);
    });
}

/// Refuses repos with disallowed addresses ([`remote::check_address`]) or inline sign-ins (in entry
/// or clone `.git/config`) so credentials never appear on a command line or in Git's hands. Stays
/// refused until removed and re-added with the sign-in kept apart.
fn refused(
    locations: &Locations,
    entry: &RepositoryEntry,
    directory: &Path,
    now_unix_ms: u64,
) -> Option<Duration> {
    let message = if let Err(refusal) = remote::check_address(&entry.url) {
        log(format!(
            "asset_repositories_address_refused name={} reason={}",
            entry.name,
            own_text(&refusal.to_string())
        ));
        format!("SeedDesk does not reach this repository at its saved address. {refusal} To use another address, remove the repository and add it again.")
    } else if credentials::holds_signin(&entry.url) || origin_holds_signin(locations, directory) {
        log(format!(
            "asset_repositories_signin_in_address_refused name={}",
            entry.name
        ));
        SIGNIN_IN_ADDRESS.to_owned()
    } else {
        return None;
    };
    let message = message.as_str();
    let listed = credentials::redact(&entry.url);
    let state = if fs::symlink_metadata(directory).is_ok() {
        CloneState::FetchFailed
    } else {
        CloneState::CloneFailed
    };
    record(locations, &entry.name, |status| {
        let mut paused = status
            .take()
            .unwrap_or_else(|| RepositoryStatus::new(&listed, state, now_unix_ms));
        paused.url = listed.into_owned();
        paused.branch = paused.branch.take().or_else(|| entry.branch.clone());
        if paused.state != state || paused.message.as_deref() != Some(message) {
            paused.set(state, Some(message), None, now_unix_ms);
        }
        *status = Some(paused);
    });
    Some(FETCH_INTERVAL)
}

const SIGNIN_IN_ADDRESS: &str = "SeedDesk does not reach this repository, because its saved address or the address in SeedDesk's copy of it holds a sign-in. To use it, remove the repository and add it again: SeedDesk then keeps the sign-in apart, in its private sign-in file.";

const MAX_GIT_CONFIG_BYTES: u64 = 1024 * 1024;

/// The keys of a clone's own Git configuration whose addresses Git reaches
/// its remote with, for fetching and for pushing: exactly what [`refused`]
/// checks.
const ORIGIN_KEYS: [&str; 2] = ["remote.origin.url", "remote.origin.pushurl"];

/// Checks whether `clone` configures any origin URL with userinfo (even empty), pre-scanning
/// `.git/config` so `git` starts only when needed. Fails closed: an unreadable Git configuration
/// counts as holding a sign-in.
fn origin_holds_signin(locations: &Locations, clone: &Path) -> bool {
    if !configuration_file_holds_signin(clone) {
        return false;
    }
    origin_addresses(locations, clone).map_or(true, |keys| {
        keys.iter().any(|(_, addresses)| {
            addresses
                .iter()
                .any(|address| credentials::holds_signin(address))
        })
    })
}

/// Whether `clone`'s Git configuration file names any HTTP or HTTPS address
/// with userinfo in it.
fn configuration_file_holds_signin(clone: &Path) -> bool {
    let Ok(file) = fs::File::open(clone.join(".git").join("config")) else {
        return false;
    };
    let mut bytes = Vec::new();
    if file
        .take(MAX_GIT_CONFIG_BYTES)
        .read_to_end(&mut bytes)
        .is_err()
    {
        return false;
    }
    credentials::holds_signin(&String::from_utf8_lossy(&bytes))
}

fn origin_addresses(
    locations: &Locations,
    clone: &Path,
) -> Result<Vec<(&'static str, Vec<String>)>, String> {
    ORIGIN_KEYS
        .into_iter()
        .map(|key| {
            let output = git(
                locations,
                GitSetup::Hermetic,
                Some(clone),
                ["config", "--local", "--get-all", key].map(OsStr::new),
                LOCAL_GIT_TIMEOUT,
            )
            .map_err(|error| error.to_string())?;
            // Git answers 1 for a key that is not set.
            if output.status.code() == Some(1) {
                return Ok((key, Vec::new()));
            }
            let addresses = text(Ok(output))?;
            Ok((key, addresses.lines().map(str::to_owned).collect()))
        })
        .collect()
}

fn log_forgetting(
    name: &RepositoryName,
    status: Result<(), status::StatusError>,
    signin: Result<(), credentials::KeepError>,
) {
    if let Err(error) = status {
        log(format!(
            "asset_repositories_status_unwritten name={name} reason={}",
            own_text(&error.to_string())
        ));
    }
    if let Err(error) = signin {
        log(format!(
            "asset_repositories_signin_unforgotten name={name} reason={}",
            own_text(&credentials::redact(&error.to_string()))
        ));
    }
}

/// Forget every sign-in nothing names any more ([`credentials::forget_orphans`]):
/// an add whose list was never written leaves one no retirement sees.
fn forget_orphan_signins(locations: &Locations) {
    match credentials::forget_orphans(locations) {
        Ok(()) => {}
        // Reported by the pass that reads the list next, which changes
        // nothing either.
        Err(credentials::KeepError::Configuration(_)) => {}
        Err(error) => log(format!(
            "asset_repositories_signins_unforgotten reason={}",
            own_text(&credentials::redact(&error.to_string()))
        )),
    }
}

/// Deletes unfinished or retired staging leftovers for `name`. Safe because the caller holds
/// `name`'s maintenance lock, which whoever created those leftovers also held.
fn sweep_staging(locations: &Locations, name: &RepositoryName) {
    let Ok(entries) = fs::read_dir(locations.staging()) else {
        return;
    };
    for entry in entries.flatten() {
        let leaf = entry.file_name();
        if leaf
            .to_str()
            .and_then(holds::staged_name)
            .is_some_and(|(_, staged)| &staged == name)
        {
            let _ = remove_tree(&entry.path());
        }
    }
}

/// Change `name`'s entry in the status file; `None` removes it. A status a
/// newer SeedDesk wrote is left alone.
fn record(
    locations: &Locations,
    name: &RepositoryName,
    change: impl FnOnce(&mut Option<RepositoryStatus>),
) {
    let updated = status::update(locations, |recorded| {
        let mut entry = recorded.repositories.remove(name);
        change(&mut entry);
        if let Some(entry) = entry {
            recorded.repositories.insert(name.clone(), entry);
        }
    });
    if let Err(error) = updated {
        log(format!(
            "asset_repositories_status_unwritten name={name} reason={}",
            own_text(&error.to_string())
        ));
    }
}

fn checkout(locations: &Locations, setup: GitSetup, directory: &Path) -> Result<Checkout, String> {
    let top = text(git(
        locations,
        setup,
        Some(directory),
        ["rev-parse", "--path-format=absolute", "--show-toplevel"].map(OsStr::new),
        LOCAL_GIT_TIMEOUT,
    ))?;
    let expected = fs::canonicalize(directory).map_err(|error| error.to_string())?;
    if Path::new(top.trim()) != expected {
        return Err(format!(
            "{} is not the top of a Git work tree",
            directory.display()
        ));
    }
    let url = text(git(
        locations,
        setup,
        Some(directory),
        ["remote", "get-url", "origin"].map(OsStr::new),
        LOCAL_GIT_TIMEOUT,
    ))?;
    let branch = text(git(
        locations,
        setup,
        Some(directory),
        ["symbolic-ref", "--quiet", "--short", "HEAD"].map(OsStr::new),
        LOCAL_GIT_TIMEOUT,
    ))
    .map_err(|detail| format!("the clone has no branch checked out ({detail})"))?;
    let branch = branch.trim().to_owned();
    Ok(Checkout {
        url: url.trim().to_owned(),
        head: rev_parse_commit(locations, setup, directory, "HEAD"),
        upstream: rev_parse_commit(
            locations,
            setup,
            directory,
            &format!("refs/remotes/origin/{branch}"),
        ),
        branch,
    })
}

/// Runs local Git non-interactively (never prompts; remote ops use [`remote_git`]) and stops upward
/// `.git` discovery so a home-directory repo is never mistaken for a clone. [`GitSetup::Person`]
/// keeps user config/credentials/SSH; [`GitSetup::Hermetic`] disables all user config, hooks,
/// attributes, and filters.
fn git<'a>(
    locations: &Locations,
    setup: GitSetup,
    directory: Option<&Path>,
    arguments: impl IntoIterator<Item = &'a OsStr>,
    timeout: Duration,
) -> io::Result<BoundedCommandOutput> {
    if let Some(directory) = directory {
        keep_checkout_attributes(locations, setup, directory)?;
    }
    run_git(git_command(locations, setup, directory, arguments), timeout)
}

/// A new clone can lack these directories. Never follow a link in their place.
fn clone_folder_present(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
        Ok(metadata) if metadata.is_dir() => Ok(true),
        Ok(_) => Err(io::Error::other(format!(
            "{} is not a folder",
            path.display()
        ))),
    }
}

/// Enforces [`CHECKOUT_ATTRIBUTES`] in `.git/info/attributes` for [`GitSetup::Hermetic`] clones
/// (removing them without touching files for `Person`; [`committed_assets`] bypasses this). On
/// change or missing [`CHECKOUT_ATTRIBUTES_MARKER`], forgets LFS placement
/// ([`lfs::forget_placement`]) and re-checks out `HEAD` with a fresh index so Git compares bytes
/// rather than timestamps.
fn keep_checkout_attributes(
    locations: &Locations,
    setup: GitSetup,
    directory: &Path,
) -> io::Result<()> {
    let git_directory = directory.join(".git");
    if !clone_folder_present(&git_directory)? {
        return Ok(());
    }
    let info = git_directory.join("info");
    let attributes = info.join("attributes");
    let marker = git_directory.join(CHECKOUT_ATTRIBUTES_MARKER);
    if setup == GitSetup::Person {
        match fs::symlink_metadata(&marker) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error),
            Ok(_) => {}
        }
        if clone_folder_present(&info)? && holds_exactly(&attributes, CHECKOUT_ATTRIBUTES) {
            remove_if_present(&attributes)?;
        }
        return remove_if_present(&marker);
    }
    // An external clone is made from no template, so it has no `info`.
    if !clone_folder_present(&info)? {
        fs::DirBuilder::new().mode(0o755).create(&info)?;
    }
    let changed = !holds_exactly(&attributes, CHECKOUT_ATTRIBUTES);
    if changed {
        write_exactly(&attributes, CHECKOUT_ATTRIBUTES)?;
    }
    if !changed && holds_exactly(&marker, CHECKOUT_ATTRIBUTES) {
        return Ok(());
    }
    if write_checkout_again(locations, directory)? {
        log(format!(
            "asset_repositories_checkout_rewritten clone={}",
            own_text(&directory.file_name().unwrap_or_default().to_string_lossy())
        ));
    }
    write_exactly(&marker, CHECKOUT_ATTRIBUTES)
}

/// Uses a fresh index so Git compares file bytes rather than stat timestamps; forgets LFS placement
/// records before files.
pub(super) fn write_checkout_again(locations: &Locations, directory: &Path) -> io::Result<bool> {
    let local = |arguments: &[&str]| {
        run_git(
            git_command(
                locations,
                GitSetup::Hermetic,
                Some(directory),
                arguments.iter().map(OsStr::new),
            ),
            LOCAL_GIT_TIMEOUT,
        )
    };
    let checked_out = directory.join(".git").join("index").exists()
        && local(&["rev-parse", "--quiet", "--verify", "HEAD^{commit}"])?
            .status
            .success();
    if !checked_out {
        return Ok(false);
    }
    lfs::forget_placement(directory)?;
    for arguments in [
        &["read-tree", "HEAD"][..],
        &["checkout-index", "--all", "--force"],
        &["update-index", "-q", "--refresh"],
    ] {
        succeeded(local(arguments)).map_err(io::Error::other)?;
    }
    Ok(true)
}

/// Delete the folder at `path` and everything in it, following no link;
/// folders inside it whose mode keeps their entries from being removed are
/// made owner-writable first.
fn remove_tree(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Ok(()) => return Ok(()),
        Err(_) => {}
    }
    let mut folders = vec![path.to_owned()];
    while let Some(folder) = folders.pop() {
        if !fs::symlink_metadata(&folder).is_ok_and(|metadata| metadata.is_dir()) {
            continue;
        }
        let _ = fs::set_permissions(&folder, fs::Permissions::from_mode(0o700));
        if let Ok(entries) = fs::read_dir(&folder) {
            folders.extend(entries.flatten().map(|entry| entry.path()));
        }
    }
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Whether `path` is a file, not a link, holding exactly `expected`.
fn holds_exactly(path: &Path, expected: &str) -> bool {
    use std::os::unix::fs::OpenOptionsExt as _;
    let Ok(file) = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    else {
        return false;
    };
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return false;
    }
    let mut bytes = Vec::new();
    file.take(MAX_KEPT_FILE_BYTES)
        .read_to_end(&mut bytes)
        .is_ok()
        && bytes == expected.as_bytes()
}

/// Put a file holding `contents` at `path`, replacing whatever stands at the
/// name, a symbolic link included, rather than writing through it.
fn write_exactly(path: &Path, contents: &str) -> io::Result<()> {
    use std::io::Write as _;
    let mut replacing = seeddesk_atomic_file::Replacing::create_exact(path)?;
    replacing.write_all(contents.as_bytes())?;
    replacing.commit()
}

fn remove_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

struct RemoteFailure {
    detail: String,
    exit: Option<i32>,
    /// The address the server redirected Git to, which Git did not follow.
    redirect: Option<String>,
    /// External credential helpers were skipped because the login keyring was
    /// locked, so a private repository could not sign in.
    keyring_locked: bool,
}

impl RemoteFailure {
    /// Formats `Failure` for the Settings page, prioritizing server redirects and locked login
    /// keyrings (where external credential helpers are intentionally skipped to avoid headless
    /// keyring prompts) over `message`.
    fn explained(self, message: &str) -> Failure {
        let (class, message) = if let Some(redirect) = self.redirect.as_deref() {
            ("redirect", remote::redirect_message(redirect))
        } else if self.keyring_locked {
            ("keyring_locked", "SeedDesk could not sign in to this repository because your login keyring is locked. Unlock the login keyring in Settings or unlock your screen with your password, and SeedDesk will try again in a few minutes.".to_owned())
        } else if self.exit.is_none() {
            ("no_exit", message.to_owned())
        } else {
            ("git_failed", message.to_owned())
        };
        Failure {
            class,
            exit: self.exit,
            ..Failure::new(message, Some(self.detail))
        }
    }
}

/// [`git`] for a command that reaches `entry`'s remote, held to the
/// transports SeedDesk allows and following no redirect
/// ([`remote::git_environment_with_helpers`]), with the sign-in SeedDesk keeps
/// for it, when it keeps one, handed over by this program as Git's only
/// credential helper. When SeedDesk keeps no sign-in for an HTTPS repository
/// and the login Secret Service collection is locked, external credential
/// helpers are suppressed so background fetches never trigger headless
/// `gcr-prompter` calls that exhaust `gnome-keyring-daemon` descriptors.
fn remote_git<'a>(
    locations: &Locations,
    entry: &RepositoryEntry,
    directory: Option<&Path>,
    arguments: impl IntoIterator<Item = &'a OsStr>,
    timeout: Duration,
) -> Result<(), RemoteFailure> {
    let suppress_external = entry.url.starts_with("https://")
        && crate::accounts::gemini_keyring::default_keyring_collection_locked();
    remote_git_with_external_helpers(
        locations,
        entry,
        directory,
        arguments,
        timeout,
        if suppress_external {
            remote::ExternalCredentialHelpers::Suppress
        } else {
            remote::ExternalCredentialHelpers::Allow
        },
    )
}

fn remote_git_with_external_helpers<'a>(
    locations: &Locations,
    entry: &RepositoryEntry,
    directory: Option<&Path>,
    arguments: impl IntoIterator<Item = &'a OsStr>,
    timeout: Duration,
    external_helpers: remote::ExternalCredentialHelpers,
) -> Result<(), RemoteFailure> {
    let name = &entry.name;
    // Clone and fetch keep the person's credential helpers and SSH settings,
    // which a private repository needs, but never start a hook of theirs
    // for an external repository.
    let mut command = git_command(locations, GitSetup::Person, directory, []);
    if entry.trust.is_external() {
        command.args(["-c", "core.hooksPath=/dev/null"]);
    }
    command.args(arguments);
    let helper = std::env::current_exe()
        .map_err(|error| {
            log(format!(
                "asset_repositories_credential_helper_unavailable name={name} reason={}",
                own_text(&error.to_string())
            ));
        })
        .ok();
    let trace = remote::Trace::create()
        .map_err(|error| {
            log(format!(
                "asset_repositories_git_trace_unavailable name={name} reason={}",
                own_text(&error.to_string())
            ));
        })
        .ok();
    let environment = remote::git_environment_with_helpers(
        locations,
        helper.as_deref().map(|helper| (name, helper)),
        trace.as_ref().map(remote::Trace::path),
        external_helpers,
    );
    let keyring_locked = external_helpers == remote::ExternalCredentialHelpers::Suppress
        && !environment
            .iter()
            .any(|(key, _)| key == credentials::CREDENTIALS_VARIABLE);
    if keyring_locked {
        log(format!(
            "asset_repositories_external_helpers_suppressed_keyring_locked name={name}"
        ));
    }
    command.envs(environment);
    let output = run_git(command, timeout);
    let exit = output.as_ref().ok().and_then(|output| output.status.code());
    succeeded(output).map_err(|detail| RemoteFailure {
        detail,
        exit,
        redirect: trace.and_then(|trace| trace.redirect(&entry.url)),
        keyring_locked,
    })
}

fn git_command<'a>(
    locations: &Locations,
    setup: GitSetup,
    directory: Option<&Path>,
    arguments: impl IntoIterator<Item = &'a OsStr>,
) -> Command {
    let mut command = Command::new("git");
    if let Some(directory) = directory {
        command.arg("-C").arg(directory);
    }
    if setup == GitSetup::Hermetic {
        for setting in HERMETIC_GIT_SETTINGS {
            command.args(["-c", setting]);
        }
        command
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_LFS_SKIP_SMUDGE", "1");
        // Settings handed down through the environment are the person's too.
        for inherited in [
            "GIT_CONFIG_SYSTEM",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_PARAMETERS",
        ] {
            command.env_remove(inherited);
        }
    }
    command.args(arguments);
    quiet_git_environment(&mut command, locations);
    command
}

/// What every Git command SeedDesk runs on a clone gets, whoever's setup it
/// uses: no prompt of any kind, no repository found above the store, and
/// none of the repository locations a caller's environment may name.
fn quiet_git_environment(command: &mut Command, locations: &Locations) {
    command
        .stdin(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "")
        .env("SSH_ASKPASS_REQUIRE", "never")
        .env("GIT_CEILING_DIRECTORIES", locations.store())
        .env("LC_ALL", "C");
    for inherited in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
    ] {
        command.env_remove(inherited);
    }
}

fn run_git(mut command: Command, timeout: Duration) -> io::Result<BoundedCommandOutput> {
    bounded_command_output(
        &mut command,
        "Asset Repositories Git command",
        timeout,
        MAX_AUXILIARY_COMMAND_STDOUT_BYTES,
    )
    .map_err(|error| io::Error::other(format!("{error:#}")))
}

fn succeeded(output: io::Result<BoundedCommandOutput>) -> Result<(), String> {
    text(output).map(|_| ())
}

fn text(output: io::Result<BoundedCommandOutput>) -> Result<String, String> {
    let output = output.map_err(|error| error.to_string())?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    // Git names an address with the sign-in it was given; none is kept.
    let stderr = credentials::redact(String::from_utf8_lossy(&output.stderr).trim()).into_owned();
    Err(if stderr.is_empty() {
        format!("git exited with {}", output.status)
    } else {
        stderr
    })
}

fn log(line: String) {
    let _ = diagnostic_line(format!("{}\n", credentials::redact(&line)));
}

/// `text` as a log line's value, for a text SeedDesk composes from what it
/// holds itself: its own sentences, errors about its own files and locks, the
/// person's configuration and address.
fn own_text(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_default()
}

/// Formats repository-controlled text (server, build, or catalog output) for log lines read by
/// chats, tagging external text via [`external_repository_text`]. When provenance is uncertain,
/// treat text as repository-owned.
fn repository_text(trust: RepositoryTrust, text: &str) -> String {
    match trust {
        RepositoryTrust::CoDev => own_text(text),
        RepositoryTrust::External => external_repository_text(text),
    }
}

#[cfg(test)]
mod tests;

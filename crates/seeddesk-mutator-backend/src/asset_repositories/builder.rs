//! Building every configured repository's apps against canonical SeedDesk,
//! and handing each build over to be installed.
//!
//! While the Mutator runs, its guardian builds the apps of every repository
//! the Asset Repositories page lists, at the commit its clone has checked out, against
//! canonical SeedDesk's committed state, and hands the result to
//! [`installer::hand_over`](super::installer::hand_over). It builds a clone as
//! soon as it has a commit, and again whenever canonical moves or the clone's
//! checked-out branch moves; nothing else is built again. An app whose build
//! fails keeps its last good build through the installer, and the installer's
//! `build` report puts the failure on the Asset Repositories page.
//!
//! A build needs a writable SeedDesk checkout, which the read-only canonical
//! copy (`crate::canonical_source`) is not: the builder keeps a detached
//! worktree of its own at canonical's committed commit, in
//! `<git common dir>/seeddesk/app-repository-builds/worktree`, the way the
//! flake hunt keeps its worktree ([`crate::flake_hunt::keep_detached_worktree`]),
//! and advances it whenever canonical moves. Nobody else edits it. A second
//! guardian can run beside the first, one kept alive by its chat hosts after a
//! new window started another, and whichever holds the lock beside the checkout
//! is its one user: a guardian seeing a checkout idle would otherwise move and
//! clear it under the other's builds, and both would rewrite one record.
//!
//! The build itself is `scripts/asset_repository_build.py` of that worktree,
//! run in a sandbox like the merge manager's validation ([`sandbox`]) with
//! the host input (`SEEDDESK_APP_REPOSITORIES`) naming the repository's clone
//! as its one repository, so it sees that clone read-only and nothing of any
//! other repository. A pair a gate already accepted — canonical's commit with
//! the clone's, as every landing's is, which that gate recorded in the proof
//! store — runs no job: its apps' payloads are the ones that gate's build kept
//! in the runtime component store. Every other pair's app jobs run through
//! the job gate and the Test Worker Pool; a job any gate already proved for
//! the same key does not run again, and what passes is proven for every gate.
//! A build of a clone's commit not installed since the repository's last
//! handover — a landing, a remote merge the merge manager integrated, a newly
//! configured repository's first commit, a commit whose last build failed —
//! waits in the merge manager's class, because the person is waiting to see
//! that work installed; a rebuild of the commit last installed, because only
//! canonical moved, waits in the pool's lowest class and never queues ahead of
//! a chat's gate.
//!
//! The merge manager lands a batch's repositories a few seconds before
//! canonical, and records first which commit it moves each clone to and the
//! SeedDesk commit its gate validated that commit with
//! ([`seeddesk_workflow::repository_landings`]). A landed commit is built only
//! once the checkout holds that SeedDesk commit: in between, the pair is half
//! merged, and its build would fail on the SeedDesk side it lacks. Built at
//! that SeedDesk commit it is the pair the gate accepted, whose payloads the
//! gate kept, so it installs without compiling. A landed commit that waits
//! for the checkout throws away the rebuilds holding it there, which canonical
//! moving on makes due again anyway; a landing record whose SeedDesk commit
//! nothing about to land holds any more holds nothing back.
//!
//! Nothing it makes enters SeedDesk's own runtime or the build kept for a
//! canonical commit (`canonical-builds/`): the worktree is the builder's
//! own, it builds only the repository's app payloads, and the installer
//! copies those into its store before it answers.
//!
//! Every repository's build runs on a thread of its own, so the builds of
//! all repositories that are due wait in the Test Worker Pool together, each
//! in its own class, and a repository's new commit never waits for another
//! repository's rebuild. A repository builds one commit at a time and its
//! builds are handed over in the order its clone moved, because a handover
//! replaces the one before it; the builder's own thread hands every build
//! over, one at a time, as it ends. A build during which the clone moved is
//! thrown away, and the commit it moved to is built instead. What each
//! repository's last handover was built from is recorded in
//! `handed-over.json` beside the worktree, so a guardian that starts again
//! builds only what moved meanwhile.
//!
//! All builds share the one checkout, which holds the build's large Cargo
//! target, so it moves to canonical's new commit only while no build runs in
//! it. A build's own process has an `app-repositories/` of its own there, and
//! its jobs link their repositories in the scheduler's copy of the commit, so no
//! build takes another's link. Until the builds running there end, a clone's new
//! commit is built against the commit the checkout stands at, since the person is
//! waiting to see it installed, unless it is a landed commit and that checkout
//! commit lacks the SeedDesk its landing was validated with; a rebuild only
//! because canonical moved waits for the checkout to move. That checkout's commit
//! keeps its immutable copy pinned for as long, which is what a build runs
//! ([`sandbox::bind_checkout`]).
//!
//! A build that fails an app, or the whole repository, prepares a dormant
//! Mutator investigation of the failure ([`investigations`]).
//!
//! A build that ends without a result came to no verdict, and why is kept
//! where the next build cannot overwrite it, as the repository's one log is:
//! in the journal line `asset_repositories_build_inconclusive` and the `run`
//! record of its check history ([`why_no_result`]). A build script that stops
//! deliberately hands its reason over in the output, beside where its result
//! would be ([`FAILURE_FILE`]); an exit that leaves none keeps its status and
//! the end of what it printed.
//!
//! Every build is recorded in the repository's check history as it goes
//! ([`seeddesk_workflow::check_history::BuildRecorder`]): why it started, each of its
//! jobs as it starts and ends, and how it ended and what became of its
//! result. The build script emits the job gate's own trace events into the
//! build's output (`progress/events.jsonl`), and the builder reads them while
//! the build runs, outside its sandbox. Recording is best effort: a history
//! that cannot be written is a log line and changes nothing about the build.
//! A chat's sandbox shows this directory and the check history read-only.

pub mod external;
pub mod investigations;
pub mod sandbox;

use super::installer::{
    AppBuild, BuildFailure, BuildOutcome, HandoverRefusal, InstallOutcome, RepositoryBuild,
};
use super::{
    git, log, own_text, repository_text, text, GitSetup, FETCH_INTERVAL, LOCAL_GIT_TIMEOUT,
};
use crate::now_unix_ms;
use crate::sdscheduler_readiness::{SchedulerReadiness, SchedulerWait};
use investigations::{Investigate, Investigations, Pair};

mod cleanup;
use seeddesk_asset_repositories::{
    configuration,
    holds::{self, Binding, HoldKind, HoldOutcome},
    lock::{self, HeldLock, LockPurpose, Wait},
    HostInput, HostRepository, Locations, RepositoryEntry, RepositoryName, RepositoryTrust,
};
use seeddesk_core::repository_apps::valid_repository_app_id;
use seeddesk_workflow::check_history::{
    BuildEnd, BuildReason, BuildRecorder, BuildStart, Handover, Verdict,
};
use seeddesk_workflow::repository_landings::{self, RepositoryLanding, RepositoryLandings};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs,
    os::fd::{AsFd, BorrowedFd},
    panic::{catch_unwind, AssertUnwindSafe},
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::Duration,
};

pub const BUILDER_DIRECTORY_NAME: &str = "app-repository-builds";
const WORKTREE_DIRECTORY: &str = "worktree";
const RECORD_FILE: &str = "handed-over.json";
const LOCK_FILE: &str = "builder.lock";
const LOGS_DIRECTORY: &str = "logs";
/// Where each build's host input, result and catalog go, beside the worktree:
/// the scheduler's workers run a repository's jobs in the worktree and hide this.
const OUTPUT_DIRECTORY: &str = "outputs";
/// Where hermetic builds of external repositories keep their per-repository
/// isolated build targets, Cargo homes and notice exports, completely separate
/// from SeedDesk's shared checkout and caches.
const EXTERNAL_BUILDS_DIRECTORY: &str = "external-builds";
const EXTERNAL_LOG_FILE: &str = "build.log";
const EXTERNAL_OUTPUT_DIRECTORY: &str = "output";
/// Subdirectory under a build's output directory holding validated release
/// executables copied out of an external repository's isolated build target.
const EXTERNAL_ARTIFACTS_DIRECTORY: &str = "artifacts";
const HOST_INPUT_FILE: &str = "host-input.json";
/// Where, inside a build's output, the build script emits the job gate's
/// trace events (`SEEDDESK_GATE_PROGRESS_DIRECTORY`), and the file
/// `scripts/job_trace.py` appends them to, which must exist.
const PROGRESS_DIRECTORY: &str = "progress";
const TRACE_FILE: &str = "events.jsonl";
/// What the build script writes (`scripts/asset_repository_build.py`).
pub const RESULT_FILE: &str = "result.json";
/// The catalog it writes beside its result (`CATALOG_NAME` there).
const CATALOG_FILE: &str = "catalog.json";
/// Why it wrote no result, when it stopped deliberately (`FAILURE_NAME`
/// there): `{"schema": 1, "reason": …}`.
pub const FAILURE_FILE: &str = "failure.json";
const FAILURE_SCHEMA: u32 = 1;
const MAX_FAILURE_BYTES: u64 = 16 * 1024;
/// How much of the reason it handed over is kept, from the start; the script
/// writes no more (`FAILURE_REASON_BYTES` there).
const MAX_FAILURE_REASON_BYTES: usize = 2 * 1024;
const RECORD_SCHEMA: u32 = 1;
/// Env var instead of CLI arg so older canonical scripts ignore it.
pub const NEW_COMMIT_ENV: &str = "SEEDDESK_APP_REPOSITORY_BUILD_NEW_COMMIT";
const RESULT_SCHEMA: u32 = 2;
const MAX_RECORD_BYTES: u64 = 256 * 1024;
const MAX_RESULT_BYTES: u64 = 4 * 1024 * 1024;

/// How long a build that came to no verdict — the host could not run its
/// jobs, its sandbox could not start — waits before it is tried again.
pub const INCONCLUSIVE_RETRY: Duration = Duration::from_secs(15 * 60);

/// Tail bytes kept from no-verdict build output for report, journal, and check history. Must stay
/// below their own head-truncating bounds so the trailing failure reason is preserved.
const NO_VERDICT_LOG_BYTES: u64 = 3 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Built {
    pub seeddesk: String,
    pub commit: String,
    /// Whether the clone held only that commit: a clone with uncommitted
    /// changes is handed over as not built, and built once it is clean.
    pub clean: bool,
    /// True if every app built and the installer took it; uninstalled commits keep merge-manager
    /// priority even on canonical-only rebuilds. Older records omit this field and default to true.
    #[serde(default = "installed_before_it_was_recorded")]
    pub installed: bool,
    pub at_unix_ms: u64,
}

fn installed_before_it_was_recorded() -> bool {
    true
}

impl Built {
    fn same_as(&self, other: &Self) -> bool {
        self.seeddesk == other.seeddesk && self.commit == other.commit && self.clean == other.clean
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    schema: u32,
    repositories: BTreeMap<RepositoryName, Built>,
}

pub fn last_handover(common: &Path, name: &RepositoryName) -> Option<Built> {
    let bytes = read_bounded(&BuilderPaths::of(common).record(), MAX_RECORD_BYTES).ok()??;
    let mut record = serde_json::from_slice::<Record>(&bytes)
        .ok()
        .filter(|record| record.schema == RECORD_SCHEMA)?;
    record.repositories.remove(name)
}

#[derive(Clone, Debug)]
pub struct BuilderPaths {
    pub common: PathBuf,
    home: PathBuf,
}

impl BuilderPaths {
    pub fn of(common: &Path) -> Self {
        Self {
            common: common.to_owned(),
            home: common.join("seeddesk").join(BUILDER_DIRECTORY_NAME),
        }
    }

    /// The detached checkout of canonical SeedDesk the apps are built in.
    pub fn worktree(&self) -> PathBuf {
        self.home.join(WORKTREE_DIRECTORY)
    }

    fn record(&self) -> PathBuf {
        self.home.join(RECORD_FILE)
    }

    pub fn lock(&self) -> PathBuf {
        self.home.join(LOCK_FILE)
    }

    /// Co-dev logs live in logs/ (readable by chats); external logs stay under external-builds/
    /// (unmounted from sandboxes and hidden from chats) because external build output is untrusted.
    pub fn log(&self, name: &RepositoryName, trust: RepositoryTrust) -> PathBuf {
        match trust {
            RepositoryTrust::CoDev => self.home.join(LOGS_DIRECTORY).join(format!("{name}.log")),
            RepositoryTrust::External => self.external_build_root(name).join(EXTERNAL_LOG_FILE),
        }
    }

    pub(crate) fn output(&self, name: &RepositoryName, trust: RepositoryTrust) -> PathBuf {
        match trust {
            RepositoryTrust::CoDev => self.home.join(OUTPUT_DIRECTORY).join(name.as_str()),
            RepositoryTrust::External => self
                .external_build_root(name)
                .join(EXTERNAL_OUTPUT_DIRECTORY),
        }
    }

    /// Deletes leftover logs/outputs from when an external repo was co-dev or built by an older
    /// SeedDesk, preventing ordinary chats from reading them. Never follows symlinks during
    /// removal.
    fn remove_shared_leftovers(&self, name: &RepositoryName) -> Result<(), String> {
        for (directory, leaf) in [
            (
                self.home.join(LOGS_DIRECTORY),
                std::ffi::OsString::from(format!("{name}.log")),
            ),
            (
                self.home.join(OUTPUT_DIRECTORY),
                std::ffi::OsString::from(name.as_str()),
            ),
        ] {
            let parent = match cleanup::open_directory_chain(&directory) {
                Ok(parent) => parent,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(format!(
                        "open {} without following links: {error}",
                        directory.display()
                    ))
                }
            };
            cleanup::remove_entry(&parent, &leaf).map_err(|error| {
                format!(
                    "remove {} without following links: {error}",
                    directory.join(&leaf).display()
                )
            })?;
        }
        Ok(())
    }

    pub fn external_build_root(&self, name: &RepositoryName) -> PathBuf {
        self.home
            .join(EXTERNAL_BUILDS_DIRECTORY)
            .join(name.as_str())
    }

    fn shared_state(&self) -> PathBuf {
        self.common.join("seeddesk")
    }
}

pub struct Request<'a> {
    pub repository: &'a RepositoryName,
    /// The repository's trust level, which selects either the co-developed
    /// `SDScheduler` pipeline or the hermetic two-phase external pipeline.
    pub trust: RepositoryTrust,
    /// The repository's clone, which the build reads and never writes.
    pub clone: &'a Path,
    pub worktree: &'a Path,
    /// The canonical SeedDesk commit checked out in `worktree`.
    pub seeddesk: &'a str,
    /// The immutable copy of that checkout's commit, whose code the build runs.
    pub program: &'a Path,
    pub host_input: &'a Path,
    pub output: &'a Path,
    pub log: &'a Path,
    /// Whether the clone's commit is not installed since the repository's
    /// last handover, so the build waits in the Test Worker Pool with the
    /// merge manager's priority rather than in its lowest class.
    pub new_commit: bool,
    /// Raised to discard a canonical-only rebuild whose checkout blocks a landed commit. Runners
    /// unable to cancel one build alone let it finish.
    pub discard: &'a seeddesk_wait::Flag,
    /// Where the build emits the job gate's trace events.
    pub progress: &'a Path,
    pub progressed: &'a dyn Fn(),
}

pub trait Runner {
    /// Run the build `request` names, calling its `progressed` whenever its
    /// trace may have grown; `Ok` once it wrote its result, or why it wrote
    /// none: the host could not run it, or it was stopped.
    fn run(&self, request: &Request<'_>) -> Result<(), String>;
}

/// The check history's records of one build: best effort, so a history
/// that cannot be written is a log line and changes nothing about the build.
/// It goes with the build to its thread and comes back with its result.
struct Recording {
    last: Option<Built>,
    /// Whether the same commits were built before and came to no verdict.
    retry: bool,
    wanted: Built,
    recorder: RefCell<Option<BuildRecorder>>,
    verdict: Cell<Option<Verdict>>,
}

impl Recording {
    fn new(last: Option<Built>, retry: bool, wanted: Built) -> Self {
        Self {
            last,
            retry,
            wanted,
            recorder: RefCell::new(None),
            verdict: Cell::new(None),
        }
    }

    fn reasons(&self) -> Vec<BuildReason<'_>> {
        build_reasons(self.last.as_ref(), self.retry, &self.wanted)
    }

    fn start(&self, paths: &BuilderPaths, start: &BuildStart<'_>, trace: &Path) {
        match BuildRecorder::start(&paths.shared_state(), start, trace) {
            Ok(recorder) => *self.recorder.borrow_mut() = Some(recorder),
            Err(error) => Self::unrecorded(start.repository, &error),
        }
    }

    fn progressed(&self, name: &RepositoryName) {
        let mut recorder = self.recorder.borrow_mut();
        if let Some(recorder) = recorder.as_mut() {
            if let Err(error) = recorder.observe(now_unix_ms()) {
                Self::unrecorded(name, &error);
            }
        }
    }

    fn end(&self, name: &RepositoryName, handover: Option<Handover>, stopped: bool) {
        self.close(name, handover, stopped, None);
    }

    fn end_without_result(&self, name: &RepositoryName, stopped: bool, reason: &str) {
        self.close(name, None, stopped, Some(reason));
    }

    fn close(
        &self,
        name: &RepositoryName,
        handover: Option<Handover>,
        stopped: bool,
        reason: Option<&str>,
    ) {
        let Some(recorder) = self.recorder.borrow_mut().take() else {
            return;
        };
        let verdict = self.verdict.get().unwrap_or(if stopped {
            Verdict::Interrupted
        } else {
            Verdict::Error
        });
        if let Err(error) = recorder.end(&BuildEnd {
            verdict,
            handover,
            reason,
            ended_unix_ms: now_unix_ms(),
        }) {
            Self::unrecorded(name, &error);
        }
    }

    fn unrecorded(name: &RepositoryName, error: &anyhow::Error) {
        log(format!(
            "asset_repositories_build_unrecorded name={name} reason={}",
            own_text(&format!("{error:#}"))
        ));
    }
}

fn build_reasons<'a>(last: Option<&'a Built>, retry: bool, wanted: &Built) -> Vec<BuildReason<'a>> {
    let mut reasons = Vec::new();
    match last {
        None => reasons.push(BuildReason::FirstBuild),
        Some(last) => {
            if last.seeddesk != wanted.seeddesk {
                reasons.push(BuildReason::SeedDeskMoved {
                    from: &last.seeddesk,
                });
            }
            if last.commit != wanted.commit {
                reasons.push(BuildReason::RepositoryMoved { from: &last.commit });
            }
            if !last.clean {
                reasons.push(BuildReason::RepositoryCleaned);
            }
        }
    }
    if retry {
        reasons.push(BuildReason::Retry);
    }
    reasons
}

fn result_verdict(result: &ResultDocument) -> Verdict {
    let every_app_built = result.failed.is_none()
        && result.applications.as_ref().is_some_and(|applications| {
            applications
                .values()
                .all(|outcome| outcome.executable.is_some() && outcome.failed.is_none())
        });
    if every_app_built {
        Verdict::Passed
    } else {
        Verdict::Failed
    }
}

fn outcome_verdict(outcome: &BuildOutcome) -> Verdict {
    match outcome {
        BuildOutcome::Applications { applications, .. }
            if applications
                .values()
                .all(|app| matches!(app, AppBuild::Built { .. })) =>
        {
            Verdict::Passed
        }
        _ => Verdict::Failed,
    }
}

pub type HandOver<'a> = &'a dyn Fn(&RepositoryBuild) -> Result<InstallOutcome, HandoverRefusal>;

#[derive(Debug, Default)]
pub struct Memory {
    /// Builds that came to no verdict, with when, so they are tried again
    /// only after [`INCONCLUSIVE_RETRY`] unless what they build moves.
    inconclusive: BTreeMap<RepositoryName, (String, String, u64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pass {
    /// When to look again at the latest, if nothing wakes the builder sooner.
    pub next_look: Duration,
}

pub struct Builder<'a> {
    pub locations: &'a Locations,
    /// The canonical checkout, whose committed `HEAD` the apps are built
    /// against.
    pub canonical: &'a Path,
    pub paths: &'a BuilderPaths,
    pub runner: &'a (dyn Runner + Sync),
    pub hand_over: HandOver<'a>,
    pub investigate: Investigate<'a>,
    pub stopping: &'a dyn Fn() -> bool,
    /// The `SDScheduler` a co-developed build asks, which it waits for to
    /// take requests, or `None` when the guardian started none to watch.
    pub scheduler: Option<SchedulerGate<'a>>,
}

#[derive(Clone, Copy)]
pub struct SchedulerGate<'a> {
    pub readiness: &'a SchedulerReadiness,
    pub stop: &'a seeddesk_wait::Flag,
}

#[derive(Clone, Debug)]
struct ClonedAt {
    directory: PathBuf,
    commit: String,
    clean: bool,
}

/// Where a landed commit's build stands against the SeedDesk commit its
/// landing's gate validated it with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LandingStanding {
    /// The checkout holds that commit: the build may start.
    Ready,
    /// Canonical holds it, but builds still running keep the checkout at a
    /// commit before it.
    CheckoutBehind,
    /// Canonical has not landed it yet; the merge manager's integration about
    /// to land holds it.
    CanonicalBehind,
    /// Nothing about to land holds it: the commit is built as any other.
    Abandoned,
}

struct Finished {
    name: RepositoryName,
    trust: RepositoryTrust,
    clone: ClonedAt,
    recording: Recording,
    /// The handover it makes; `None` when the clone moved meanwhile, and why
    /// when it came to no verdict.
    built: Result<Option<RepositoryBuild>, String>,
}

const FINISHED_CAPACITY: usize = 64;

pub struct Builds<'scope, 'env: 'scope> {
    scope: &'scope thread::Scope<'scope, 'env>,
    running: BTreeMap<RepositoryName, Running>,
    checkout: Option<String>,
    /// The immutable copy of that commit, which every build there runs.
    program: Option<crate::canonical_source::PinnedCanonicalSource>,
    sender: seeddesk_wait::Sender<Finished>,
    finished: seeddesk_wait::Receiver<Finished>,
}

impl<'scope, 'env> Builds<'scope, 'env> {
    pub fn new(scope: &'scope thread::Scope<'scope, 'env>) -> std::io::Result<Self> {
        let (sender, finished) = seeddesk_wait::sync_channel(FINISHED_CAPACITY)?;
        Ok(Self {
            scope,
            running: BTreeMap::new(),
            checkout: None,
            program: None,
            sender,
            finished,
        })
    }

    pub fn running(&self) -> bool {
        !self.running.is_empty()
    }

    /// Throw away every running rebuild only because canonical moved: each
    /// holds the checkout at a commit canonical has left, and the rebuild at
    /// the commit it moves to follows anyway. Builds of new commits end.
    fn discard_rebuilds(&self) {
        for (name, running) in &self.running {
            if !running.new_commit && !running.discard.is_raised() {
                log(format!(
                    "asset_repositories_build_discarding name={name} reason=\"a landed commit waits for the checkout this rebuild holds\""
                ));
                running.discard.raise();
            }
        }
    }
}

struct Running {
    new_commit: bool,
    discard: Arc<seeddesk_wait::Flag>,
}

/// Readable once a build ended and waits to be handed over.
impl AsFd for Builds<'_, '_> {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.finished.as_fd()
    }
}

#[derive(Clone, Copy)]
struct Worker<'a> {
    locations: &'a Locations,
    paths: &'a BuilderPaths,
    runner: &'a (dyn Runner + Sync),
    scheduler: Option<SchedulerGate<'a>>,
}

impl<'a> Builder<'a> {
    fn worker(&self) -> Worker<'a> {
        Worker {
            locations: self.locations,
            paths: self.paths,
            runner: self.runner,
            scheduler: self.scheduler,
        }
    }

    /// [`pass`](Self::pass) for the guardian holding this repository's builder
    /// lock, which `held` keeps once it was taken. Another guardian holding it
    /// leaves this one to look again, so whichever remains takes over.
    pub fn pass_if_alone(
        &self,
        held: &mut Option<HeldLock>,
        memory: &mut Memory,
        builds: &mut Builds<'_, 'a>,
        now_unix_ms: u64,
    ) -> Pass {
        if held.is_none() {
            match lock::acquire(&self.paths.lock(), LockPurpose::Builder, Wait::No) {
                Ok(Some(lock)) => *held = Some(lock),
                Ok(None) => {
                    return Pass {
                        next_look: super::BUSY_RETRY,
                    }
                }
                Err(error) => {
                    log(format!(
                        "asset_repositories_builder_lock_unavailable reason={}",
                        own_text(&error.to_string())
                    ));
                    return Pass {
                        next_look: super::BUSY_RETRY,
                    };
                }
            }
        }
        self.pass(memory, builds, now_unix_ms)
    }

    pub fn pass(&self, memory: &mut Memory, builds: &mut Builds<'_, 'a>, now_unix_ms: u64) -> Pass {
        let mut record = self.read_record();
        let mut investigations = Investigations::read(&self.paths.home);
        let mut next_look = FETCH_INTERVAL;
        while let Ok(finished) = builds.finished.try_recv() {
            next_look = next_look.min(self.finish(
                finished,
                builds,
                memory,
                &mut record,
                &mut investigations,
                now_unix_ms,
            ));
        }
        let configuration = match configuration::read(self.locations) {
            Ok(configuration) => configuration,
            Err(error) => {
                log(format!(
                    "asset_repositories_build_configuration_unreadable reason={}",
                    own_text(&error.to_string())
                ));
                return Pass { next_look };
            }
        };
        if configuration.repositories.is_empty() {
            return Pass { next_look };
        }
        let seeddesk = match canonical_commit(self.canonical, &self.paths.common) {
            Ok(commit) => commit,
            Err(error) => {
                log(format!(
                    "asset_repositories_build_canonical_unreadable reason={}",
                    own_text(&error)
                ));
                return Pass {
                    next_look: next_look.min(INCONCLUSIVE_RETRY),
                };
            }
        };
        let mut checkout_ready = false;
        for entry in &configuration.repositories {
            if (self.stopping)() {
                break;
            }
            if builds.running.contains_key(&entry.name) {
                continue;
            }
            let look = self.consider(
                entry,
                &seeddesk,
                &mut record,
                &mut investigations,
                &mut checkout_ready,
                memory,
                builds,
                now_unix_ms,
            );
            next_look = next_look.min(look);
        }
        // A repository taken off the list is built no more; what it had
        // installed is the installer's to take out.
        record
            .repositories
            .retain(|name, _| configuration.repository(name).is_some());
        memory
            .inconclusive
            .retain(|name, _| configuration.repository(name).is_some());
        investigations.retain(&self.paths.home, |name| {
            configuration
                .repository(name)
                .is_some_and(|entry| entry.trust.is_co_dev())
        });
        self.write_record(&record);
        Pass { next_look }
    }

    pub fn settle(
        &self,
        memory: &mut Memory,
        builds: &mut Builds<'_, 'a>,
        now_unix_ms: u64,
    ) -> Duration {
        let mut record = self.read_record();
        let mut investigations = Investigations::read(&self.paths.home);
        let mut next_look = FETCH_INTERVAL;
        while builds.running() {
            let Ok(finished) = builds.finished.recv() else {
                break;
            };
            next_look = next_look.min(self.finish(
                finished,
                builds,
                memory,
                &mut record,
                &mut investigations,
                now_unix_ms,
            ));
        }
        self.write_record(&record);
        next_look
    }

    /// Start the build of `entry` against `seeddesk`, canonical's commit, if
    /// one is due and may start, a landed commit only once the checkout holds
    /// the SeedDesk commit its landing was validated with; when to look again
    /// at the latest.
    #[allow(clippy::too_many_arguments)]
    fn consider(
        &self,
        entry: &RepositoryEntry,
        seeddesk: &str,
        record: &mut Record,
        investigations: &mut Investigations,
        checkout_ready: &mut bool,
        memory: &mut Memory,
        builds: &mut Builds<'_, 'a>,
        now_unix_ms: u64,
    ) -> Duration {
        let name = &entry.name;
        // An external repository's builds keep nothing where ordinary chats
        // read, even before its next build or when none is approved.
        if entry.trust.is_external() {
            if let Err(reason) = self.paths.remove_shared_leftovers(name) {
                log(format!(
                    "asset_repositories_build_leftovers_kept name={name} reason={}",
                    own_text(&reason)
                ));
            }
        }
        let Some(clone) = self.clone_of(name, entry.trust) else {
            return FETCH_INTERVAL;
        };
        // External repositories build only the exact commit the person approved,
        // and only when that commit passes the fail-closed capability ratchet.
        if entry.trust.is_external() {
            if entry.approved_commit.as_deref() != Some(clone.commit.as_str()) {
                return FETCH_INTERVAL;
            }
            match super::verify_external_capability_approval(
                self.locations,
                &clone.directory,
                name,
                &clone.commit,
            ) {
                Ok(super::Verified::Approved) => {}
                // The change that moved the approval wakes the builder.
                Ok(super::Verified::Superseded) => return FETCH_INTERVAL,
                Err(reason) => {
                    log(format!(
                        "asset_repositories_build_ratchet_refused name={name} commit={} reason={}",
                        clone.commit,
                        repository_text(entry.trust, &reason)
                    ));
                    super::record_ratchet_failure(self.locations, name, &reason, now_unix_ms);
                    return FETCH_INTERVAL;
                }
            }
            super::clear_ratchet_report(self.locations, name);
            // Its large files come first; the guardian writing that they are
            // in place wakes the builder.
            if !super::lfs::downloaded(&clone.directory, &clone.commit) {
                return FETCH_INTERVAL;
            }
        }
        // Builds still running in the checkout keep it where it stands.
        let at = match (&builds.checkout, builds.running()) {
            (Some(checkout), true) => checkout.clone(),
            _ => seeddesk.to_owned(),
        };
        let wanted = Built {
            seeddesk: at.clone(),
            commit: clone.commit.clone(),
            clean: clone.clean,
            installed: false,
            at_unix_ms: now_unix_ms,
        };
        let last = record.repositories.get(name);
        if last.is_some_and(|built| built.same_as(&wanted)) {
            return FETCH_INTERVAL;
        }
        // Landings are recorded before moving the clone, so read landings after clone state to
        // avoid missing a concurrent landing; canonical lands seconds later.
        let landings = self.landings();
        if let Some(landing) = landings
            .repositories
            .get(name.as_str())
            .filter(|landing| clone.clean && landing.commit == clone.commit)
        {
            // Canonical may have landed since this pass read it, and the
            // manager's integration moved on with it: the next pass takes
            // the new commit.
            match canonical_commit(self.canonical, &self.paths.common) {
                Ok(current) if current == seeddesk => {}
                Ok(_) => return Duration::ZERO,
                Err(error) => {
                    log(format!(
                        "asset_repositories_build_canonical_unreadable reason={}",
                        own_text(&error)
                    ));
                    return INCONCLUSIVE_RETRY;
                }
            }
            match self.landing_standing(landing, &at, seeddesk, &landings) {
                LandingStanding::Ready => {}
                LandingStanding::CheckoutBehind => {
                    // The end of the builds holding the checkout wakes the
                    // builder; rebuilds only because canonical moved give way.
                    builds.discard_rebuilds();
                    return FETCH_INTERVAL;
                }
                // Canonical moving wakes the builder.
                LandingStanding::CanonicalBehind => return FETCH_INTERVAL,
                LandingStanding::Abandoned => log(format!(
                    "asset_repositories_build_landing_abandoned name={name} commit={} seeddesk={} reason=\"the SeedDesk commit it was validated with will no longer land\"",
                    landing.commit, landing.seeddesk
                )),
            }
        }
        // Only a rebuild of the commit last installed waits behind every
        // gate: no handover yet, one of another commit, or one that did not
        // install it whole is work the person has not seen installed.
        let new_commit = last.is_none_or(|built| built.commit != wanted.commit || !built.installed);
        if at != seeddesk && !new_commit {
            // A rebuild only because canonical moved waits for the checkout
            // to move there; the end of the builds holding it wakes the
            // builder.
            return FETCH_INTERVAL;
        }
        let mut retry = false;
        if let Some((tried_seeddesk, tried_commit, at)) = memory.inconclusive.get(name) {
            let wait = u64::try_from(INCONCLUSIVE_RETRY.as_millis()).unwrap_or(u64::MAX);
            let due = at.saturating_add(wait);
            if *tried_seeddesk == wanted.seeddesk && *tried_commit == wanted.commit {
                if now_unix_ms < due {
                    return Duration::from_millis(due - now_unix_ms);
                }
                retry = true;
            }
        }
        let recording = Recording::new(last.cloned(), retry, wanted.clone());
        if !clone.clean {
            let build = RepositoryBuild {
                repository: name.clone(),
                commit: clone.commit.clone(),
                seeddesk: wanted.seeddesk.clone(),
                outcome: BuildOutcome::Failed(BuildFailure {
                    message: "Its clone holds changes nobody committed, so SeedDesk cannot build it as a commit. It is built again once the clone is clean.".to_owned(),
                    detail: None,
                }),
            };
            // Nobody's commit failed, so there is nothing to investigate.
            return self.hand_over_build(
                name,
                entry.trust,
                build,
                &recording,
                None,
                record,
                investigations,
                memory,
                now_unix_ms,
            );
        }
        if !builds.running() && !*checkout_ready {
            match self.prepare_checkout(&at) {
                Ok(Some(program)) => builds.program = Some(program),
                // Canonical moved since this pass read it: the next pass takes
                // the new commit, and nothing failed.
                Ok(None) => return Duration::ZERO,
                Err(error) => {
                    log(format!(
                        "asset_repositories_build_checkout_unprepared name={name} reason={}",
                        own_text(&error)
                    ));
                    self.report_no_verdict(name, &error, now_unix_ms);
                    memory
                        .inconclusive
                        .insert(name.clone(), (wanted.seeddesk, wanted.commit, now_unix_ms));
                    return INCONCLUSIVE_RETRY;
                }
            }
            builds.checkout = Some(at.clone());
            *checkout_ready = true;
        }
        let Some(program) = builds.program.as_ref().map(|pin| pin.copy.path.clone()) else {
            return FETCH_INTERVAL;
        };
        let discard = match seeddesk_wait::Flag::new() {
            Ok(flag) => Arc::new(flag),
            Err(error) => {
                let why = format!("make the build's stop: {error}");
                log(format!(
                    "asset_repositories_build_inconclusive name={name} commit={} seeddesk={} reason={}",
                    wanted.commit,
                    wanted.seeddesk,
                    own_text(&why)
                ));
                self.report_no_verdict(name, &why, now_unix_ms);
                memory
                    .inconclusive
                    .insert(name.clone(), (wanted.seeddesk, wanted.commit, now_unix_ms));
                return INCONCLUSIVE_RETRY;
            }
        };
        let thrown_away = Arc::clone(&discard);
        let worker = self.worker();
        let sender = builds.sender.clone();
        let repository = name.clone();
        let trust = entry.trust;
        let started = thread::Builder::new()
            .name(format!("mutator-asset-repository-build-{name}"))
            .spawn_scoped(builds.scope, move || {
                let built = catch_unwind(AssertUnwindSafe(|| {
                    worker.build(
                        &repository,
                        trust,
                        &clone,
                        &at,
                        &program,
                        new_commit,
                        &thrown_away,
                        &recording,
                        now_unix_ms,
                    )
                }))
                .unwrap_or_else(|_| Err("the build's thread panicked".to_owned()));
                // The builder's thread ended before taking it only when it
                // stopped, and then nothing is handed over any more.
                let _ = sender.send(Finished {
                    name: repository,
                    trust,
                    clone,
                    recording,
                    built,
                });
            });
        match started {
            Ok(_) => {
                builds.running.insert(
                    name.clone(),
                    Running {
                        new_commit,
                        discard,
                    },
                );
                FETCH_INTERVAL
            }
            Err(error) => {
                log(format!(
                    "asset_repositories_build_inconclusive name={name} commit={} seeddesk={} reason={}",
                    wanted.commit,
                    wanted.seeddesk,
                    own_text(&format!("start the build's thread: {error}"))
                ));
                self.report_no_verdict(
                    name,
                    &format!("start the build's thread: {error}"),
                    now_unix_ms,
                );
                memory
                    .inconclusive
                    .insert(name.clone(), (wanted.seeddesk, wanted.commit, now_unix_ms));
                INCONCLUSIVE_RETRY
            }
        }
    }

    fn finish(
        &self,
        finished: Finished,
        builds: &mut Builds<'_, 'a>,
        memory: &mut Memory,
        record: &mut Record,
        investigations: &mut Investigations,
        now_unix_ms: u64,
    ) -> Duration {
        let Finished {
            name,
            trust,
            clone,
            recording,
            built,
        } = finished;
        builds.running.remove(&name);
        match built {
            Ok(Some(build)) => self.hand_over_build(
                &name,
                trust,
                build,
                &recording,
                Some(&clone),
                record,
                investigations,
                memory,
                now_unix_ms,
            ),
            Ok(None) => {
                // A build of a clone that moved under it is thrown away.
                recording.end(&name, Some(Handover::Discarded), false);
                Duration::ZERO
            }
            Err(error) => {
                // The check history is read like the log, so it holds the
                // reason in the log's form.
                let reason = match trust {
                    RepositoryTrust::CoDev => Cow::Borrowed(error.as_str()),
                    RepositoryTrust::External => Cow::Owned(repository_text(trust, &error)),
                };
                recording.end_without_result(&name, (self.stopping)(), &reason);
                let wanted = &recording.wanted;
                log(format!(
                    "asset_repositories_build_inconclusive name={name} commit={} seeddesk={} reason={}",
                    wanted.commit,
                    wanted.seeddesk,
                    repository_text(trust, &error)
                ));
                // A build this guardian stopped by ending says nothing about
                // the repository, and the next guardian builds it.
                if !(self.stopping)() {
                    // What an external build printed is the repository's to
                    // choose: it stays out of the journal and the check
                    // history, and only its report shows it.
                    let said = match trust
                        .is_external()
                        .then(|| last_words(&self.paths.log(&name, trust)))
                        .flatten()
                    {
                        Some(said) => format!("{error}\n{said}"),
                        None => error,
                    };
                    self.report_no_verdict(&name, &said, now_unix_ms);
                }
                memory.inconclusive.insert(
                    name,
                    (wanted.seeddesk.clone(), wanted.commit.clone(), now_unix_ms),
                );
                INCONCLUSIVE_RETRY
            }
        }
    }

    /// Hand `build` over, record it, and have a failure that a co-developed
    /// `clone`'s commit built to investigated; when to look again at the latest.
    #[allow(clippy::too_many_arguments)]
    fn hand_over_build(
        &self,
        name: &RepositoryName,
        trust: RepositoryTrust,
        build: RepositoryBuild,
        recording: &Recording,
        clone: Option<&ClonedAt>,
        record: &mut Record,
        investigations: &mut Investigations,
        memory: &mut Memory,
        now_unix_ms: u64,
    ) -> Duration {
        let wanted = &recording.wanted;
        if trust.is_external() {
            let Some(entry) = configuration::read(self.locations)
                .ok()
                .and_then(|configuration| configuration.repository(name).cloned())
            else {
                log(format!(
                    "asset_repositories_build_discarded name={name} commit={} reason=\"the repository configuration could not be verified before handover\"",
                    build.commit
                ));
                recording.end(name, Some(Handover::Discarded), false);
                return FETCH_INTERVAL;
            };
            if entry.trust.is_external() {
                if entry.approved_commit.as_deref() != Some(build.commit.as_str()) {
                    log(format!(
                        "asset_repositories_build_discarded name={name} commit={} reason=\"the approved commit changed before handover\"",
                        build.commit
                    ));
                    recording.end(name, Some(Handover::Discarded), false);
                    return FETCH_INTERVAL;
                }
                let clone_dir = clone
                    .map(|clone| clone.directory.clone())
                    .unwrap_or_else(|| self.locations.clone_directory(name));
                match super::verify_external_capability_approval(
                    self.locations,
                    &clone_dir,
                    name,
                    &build.commit,
                ) {
                    Ok(super::Verified::Approved) => {}
                    Ok(super::Verified::Superseded) => {
                        log(format!(
                            "asset_repositories_build_discarded name={name} commit={} reason=\"the approved commit changed before handover\"",
                            build.commit
                        ));
                        recording.end(name, Some(Handover::Discarded), false);
                        return FETCH_INTERVAL;
                    }
                    Err(reason) => {
                        log(format!(
                            "asset_repositories_build_ratchet_refused name={name} commit={} reason={}",
                            build.commit,
                            repository_text(trust, &reason)
                        ));
                        super::record_ratchet_failure(self.locations, name, &reason, now_unix_ms);
                        recording.end(name, Some(Handover::Discarded), false);
                        return FETCH_INTERVAL;
                    }
                }
                super::clear_ratchet_report(self.locations, name);
            }
        }
        memory.inconclusive.remove(name);
        let handed_over = (self.hand_over)(&build);
        let installed = handed_over.is_ok() && outcome_verdict(&build.outcome) == Verdict::Passed;
        let refused = matches!(
            handed_over,
            Err(ref refusal) if !matches!(refusal, HandoverRefusal::Unkept(_))
        );
        // External repositories never prepare automatic Mutator investigation chats.
        let allow_investigation = trust.is_co_dev()
            && configuration::read(self.locations).map_or(true, |configuration| {
                configuration
                    .repository(name)
                    .is_none_or(|entry| entry.trust.is_co_dev())
            });
        if let Some(clone) = clone.filter(|_| !refused && allow_investigation) {
            investigations.note(
                &self.paths.home,
                &build,
                &Pair {
                    seeddesk: wanted.seeddesk.clone(),
                    commit: build.commit.clone(),
                },
                &clone.directory,
                &self.paths.log(name, trust),
                self.investigate,
            );
        }
        match handed_over {
            Ok(outcome) => {
                recording.end(
                    name,
                    Some(match outcome {
                        InstallOutcome::Settled => Handover::Settled,
                        InstallOutcome::Waiting => Handover::Waiting,
                    }),
                    false,
                );
                log(format!(
                    "asset_repositories_build_installed name={name} commit={} seeddesk={} outcome={outcome:?}",
                    build.commit, wanted.seeddesk
                ));
            }
            Err(HandoverRefusal::Unkept(why)) => {
                recording.end(name, Some(Handover::Unkept), false);
                // Nothing was kept, so it is tried again later.
                log(format!(
                    "asset_repositories_build_unkept name={name} commit={} reason={}",
                    build.commit,
                    repository_text(trust, &why)
                ));
                self.report_no_verdict(name, &why, now_unix_ms);
                memory.inconclusive.insert(
                    name.clone(),
                    (wanted.seeddesk.clone(), wanted.commit.clone(), now_unix_ms),
                );
                return INCONCLUSIVE_RETRY;
            }
            Err(refusal) => {
                recording.end(name, Some(Handover::Refused), false);
                // The repository left the list meanwhile, or the build is one
                // the installer can never take: building it again changes
                // nothing until something moves.
                log(format!(
                    "asset_repositories_build_refused name={name} commit={} reason={}",
                    build.commit,
                    repository_text(trust, &refusal.to_string())
                ));
            }
        }
        record.repositories.insert(
            name.clone(),
            Built {
                installed,
                ..wanted.clone()
            },
        );
        // Written after every handover, so a guardian that stops between two
        // builds keeps what the first handed over.
        self.write_record(record);
        FETCH_INTERVAL
    }

    fn landings(&self) -> RepositoryLandings {
        repository_landings::read(&self.paths.common).unwrap_or_else(|error| {
            log(format!(
                "asset_repositories_build_landings_unreadable reason={}",
                own_text(&error)
            ));
            RepositoryLandings::default()
        })
    }

    fn landing_standing(
        &self,
        landing: &RepositoryLanding,
        at: &str,
        seeddesk: &str,
        landings: &RepositoryLandings,
    ) -> LandingStanding {
        if self.holds(at, &landing.seeddesk) {
            LandingStanding::Ready
        } else if self.holds(seeddesk, &landing.seeddesk) {
            LandingStanding::CheckoutBehind
        } else if landings
            .seeddesk_integration
            .as_deref()
            .is_some_and(|integration| self.holds(integration, &landing.seeddesk))
        {
            LandingStanding::CanonicalBehind
        } else {
            LandingStanding::Abandoned
        }
    }

    fn holds(&self, commit: &str, ancestor: &str) -> bool {
        commit == ancestor
            || crate::checkout_git_status(
                self.canonical,
                &["merge-base", "--is-ancestor", ancestor, commit],
                "check whether a SeedDesk commit holds the one a landing was validated with",
            )
            .unwrap_or(false)
    }

    /// Writes a no-verdict build report so a stale success report does not persist when nothing is
    /// handed over. Replaced on the next handover; repeated calls keep the first occurrence
    /// timestamp.
    fn report_no_verdict(&self, name: &RepositoryName, detail: &str, now_unix_ms: u64) {
        let minutes = INCONCLUSIVE_RETRY.as_secs() / 60;
        super::installer::report_on(
            self.locations,
            name,
            super::installer::BUILD_REPORT,
            true,
            &format!(
                "SeedDesk could not finish building this repository's apps, so nothing new was \
                 installed. The apps you have keep working, and it tries again every {minutes} minutes."
            ),
            Some(detail),
            now_unix_ms,
        );
    }

    fn clone_of(&self, name: &RepositoryName, trust: RepositoryTrust) -> Option<ClonedAt> {
        let directory = self.locations.clone_directory(name);
        if !directory.join(".git").exists() {
            return None;
        }
        match clone_state(self.locations, GitSetup::of(trust), &directory) {
            Ok(Some((commit, clean))) => Some(ClonedAt {
                directory,
                commit,
                clean,
            }),
            Ok(None) => None,
            Err(error) => {
                log(format!(
                    "asset_repositories_build_clone_unreadable name={name} reason={}",
                    repository_text(trust, &error)
                ));
                None
            }
        }
    }

    /// Resets the builder's worktree to canonical seeddesk (preserving build outputs) and pins its
    /// immutable source copy. Returns Ok(None) if canonical has already moved past seeddesk.
    fn prepare_checkout(
        &self,
        seeddesk: &str,
    ) -> Result<Option<crate::canonical_source::PinnedCanonicalSource>, String> {
        let program = crate::canonical_source::pin_canonical_source(self.canonical)
            .map_err(|error| format!("{error:#}"))?;
        if program.copy.commit != seeddesk {
            return Ok(None);
        }
        let worktree = self.paths.worktree();
        fs::create_dir_all(&self.paths.home).map_err(|error| error.to_string())?;
        let git = crate::flake_hunt::keep_detached_worktree(
            self.canonical,
            &worktree,
            seeddesk,
            "asset repository builder's checkout",
        )
        .map_err(|error| format!("{error:#}"))?;
        // Ignored files too: whatever a build left among them goes, except
        // what builds keep (`target/`, `.artifacts/`) and the
        // `app-repositories/` folder.
        git.stdout(
            git.tree().clean(&[
                "-ffdqx",
                "--exclude=/target/",
                "--exclude=/.artifacts/",
                "--exclude=/app-repositories/",
            ]),
            "clear the asset repository builder's checkout",
        )
        .map_err(|error| format!("{error:#}"))?;
        Ok(Some(program))
    }

    fn read_record(&self) -> Record {
        let path = self.paths.record();
        let bytes = match read_bounded(&path, MAX_RECORD_BYTES) {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Record::default(),
            Err(error) => {
                log(format!(
                    "asset_repositories_build_record_unreadable reason={}",
                    own_text(&error)
                ));
                return Record::default();
            }
        };
        match serde_json::from_slice::<Record>(&bytes) {
            Ok(record) if record.schema == RECORD_SCHEMA => record,
            // Derived state: one this version cannot read builds everything
            // again, which costs only time.
            _ => Record::default(),
        }
    }

    fn write_record(&self, record: &Record) {
        let document = Record {
            schema: RECORD_SCHEMA,
            repositories: record.repositories.clone(),
        };
        let written = (|| -> std::io::Result<()> {
            let mut bytes = serde_json::to_vec_pretty(&document).map_err(std::io::Error::other)?;
            bytes.push(b'\n');
            if read_bounded(&self.paths.record(), MAX_RECORD_BYTES)
                .is_ok_and(|existing| existing.as_deref() == Some(bytes.as_slice()))
            {
                return Ok(());
            }
            fs::create_dir_all(&self.paths.home)?;
            seeddesk_atomic_file::write(self.paths.record(), bytes)
        })();
        if let Err(error) = written {
            log(format!(
                "asset_repositories_build_record_unwritten reason={}",
                own_text(&error.to_string())
            ));
        }
    }
}

impl Worker<'_> {
    /// Build the clone of `name`, recording it in `recording`, and make its
    /// handover; `None` when the clone moved meanwhile, and why when the
    /// build came to no verdict.
    #[allow(clippy::too_many_arguments)]
    fn build(
        &self,
        name: &RepositoryName,
        trust: RepositoryTrust,
        clone: &ClonedAt,
        seeddesk: &str,
        program: &Path,
        new_commit: bool,
        discard: &seeddesk_wait::Flag,
        recording: &Recording,
        now_unix_ms: u64,
    ) -> Result<Option<RepositoryBuild>, String> {
        // No executable package means no app build: themes have their own
        // validator and durable installer. An empty handover still removes
        // applications whose manifests were deleted from the repository.
        let apps = apps_at(self.locations, name, trust, &clone.directory, &clone.commit)?;
        if apps.is_empty() {
            return Ok(Some(RepositoryBuild {
                repository: name.clone(),
                commit: clone.commit.clone(),
                seeddesk: seeddesk.to_owned(),
                outcome: BuildOutcome::Applications {
                    catalog: None,
                    applications: BTreeMap::new(),
                },
            }));
        }
        let holder = format!("builder-{}", std::process::id());
        match holds::hold(
            self.locations,
            name,
            HoldKind::Installation,
            &holder,
            Binding::ThisProcess,
            now_unix_ms,
        ) {
            Ok(HoldOutcome::Held) => {}
            Ok(HoldOutcome::NoClone) => return Ok(None),
            Err(error) => return Err(format!("the clone could not be held: {error}")),
        }
        let built = self.run_build(
            name, trust, clone, seeddesk, program, new_commit, discard, recording,
        );
        if let Err(error) = holds::release(self.locations, name, HoldKind::Installation, &holder) {
            // A process-bound hold ends with the guardian anyway.
            log(format!(
                "asset_repositories_build_hold_unreleased name={name} reason={}",
                own_text(&error.to_string())
            ));
        }
        let result = match built {
            Ok(result) => result,
            // A rebuild that gave way to a landing is thrown away, like one
            // whose clone moved: the rebuild at the checkout's next commit
            // follows.
            Err(_) if discard.is_raised() => {
                log(format!(
                    "asset_repositories_build_discarded name={name} commit={} reason=\"a landed commit needed the checkout it held\"",
                    clone.commit
                ));
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        recording.verdict.set(Some(result_verdict(&result)));
        // A build of a clone that moved under it may have read two commits,
        // and one of an external clone whose large files were taken back
        // meanwhile may have read pointer files in their place.
        match clone_state(self.locations, GitSetup::of(trust), &clone.directory) {
            Ok(Some((commit, true)))
                if commit == clone.commit
                    && (!trust.is_external()
                        || super::lfs::downloaded(&clone.directory, &clone.commit)) => {}
            _ => {
                log(format!(
                    "asset_repositories_build_discarded name={name} commit={} reason=\"the clone moved while it was built\"",
                    clone.commit
                ));
                return Ok(None);
            }
        }
        if trust.is_external() {
            let Some(entry) = configuration::read(self.locations)
                .ok()
                .and_then(|configuration| configuration.repository(name).cloned())
            else {
                log(format!(
                    "asset_repositories_build_discarded name={name} commit={} reason=\"the repository configuration could not be verified\"",
                    clone.commit
                ));
                return Ok(None);
            };
            if entry.trust.is_external() {
                if entry.approved_commit.as_deref() != Some(clone.commit.as_str()) {
                    log(format!(
                        "asset_repositories_build_discarded name={name} commit={} reason=\"the approved commit changed while it was built\"",
                        clone.commit
                    ));
                    return Ok(None);
                }
                match super::verify_external_capability_approval(
                    self.locations,
                    &clone.directory,
                    name,
                    &clone.commit,
                ) {
                    Ok(super::Verified::Approved) => {}
                    Ok(super::Verified::Superseded) => {
                        log(format!(
                            "asset_repositories_build_discarded name={name} commit={} reason=\"the approved commit changed while it was built\"",
                            clone.commit
                        ));
                        return Ok(None);
                    }
                    Err(reason) => {
                        log(format!(
                            "asset_repositories_build_discarded name={name} commit={} reason={}",
                            clone.commit,
                            repository_text(trust, &reason)
                        ));
                        super::record_ratchet_failure(self.locations, name, &reason, now_unix_ms);
                        return Ok(None);
                    }
                }
                super::clear_ratchet_report(self.locations, name);
            }
        }
        let apps = apps_at(self.locations, name, trust, &clone.directory, &clone.commit)?;
        let outcome = outcome_of(
            result,
            name,
            trust,
            seeddesk,
            &clone.commit,
            &apps,
            self.paths,
        )
        .unwrap_or_else(|why| {
            log(format!(
                "asset_repositories_build_result_unusable name={name} commit={} reason={}",
                clone.commit,
                repository_text(trust, &why)
            ));
            BuildOutcome::Failed(BuildFailure {
                message: "SeedDesk's build of it said something SeedDesk cannot use.".to_owned(),
                detail: Some(why),
            })
        });
        let verdict = outcome_verdict(&outcome);
        recording.verdict.set(Some(verdict));
        // External repositories are never part of SeedDesk's co-developed gate
        // and never record proof/first-build entries in SDScheduler.
        if verdict == Verdict::Passed && trust.is_co_dev() {
            if let Some(admin_socket) = seeddesk_workflow::sdscheduler_ipc::existing_admin_socket(
                &self.paths.shared_state(),
            ) {
                if let Err(error) = seeddesk_workflow::sdscheduler_ipc::record_first_build(
                    &admin_socket,
                    seeddesk,
                    name.as_str(),
                    &clone.commit,
                    seeddesk_workflow::sdscheduler_ipc::DEFAULT_TIMEOUT,
                ) {
                    log(format!(
                        "asset_repositories_first_build_unrecorded name={name} commit={} seeddesk={seeddesk} reason={}",
                        clone.commit,
                        own_text(&format!("{error:#}"))
                    ));
                }
            }
        }
        Ok(Some(RepositoryBuild {
            repository: name.clone(),
            commit: clone.commit.clone(),
            seeddesk: seeddesk.to_owned(),
            outcome,
        }))
    }

    /// Waits indefinitely for SDScheduler readiness before a co-dev build so post-restart rebuilds
    /// do not time out into INCONCLUSIVE_RETRY. Fails immediately if the service is down.
    fn wait_for_scheduler(
        &self,
        name: &RepositoryName,
        clone: &ClonedAt,
        seeddesk: &str,
        discard: &seeddesk_wait::Flag,
    ) -> Result<(), String> {
        let Some(gate) = self.scheduler else {
            return Ok(());
        };
        let mut waited = false;
        let outcome = gate.readiness.wait_until_ready(&[gate.stop, discard], |phase| {
            waited = true;
            log(format!(
                "asset_repositories_build_waits_for_sdscheduler name={name} commit={} seeddesk={seeddesk} phase={}",
                clone.commit,
                own_text(&format!("{phase:?}"))
            ));
        });
        match outcome {
            SchedulerWait::Ready => {
                if waited {
                    log(format!(
                        "asset_repositories_build_sdscheduler_ready name={name} commit={}",
                        clone.commit
                    ));
                }
                Ok(())
            }
            SchedulerWait::Down(why) => Err(why),
            SchedulerWait::Stopped => {
                Err("the build stopped while it waited for SDScheduler to start".to_owned())
            }
        }
    }

    /// Run the build of `name`'s clone, recording it in `recording` as it
    /// goes, and read the result it wrote.
    #[allow(clippy::too_many_arguments)]
    fn run_build(
        &self,
        name: &RepositoryName,
        trust: RepositoryTrust,
        clone: &ClonedAt,
        seeddesk: &str,
        program: &Path,
        new_commit: bool,
        discard: &seeddesk_wait::Flag,
        recording: &Recording,
    ) -> Result<ResultDocument, String> {
        let worktree = self.paths.worktree();
        let output = self.paths.output(name, trust);
        let log_path = self.paths.log(name, trust);
        fs::create_dir_all(&self.paths.home)
            .map_err(|error| format!("make {}: {error}", self.paths.home.display()))?;
        let _output_directory =
            cleanup::prepare_output(&self.paths.home, &output).map_err(|error| {
                format!(
                    "clear {} without following linked parents: {error}",
                    output.display()
                )
            })?;
        let logs_directory = log_path
            .parent()
            .ok_or_else(|| format!("{} has no directory", log_path.display()))?;
        fs::create_dir_all(logs_directory)
            .map_err(|error| format!("make {}: {error}", logs_directory.display()))?;
        let host_input = output.join(HOST_INPUT_FILE);
        HostInput::new(vec![HostRepository {
            name: name.clone(),
            checkout: clone.directory.clone(),
            base: None,
        }])
        .map_err(|error| error.to_string())?
        .write(&host_input)
        .map_err(|error| format!("write {}: {error}", host_input.display()))?;
        let progress = output.join(PROGRESS_DIRECTORY);
        let trace = progress.join(TRACE_FILE);
        fs::create_dir_all(&progress)
            .and_then(|()| seeddesk_atomic_file::write(&trace, b""))
            .map_err(|error| format!("make {}: {error}", trace.display()))?;
        if !trust.is_external() {
            self.wait_for_scheduler(name, clone, seeddesk, discard)?;
        }
        let attempt = uuid::Uuid::new_v4().simple().to_string();
        log(format!(
            "asset_repositories_build_started name={name} commit={} seeddesk={seeddesk} new_commit={new_commit} attempt={attempt}",
            clone.commit
        ));
        recording.start(
            self.paths,
            &BuildStart {
                attempt: &attempt,
                repository: name,
                commit: seeddesk,
                repository_commit: &clone.commit,
                reasons: &recording.reasons(),
                started_unix_ms: now_unix_ms(),
            },
            &trace,
        );
        self.runner
            .run(&Request {
                repository: name,
                trust,
                clone: &clone.directory,
                worktree: &worktree,
                seeddesk,
                program,
                host_input: &host_input,
                output: &output,
                log: &log_path,
                new_commit,
                discard,
                progress: &progress,
                progressed: &|| recording.progressed(name),
            })
            .and_then(|()| read_result(&output.join(RESULT_FILE)))
            .map_err(|error| why_no_result(error, trust, &output, &log_path))
    }
}

/// Returns why a build left no result: FAILURE_FILE or tail of log for co-dev repos. For external
/// repos, returns error alone because their output and logs are untrusted.
fn why_no_result(error: String, trust: RepositoryTrust, output: &Path, log: &Path) -> String {
    if trust.is_external() {
        return error;
    }
    match handed_reason(output).or_else(|| last_words(log)) {
        Some(said) => format!("{error}\n{said}"),
        None => error,
    }
}

fn handed_reason(output: &Path) -> Option<String> {
    #[derive(Deserialize)]
    struct Failure {
        schema: u32,
        reason: String,
    }
    let bytes = read_bounded(&output.join(FAILURE_FILE), MAX_FAILURE_BYTES).ok()??;
    let failure = serde_json::from_slice::<Failure>(&bytes).ok()?;
    let reason = failure.reason.trim();
    if failure.schema != FAILURE_SCHEMA || reason.is_empty() {
        return None;
    }
    let mut end = reason.len().min(MAX_FAILURE_REASON_BYTES);
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    Some(reason[..end].to_owned())
}

/// The end of what a build printed, whole lines only, or `None` when it
/// printed nothing that can be read.
fn last_words(log: &Path) -> Option<String> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let mut file = fs::File::open(log).ok()?;
    let length = file.metadata().ok()?.len();
    let start = length.saturating_sub(NO_VERDICT_LOG_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(NO_VERDICT_LOG_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let whole = match (start, text.find('\n')) {
        (0, _) | (_, None) => &text[..],
        (_, Some(end)) => &text[end + 1..],
    };
    let whole = whole.trim();
    (!whole.is_empty()).then(|| whole.to_owned())
}

fn canonical_commit(canonical: &Path, common: &Path) -> Result<String, String> {
    if let Some(commit) = crate::canonical_source::read_head_without_git(common) {
        return Ok(commit);
    }
    let head = crate::checkout_git_stdout(
        canonical,
        &["rev-parse", "--verify", "HEAD^{commit}"],
        "read canonical's committed HEAD for the asset repository builder",
    )
    .map_err(|error| format!("{error:#}"))?;
    Ok(head.trim().to_owned())
}

pub(super) fn clone_state(
    locations: &Locations,
    setup: GitSetup,
    directory: &Path,
) -> Result<Option<(String, bool)>, String> {
    let head = git(
        locations,
        setup,
        Some(directory),
        ["rev-parse", "--quiet", "--verify", "HEAD^{commit}"].map(OsStr::new),
        LOCAL_GIT_TIMEOUT,
    )
    .map_err(|error| error.to_string())?;
    let commit = String::from_utf8_lossy(&head.stdout).trim().to_owned();
    if !head.status.success() {
        if commit.is_empty() && head.stderr.is_empty() {
            return Ok(None);
        }
        return Err(String::from_utf8_lossy(&head.stderr).trim().to_owned());
    }
    // The question the job model asks before it takes a checkout as a commit.
    let status = text(git(
        locations,
        setup,
        Some(directory),
        [
            "--no-optional-locks",
            "status",
            "--porcelain",
            "--untracked-files=normal",
        ]
        .map(OsStr::new),
        LOCAL_GIT_TIMEOUT,
    ))?;
    Ok(Some((commit, status.trim().is_empty())))
}

/// Lists app IDs at commit (non-hidden top-level dirs with seeddesk-app.toml, matching
/// scripts/app_location.py). Directories whose names are not app IDs are omitted since they can
/// never be installed.
fn apps_at(
    locations: &Locations,
    name: &RepositoryName,
    trust: RepositoryTrust,
    directory: &Path,
    commit: &str,
) -> Result<BTreeSet<String>, String> {
    let source = super::committed_assets::Committed::open(locations, directory, commit)?;
    let discovered = seeddesk_asset_repositories::assets::discover_source(&source)?;
    for problem in &discovered.problems {
        log(format!(
            "asset_repositories_package_invalid name={name} directory={} reason={}",
            repository_text(trust, &problem.directory.to_string_lossy()),
            repository_text(trust, &problem.message)
        ));
    }
    use seeddesk_asset_repositories::assets::{AssetKind, Source, APP_MANIFEST};
    let mut apps = discovered
        .packages
        .into_iter()
        .filter(|package| package.kind == AssetKind::Application)
        .map(|package| package.id)
        .filter(|id| valid_repository_app_id(id))
        .collect::<BTreeSet<_>>();
    // Fail malformed existing app packages instead of treating them as removed and uninstalling the
    // last good app.
    for problem in discovered.problems {
        if source
            .kind(&problem.directory.join(APP_MANIFEST))?
            .is_some()
        {
            if let Some(id) = problem
                .directory
                .to_str()
                .filter(|id| valid_repository_app_id(id))
            {
                apps.insert(id.to_owned());
            }
        }
    }
    Ok(apps)
}

/// What `scripts/asset_repository_build.py` writes.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultDocument {
    schema: u32,
    repository: String,
    seeddesk: String,
    commit: Option<String>,
    #[serde(default)]
    catalog: Option<PathBuf>,
    #[serde(default)]
    applications: Option<BTreeMap<String, AppResult>>,
    #[serde(default)]
    failed: Option<FailureDocument>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AppResult {
    #[serde(default)]
    executable: Option<PathBuf>,
    #[serde(default)]
    build_inputs: Option<String>,
    #[serde(default)]
    failed: Option<FailureDocument>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FailureDocument {
    message: String,
    #[serde(default)]
    detail: Option<String>,
}

impl From<FailureDocument> for BuildFailure {
    fn from(failure: FailureDocument) -> Self {
        Self {
            message: failure.message,
            detail: failure.detail,
        }
    }
}

fn read_bounded(path: &Path, limit: u64) -> Result<Option<Vec<u8>>, String> {
    use std::io::Read as _;
    let file = match fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("open {}: {error}", path.display())),
    };
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("read {}: {error}", path.display()))?;
    if bytes.len() as u64 > limit {
        return Err(format!("{} is larger than {limit} bytes", path.display()));
    }
    Ok(Some(bytes))
}

fn read_result(path: &Path) -> Result<ResultDocument, String> {
    let bytes = read_bounded(path, MAX_RESULT_BYTES)?
        .ok_or_else(|| "the build ended without writing its result".to_owned())?;
    serde_json::from_slice(&bytes).map_err(|error| format!("its result cannot be read: {error}"))
}

fn outcome_of(
    result: ResultDocument,
    name: &RepositoryName,
    trust: RepositoryTrust,
    seeddesk: &str,
    commit: &str,
    apps: &BTreeSet<String>,
    paths: &BuilderPaths,
) -> Result<BuildOutcome, String> {
    if result.schema != RESULT_SCHEMA {
        return Err(format!("the result is format {}", result.schema));
    }
    if result.repository != name.as_str()
        || result.seeddesk != seeddesk
        || result.commit.as_deref() != Some(commit)
    {
        return Err(format!(
            "the result describes {} at {:?} against SeedDesk {}, not {name} at {commit} against {seeddesk}",
            result.repository, result.commit, result.seeddesk
        ));
    }
    let applications = match (result.failed, result.applications) {
        (Some(failure), None) => return Ok(BuildOutcome::Failed(failure.into())),
        (None, Some(applications)) => applications,
        _ => return Err("the result says neither what was built nor why nothing was".to_owned()),
    };
    let payload_root = match trust {
        RepositoryTrust::CoDev => paths.worktree().join("target"),
        RepositoryTrust::External => paths.output(name, trust).join(EXTERNAL_ARTIFACTS_DIRECTORY),
    };
    let mut outcomes = BTreeMap::new();
    let mut built = false;
    for (identifier, outcome) in applications {
        if !apps.contains(&identifier) {
            // An app SeedDesk can never install, or one no handover names.
            continue;
        }
        let outcome = match (outcome.executable, outcome.failed) {
            (Some(executable), None) => {
                if !built_in_directory(&payload_root, &executable) {
                    return Err(format!(
                        "the payload of {identifier} is not a file the build made: {}",
                        executable.display()
                    ));
                }
                built = true;
                let build_inputs = outcome.build_inputs.ok_or_else(|| {
                    format!("the payload of {identifier} has no build-input identity")
                })?;
                if !super::installer::valid_build_inputs(&build_inputs) {
                    return Err(format!(
                        "the build-input identity of {identifier} is not a job key"
                    ));
                }
                AppBuild::Built {
                    executable,
                    build_inputs,
                }
            }
            (None, Some(failure)) => AppBuild::Failed(failure.into()),
            _ => {
                return Err(format!(
                    "the result says neither what {identifier} built nor why it did not"
                ))
            }
        };
        outcomes.insert(identifier, outcome);
    }
    for identifier in apps {
        outcomes.entry(identifier.clone()).or_insert_with(|| {
            AppBuild::Failed(BuildFailure {
                message: "SeedDesk's build did not reach it".to_owned(),
                detail: None,
            })
        });
    }
    let catalog = match (result.catalog, built) {
        (Some(catalog), true) => {
            if catalog != paths.output(name, trust).join(CATALOG_FILE) {
                return Err(format!(
                    "the result names a catalog elsewhere: {}",
                    catalog.display()
                ));
            }
            Some(catalog)
        }
        (None, false) => None,
        (Some(_), false) => return Err("the result names a catalog of no app".to_owned()),
        (None, true) => return Err("the result names no catalog of the apps it built".to_owned()),
    };
    Ok(BuildOutcome::Applications {
        catalog,
        applications: outcomes,
    })
}

/// Checks that path is a regular file below directory with no symlink traversal. Guarantees
/// installs copy nothing outside worktree/target (co-dev) or output/artifacts (external).
fn built_in_directory(directory: &Path, path: &Path) -> bool {
    let real = |path: &Path| fs::symlink_metadata(path).is_ok_and(|found| found.is_dir());
    if !real(directory) {
        return false;
    }
    let relative = if let Ok(rel) = path.strip_prefix(directory) {
        rel.to_owned()
    } else {
        let Some(rel) = fs::canonicalize(directory)
            .ok()
            .and_then(|base| path.strip_prefix(base).ok().map(Path::to_owned))
        else {
            return false;
        };
        rel
    };
    let mut current = directory.to_owned();
    let mut components = relative.components().peekable();
    while let Some(component) = components.next() {
        let std::path::Component::Normal(component) = component else {
            return false;
        };
        current.push(component);
        let reached = if components.peek().is_some() {
            real(&current)
        } else {
            fs::symlink_metadata(&current).is_ok_and(|found| found.is_file())
        };
        if !reached {
            return false;
        }
    }
    current != directory
}

pub fn start_builder(
    canonical: PathBuf,
    stop: Arc<seeddesk_wait::Flag>,
    scheduler: Option<Arc<SchedulerReadiness>>,
) -> Option<thread::JoinHandle<()>> {
    let started = Locations::of_this_user()
        .map_err(|error| error.to_string())
        .and_then(|locations| {
            crate::resolve_canonical_repository(&canonical)
                .map_err(|error| format!("{error:#}"))
                .map(|(canonical, common)| (locations, canonical, common))
        })
        .and_then(|(locations, canonical, common)| {
            thread::Builder::new()
                .name("mutator-asset-repository-builds".to_owned())
                .spawn(move || {
                    run_builder(&locations, &canonical, &common, &stop, scheduler.as_deref())
                })
                .map_err(|error| error.to_string())
        });
    match started {
        Ok(handle) => Some(handle),
        Err(error) => {
            log(format!(
                "asset_repositories_builder_unavailable reason={}",
                own_text(&error)
            ));
            None
        }
    }
}

fn run_builder(
    locations: &Locations,
    canonical: &Path,
    common: &Path,
    stop: &seeddesk_wait::Flag,
    scheduler: Option<&SchedulerReadiness>,
) {
    let paths = BuilderPaths::of(common);
    let runner = sandbox::Sandboxed {
        paths: &paths,
        locations,
        stop,
    };
    let hand_over = |build: &RepositoryBuild| super::installer::hand_over(build, canonical, stop);
    let investigate = |investigation: &investigations::Investigation| {
        investigations::prepare(canonical, investigation).map_err(|error| format!("{error:#}"))
    };
    let stopping = || stop.is_raised();
    let builder = Builder {
        locations,
        canonical,
        paths: &paths,
        runner: &runner,
        hand_over: &hand_over,
        investigate: &investigate,
        stopping: &stopping,
        scheduler: scheduler.map(|readiness| SchedulerGate { readiness, stop }),
    };
    let mut memory = Memory::default();
    let mut held = None;
    thread::scope(|scope| {
        let mut builds = match Builds::new(scope) {
            Ok(builds) => builds,
            Err(error) => {
                log(format!(
                    "asset_repositories_builder_unavailable reason={}",
                    own_text(&error.to_string())
                ));
                return;
            }
        };
        while !stop.is_raised() {
            // Watching starts before the look, so a change during the pass
            // wakes the wait after it.
            let changes = watch(locations, common);
            let theme_look = super::theme_installer::keep(locations, now_unix_ms());
            let pass = builder.pass_if_alone(&mut held, &mut memory, &mut builds, now_unix_ms());
            let mut waited = vec![
                (stop.as_fd(), seeddesk_wait::Interest::Readable),
                (builds.as_fd(), seeddesk_wait::Interest::Readable),
            ];
            waited.extend(
                changes
                    .iter()
                    .map(|changes| (changes.as_fd(), seeddesk_wait::Interest::Readable)),
            );
            // A cadence that only says when to look again: a build that came
            // to no verdict may be tried again, and a clone a landing moved by
            // a means no watch saw is found.
            if let Err(error) = seeddesk_wait::first_ready(
                &waited,
                &seeddesk_wait::Once::after(pass.next_look.min(theme_look)),
            ) {
                log(format!(
                    "asset_repositories_builder_stopped reason={}",
                    own_text(&error.to_string())
                ));
                break;
            }
        }
        // Stopping kills every build's sandbox; record how each ended.
        builder.settle(&mut memory, &mut builds, now_unix_ms());
    });
}

/// Watches canonical refs, config, store entries (new clones, fetch status), and each clone's .git
/// dir (branch moves). Returns empty if nothing can be watched so the builder falls back to cadence
/// polling.
fn watch(locations: &Locations, common: &Path) -> Vec<seeddesk_wait::Changes> {
    let changes = match crate::canonical_source::watch_canonical_references(common) {
        Ok(changes) => changes,
        Err(error) => {
            log(format!(
                "asset_repositories_builder_watch_unavailable reason={}",
                own_text(&error.to_string())
            ));
            return Vec::new();
        }
    };
    let _ = fs::create_dir_all(locations.configuration_directory());
    let _ = changes.watch(locations.configuration_directory());
    let mut watches = Vec::new();
    if changes.watch(locations.store()).is_ok() {
        if let Ok(configuration) = configuration::read(locations) {
            for entry in &configuration.repositories {
                let git_directory = locations.clone_directory(&entry.name).join(".git");
                if git_directory.is_dir() {
                    if let Ok(references) =
                        crate::canonical_source::watch_canonical_references(&git_directory)
                    {
                        watches.push(references);
                    }
                }
            }
        }
    }
    watches.push(changes);
    watches
}

#[cfg(test)]
mod tests;

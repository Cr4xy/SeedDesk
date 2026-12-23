//! The Release Gate: checks the person runs on canonical's newest commit with
//! one press (or in continuous loop mode), and what each run left.
//!
//! `config/release_checks.json` in canonical's newest commit lists the checks:
//! a name and a line of description in each language, whether the person may
//! ask for several runs, and the commands one run executes. Starting a check
//! (or enabling its continuous loop) brings that check's own detached worktree
//! below `<git common dir>/seeddesk/release-checks/worktrees/` to canonical's
//! newest commit and starts `scripts/release_checks.py supervise` from it in a
//! protected sandbox, at the Release Gate's `SDScheduler` tier below every
//! chat. The supervisor outlives this window. It writes each run below
//! `release-checks/runs/<run>/`, which every chat's sandbox is shown
//! read-only, so a chat asked about failures reads the same records, output
//! and artifacts the page shows (`python3 scripts/release_checks.py failures`
//! / `show RUN`).
//!
//! A check's colour reflects its decisive outcomes (`passed` or `failed`) on
//! canonical's newest commit: green when only passes were recorded on it,
//! orange when both passes and failures were recorded on it, red when only
//! failures were recorded on it (or when nothing finished on canonical's
//! newest commit and the newest older decisive run failed), yellow when
//! nothing finished on canonical's newest commit and the newest older decisive
//! run passed, and grey when none of its runs ever finished.

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs, io,
    os::unix::net::UnixListener,
    path::{Path, PathBuf},
};

use crate::ChatWorkspace;

/// Below the shared SeedDesk state directory. `scripts/release_checks.py`
/// names the same place as `HOME_RELATIVE`.
pub const HOME_DIRECTORY: &str = "release-checks";
pub const RUNS_DIRECTORY: &str = "runs";
pub const LOOPS_DIRECTORY: &str = "loops";
pub const STATS_DIRECTORY: &str = "stats";
const WORKTREES_DIRECTORY: &str = "worktrees";
const CACHE_DIRECTORY: &str = "cache";
pub const RECORD_FILE: &str = "run.json";
pub const SUPERVISOR_LOG: &str = "supervisor.log";
pub const INTERRUPTED_DETAIL: &str =
    "The run's supervisor ended without finishing it, for example because the computer restarted.";
const CHECKS_FILE: &str = "config/release_checks.json";
const SCRIPT: &str = "scripts/release_checks.py";
const CHECKS_SCHEMA: u32 = 1;
const RECORD_SCHEMA: u32 = 1;
const LOOP_SCHEMA: u32 = 1;
const STATS_SCHEMA: u32 = 1;
const MAX_CHECKS_BYTES: usize = 256 * 1024;
const MAX_RECORD_BYTES: u64 = 2 * 1024 * 1024;
const MAX_AUX_BYTES: u64 = 256 * 1024;
/// The most run directories one read looks at; kept failed runs on canonical's
/// newest commit are never pruned, so allow headroom across all checks.
const MAX_RUNS_READ: usize = 4096;
/// How many newest decisive/active runs appear in a check's cross-commit
/// timeline strip.
pub const RECENT_HISTORY_LIMIT: usize = 15;
/// How many newest failed runs keep full heavy artifacts on disk; older failed
/// runs keep `run.json`, step logs and failure lines.
pub const KEPT_FAILED_ARTIFACTS: usize = 10;
/// Grace window before reconciling a `want.enabled=true` file with no live
/// supervisor (prevents clearing intent while `set_loop(true)` is still
/// preparing the worktree and spawning the supervisor).
const LOOP_START_GRACE_MS: u64 = 120_000;
/// The most runs one press may ask for; `scripts/release_checks.py` holds the
/// same bound as `MAX_RUNS`.
pub const MAX_RUNS: u32 = 20;
/// The first part of the holder name a check's supervisor holds the asset
/// repositories' clones under.
const HOLDER: &str = "release-check";
pub const REQUEST_KIND: &str = "release_gate";

/// One check `config/release_checks.json` declares, held to the same fields
/// `scripts/release_checks.py` requires, so a check the page shows is one its
/// supervisor runs.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Check {
    pub id: String,
    name: BTreeMap<String, String>,
    description: BTreeMap<String, String>,
    #[serde(default)]
    pub repeatable: bool,
    /// The commands, which only the supervisor reads.
    #[serde(default, rename = "steps")]
    _steps: serde_json::Value,
}

impl Check {
    pub fn name(&self, language: &str) -> &str {
        localized(&self.name, language).unwrap_or(&self.id)
    }

    pub fn description(&self, language: &str) -> &str {
        localized(&self.description, language).unwrap_or("")
    }
}

fn localized<'a>(texts: &'a BTreeMap<String, String>, language: &str) -> Option<&'a str> {
    texts
        .get(language)
        .or_else(|| texts.get("en"))
        .map(String::as_str)
}

#[derive(Deserialize)]
struct ChecksFile {
    schema: u32,
    checks: Vec<Check>,
}

pub fn parse_checks(bytes: &[u8]) -> Result<Vec<Check>> {
    let file: ChecksFile =
        serde_json::from_slice(bytes).context("read config/release_checks.json")?;
    ensure!(
        file.schema == CHECKS_SCHEMA,
        "config/release_checks.json is schema {}, which this Mutator does not read",
        file.schema
    );
    for (index, check) in file.checks.iter().enumerate() {
        ensure!(
            !file.checks[..index]
                .iter()
                .any(|earlier| earlier.id == check.id),
            "config/release_checks.json declares the check {} twice",
            check.id
        );
        ensure!(
            valid_check_id(&check.id),
            "config/release_checks.json declares a check whose id is not lowercase letters, digits and dashes"
        );
        ensure!(
            check
                .name
                .get("en")
                .is_some_and(|name| !name.trim().is_empty()),
            "the check {} in config/release_checks.json has no English name",
            check.id
        );
    }
    Ok(file.checks)
}

pub fn valid_check_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !id.starts_with('-')
}

/// Matches `RUN_ID` in `scripts/release_checks.py`:
/// `YYYYMMDDTHHMMSSZ-<check>-<6 lowercase hex>`.
pub fn valid_run_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    // 16 timestamp + '-' + 1..=64 check + '-' + 6 hex = 25..=88 bytes.
    if !(25..=88).contains(&bytes.len()) {
        return false;
    }
    if !bytes[0..8].iter().all(u8::is_ascii_digit)
        || bytes[8] != b'T'
        || !bytes[9..15].iter().all(u8::is_ascii_digit)
        || bytes[15] != b'Z'
        || bytes[16] != b'-'
    {
        return false;
    }
    let suffix_dash = bytes.len() - 7;
    if bytes[suffix_dash] != b'-' {
        return false;
    }
    if !bytes[suffix_dash + 1..]
        .iter()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte))
    {
        return false;
    }
    let check = &bytes[17..suffix_dash];
    (1..=64).contains(&check.len())
        && check
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

pub fn run_directory(home: &Path, run_id: &str) -> PathBuf {
    home.join(RUNS_DIRECTORY).join(run_id)
}

pub fn run_record_path(home: &Path, run_id: &str) -> PathBuf {
    run_directory(home, run_id).join(RECORD_FILE)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Running,
    Passed,
    Failed,
    Cancelled,
    Interrupted,
}

impl RunState {
    pub const fn decisive(self) -> bool {
        matches!(self, Self::Passed | Self::Failed)
    }

    pub const fn settled(self) -> bool {
        !matches!(self, Self::Running)
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Step {
    #[serde(default)]
    pub command: Vec<String>,
    pub exit_code: Option<i32>,
    /// The command's whole output, relative to the run's directory.
    pub log: Option<String>,
    /// What the command left in the worktree, relative to the run's directory.
    pub artifacts: Option<String>,
    #[serde(default)]
    pub artifacts_pruned: bool,
    #[serde(default)]
    pub failures: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Attempt {
    pub number: u32,
    pub state: String,
    #[serde(default)]
    pub steps: Vec<Step>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Run {
    pub schema: u32,
    pub run_id: String,
    pub check: String,
    #[serde(default)]
    pub name: Option<String>,
    pub commit: String,
    #[serde(default = "one")]
    pub runs: u32,
    #[serde(default)]
    pub continuous: bool,
    #[serde(default)]
    pub artifacts_pruned: bool,
    pub state: RunState,
    pub requested_unix_ms: u64,
    pub started_unix_ms: Option<u64>,
    pub finished_unix_ms: Option<u64>,
    pub supervisor_pid: Option<i32>,
    pub detail: Option<String>,
    #[serde(default)]
    pub attempts: Vec<Attempt>,
}

const fn one() -> u32 {
    1
}

impl Run {
    pub fn when_unix_ms(&self) -> u64 {
        self.finished_unix_ms
            .or(self.started_unix_ms)
            .unwrap_or(self.requested_unix_ms)
    }

    pub fn failed_step(&self) -> Option<&Step> {
        self.attempts
            .iter()
            .flat_map(|attempt| &attempt.steps)
            .find(|step| step.exit_code.is_some_and(|code| code != 0))
    }

    /// Count decisive `(passed, failed)` outcomes contributed by this run.
    pub fn outcome_counts(&self) -> (u64, u64) {
        if !self.state.decisive() {
            return (0, 0);
        }
        let passed = self
            .attempts
            .iter()
            .filter(|attempt| attempt.state == "passed")
            .count() as u64;
        let failed = self
            .attempts
            .iter()
            .filter(|attempt| attempt.state == "failed")
            .count() as u64;
        if passed == 0 && failed == 0 {
            return match self.state {
                RunState::Passed => (1, 0),
                RunState::Failed => (0, 1),
                _ => (0, 0),
            };
        }
        if self.state == RunState::Failed && failed == 0 {
            return (passed, 1);
        }
        (passed, failed)
    }

    pub fn is_mixed(&self) -> bool {
        let (passed, failed) = self.outcome_counts();
        passed > 0 && failed > 0
    }

    pub fn all_failures(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(detail) = &self.detail {
            out.push(detail.clone());
        }
        for attempt in &self.attempts {
            for step in &attempt.steps {
                out.extend(step.failures.iter().cloned());
            }
        }
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Colour {
    /// No run of the check ever passed or failed.
    Grey,
    /// Only passing decisive runs were recorded on canonical's newest commit.
    Green,
    /// No run finished on canonical's newest commit; the last decisive run passed on an older commit.
    Yellow,
    /// Both passing and failing decisive outcomes were recorded on canonical's newest commit.
    Orange,
    /// Only failing decisive runs on canonical's newest commit, or the last older decisive run failed.
    Red,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitCounts {
    #[serde(default)]
    pub passed: u64,
    #[serde(default)]
    pub failed: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoopPhase {
    #[default]
    Off,
    Running,
    Backoff,
    /// Continuous loop was switched off while an iteration is still finishing.
    StoppingAfterRun,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoopStatus {
    pub enabled: bool,
    pub phase: LoopPhase,
    pub supervisor_pid: Option<i32>,
    pub consecutive_failures: u32,
    pub backoff_seconds: u64,
    pub next_run_unix_ms: Option<u64>,
    pub detail: Option<String>,
}

impl LoopStatus {
    pub const fn is_active(&self) -> bool {
        !matches!(self.phase, LoopPhase::Off)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryDot {
    pub run_id: String,
    pub commit: String,
    pub state: RunState,
    pub mixed: bool,
    pub on_canonical: bool,
    pub when_unix_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Standing {
    pub check: Check,
    pub colour: Colour,
    /// The last run that passed or failed.
    pub last: Option<Run>,
    /// The newest failed run on canonical's newest commit, if any.
    pub last_failed_on_head: Option<Run>,
    /// Every kept failed run on canonical's newest commit, newest first.
    pub failed_on_head: Vec<Run>,
    /// Exact decisive passed/failed counts on canonical's newest commit
    /// (kept runs plus pruned stats).
    pub head_counts: CommitCounts,
    /// Up to 15 newest decisive and running runs across commits, oldest first.
    pub recent_history: Vec<HistoryDot>,
    pub active: Option<Run>,
    pub loop_status: LoopStatus,
    /// Every kept run of the check, newest first.
    pub history: Vec<Run>,
}

/// A check's standing among `runs`, which are newest first.
pub fn standing(check: &Check, runs: &[Run], canonical: Option<&str>) -> Standing {
    standing_with_details(
        check,
        runs,
        canonical,
        CommitCounts::default(),
        LoopStatus::default(),
    )
}

pub fn standing_with_details(
    check: &Check,
    runs: &[Run],
    canonical: Option<&str>,
    pruned_on_head: CommitCounts,
    loop_status: LoopStatus,
) -> Standing {
    let history = runs
        .iter()
        .filter(|run| run.check == check.id)
        .cloned()
        .collect::<Vec<_>>();
    let last = history.iter().find(|run| run.state.decisive()).cloned();
    let active = history
        .iter()
        .find(|run| run.state == RunState::Running)
        .cloned();
    let mut head_counts = if canonical.is_some() {
        pruned_on_head
    } else {
        CommitCounts::default()
    };
    let mut failed_on_head = Vec::new();
    let mut recent_history = Vec::new();
    for run in &history {
        if let Some(head) = canonical {
            if run.commit == head && run.state.decisive() {
                let (passed, failed) = run.outcome_counts();
                head_counts.passed = head_counts.passed.saturating_add(passed);
                head_counts.failed = head_counts.failed.saturating_add(failed);
                if run.state == RunState::Failed {
                    failed_on_head.push(run.clone());
                }
            }
        }
        if recent_history.len() < RECENT_HISTORY_LIMIT
            && (run.state.decisive() || run.state == RunState::Running)
        {
            recent_history.push(HistoryDot {
                run_id: run.run_id.clone(),
                commit: run.commit.clone(),
                state: run.state,
                mixed: run.is_mixed(),
                on_canonical: canonical.is_some_and(|head| run.commit == head),
                when_unix_ms: run.when_unix_ms(),
            });
        }
    }
    recent_history.reverse();
    let last_failed_on_head = failed_on_head.first().cloned();
    let colour = if canonical.is_some() && (head_counts.passed > 0 || head_counts.failed > 0) {
        if head_counts.passed > 0 && head_counts.failed > 0 {
            Colour::Orange
        } else if head_counts.failed > 0 {
            Colour::Red
        } else {
            Colour::Green
        }
    } else {
        match &last {
            None => Colour::Grey,
            Some(run) if run.state == RunState::Failed => Colour::Red,
            Some(run) if Some(run.commit.as_str()) == canonical => Colour::Green,
            Some(_) => Colour::Yellow,
        }
    };
    Standing {
        check: check.clone(),
        colour,
        last,
        last_failed_on_head,
        failed_on_head,
        head_counts,
        recent_history,
        active,
        loop_status,
        history,
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReleaseGateView {
    pub canonical: Option<String>,
    pub home: PathBuf,
    pub checks: Vec<Standing>,
    /// What real hardware showed beside the checks; it changes no check's
    /// colour. [`read_view`] leaves it unread: an open page's
    /// [`crate::hardware_evidence::Reader`] fills it in.
    pub hardware: Option<crate::hardware_evidence::HardwareEvidence>,
}

impl ReleaseGateView {
    pub fn standing(&self, id: &str) -> Option<&Standing> {
        self.checks.iter().find(|standing| standing.check.id == id)
    }

    pub fn run_directory(&self, run: &Run) -> PathBuf {
        self.home.join(RUNS_DIRECTORY).join(&run.run_id)
    }
}

/// Read the checks canonical's newest commit declares and every kept run.
/// A run recorded as under way whose supervisor is gone is recorded as
/// interrupted, so a chat reading the record sees it too.
pub fn read_view(project: &Path, shared: &Path) -> Result<ReleaseGateView> {
    let (canonical, head, _) = ChatWorkspace::canonical_base(project)?;
    let checks = read_checks(&canonical, &head)?;
    let home = shared.join(HOME_DIRECTORY);
    let mut runs = read_runs(&home)?;
    for run in &mut runs {
        reconcile_run(&home, run);
    }
    let mut standings = Vec::with_capacity(checks.len());
    for check in &checks {
        let active = runs
            .iter()
            .find(|run| run.check == check.id && run.state == RunState::Running);
        let pruned_on_head = read_pruned_counts_for_commit(&home, &check.id, &head);
        let loop_status = read_and_reconcile_loop(&home, &check.id, active);
        standings.push(standing_with_details(
            check,
            &runs,
            Some(&head),
            pruned_on_head,
            loop_status,
        ));
    }
    Ok(ReleaseGateView {
        checks: standings,
        canonical: Some(head),
        home,
        hardware: None,
    })
}

pub fn read_checks_for_project(project: &Path) -> Result<Vec<Check>> {
    let (canonical, head, _) = ChatWorkspace::canonical_base(project)?;
    read_checks(&canonical, &head)
}

pub fn read_run(home: &Path, run_id: &str) -> Result<Option<Run>> {
    ensure!(
        valid_run_id(run_id),
        "{run_id} is not a valid Release Gate run_id"
    );
    let path = run_record_path(home, run_id);
    let Some(bytes) =
        crate::flake_hunt::read_bounded(&path, MAX_RECORD_BYTES, "a Release Gate run")?
    else {
        return Ok(None);
    };
    let run: Run = serde_json::from_slice(&bytes)
        .with_context(|| format!("parse Release Gate run record {}", path.display()))?;
    ensure!(
        run.schema == RECORD_SCHEMA,
        "Release Gate run {run_id} uses unsupported schema {}",
        run.schema
    );
    ensure!(
        run.run_id == run_id,
        "Release Gate run record {} names run_id {} instead of {run_id}",
        path.display(),
        run.run_id
    );
    Ok(Some(run))
}

/// Reconcile a `Running` record whose supervisor is no longer live into
/// `Interrupted` (or `Failed` when an earlier attempt already failed),
/// refreshing `run` from the written or concurrently settled `run.json`.
pub fn reconcile_run(home: &Path, run: &mut Run) {
    if run.state != RunState::Running
        || run
            .supervisor_pid
            .is_some_and(|pid| live_supervisor(pid, &run.check))
    {
        return;
    }
    match record_interrupted(home, &run.run_id) {
        Ok(Some(state)) => {
            if let Ok(Some(updated)) = read_run(home, &run.run_id) {
                *run = updated;
            } else {
                run.state = state;
                if run.detail.is_none() {
                    run.detail = Some(INTERRUPTED_DETAIL.to_owned());
                }
            }
        }
        // The supervisor recorded its verdict meanwhile; refresh from disk.
        Ok(None) => {
            if let Ok(Some(updated)) = read_run(home, &run.run_id) {
                *run = updated;
            }
        }
        Err(error) => {
            let failed = run.attempts.iter().any(|attempt| attempt.state == "failed");
            run.state = if failed {
                RunState::Failed
            } else {
                RunState::Interrupted
            };
            if run.detail.is_none() {
                run.detail = Some(INTERRUPTED_DETAIL.to_owned());
            }
            let _ = crate::diagnostic_line(format!(
                "mutator_release_check_interruption_unrecorded run={} reason={}\n",
                serde_json::to_string(&run.run_id).unwrap_or_default(),
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
            ));
        }
    }
}

fn read_checks(canonical: &Path, head: &str) -> Result<Vec<Check>> {
    let bytes = crate::checkout_git_stdout(
        canonical,
        &["show", &format!("{head}:{CHECKS_FILE}")],
        "read the Release Gate's checks",
    )
    .map_err(|_| {
        anyhow::anyhow!("Canonical's newest commit declares no Release Gate checks yet.")
    })?;
    ensure!(
        bytes.len() <= MAX_CHECKS_BYTES,
        "config/release_checks.json is larger than the Mutator reads"
    );
    parse_checks(bytes.as_bytes())
}

/// Every readable run below `home`, newest first.
pub fn read_runs(home: &Path) -> Result<Vec<Run>> {
    let directory = home.join(RUNS_DIRECTORY);
    let entries = match fs::read_dir(&directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error).context("list the Release Gate's runs"),
    };
    let mut runs = Vec::new();
    for entry in entries.take(MAX_RUNS_READ) {
        let entry = entry.context("list the Release Gate's runs")?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let path = entry.path().join(RECORD_FILE);
        let Ok(Some(bytes)) =
            crate::flake_hunt::read_bounded(&path, MAX_RECORD_BYTES, "a Release Gate run")
        else {
            continue;
        };
        let Ok(run) = serde_json::from_slice::<Run>(&bytes) else {
            continue;
        };
        if run.schema == RECORD_SCHEMA && run.run_id == name {
            runs.push(run);
        }
    }
    runs.sort_by(|left, right| {
        (right.requested_unix_ms, &right.run_id).cmp(&(left.requested_unix_ms, &left.run_id))
    });
    Ok(runs)
}

/// Whether `pid` is a live supervisor of a run of `check`: a recycled PID,
/// or another check's supervisor, is not.
pub fn live_supervisor(pid: i32, check: &str) -> bool {
    pid > 1
        && fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|command| {
            let words = command.split(|byte| *byte == 0).collect::<Vec<_>>();
            words
                .iter()
                .any(|word| String::from_utf8_lossy(word).ends_with("release_checks.py"))
                && words.contains(&b"supervise".as_slice())
                && words
                    .windows(2)
                    .any(|pair| pair[0] == b"--check" && pair[1] == check.as_bytes())
        })
}

/// Record a run under way whose supervisor is gone as interrupted, or as
/// failed when one of its runs had already failed, and answer the state it
/// recorded; `None` when the run was no longer under way.
fn record_interrupted(home: &Path, run_id: &str) -> Result<Option<RunState>> {
    let path = home.join(RUNS_DIRECTORY).join(run_id).join(RECORD_FILE);
    let Some(bytes) =
        crate::flake_hunt::read_bounded(&path, MAX_RECORD_BYTES, "a Release Gate run")?
    else {
        return Ok(None);
    };
    let mut record: serde_json::Value = serde_json::from_slice(&bytes)?;
    if record.get("state").and_then(serde_json::Value::as_str) != Some("running") {
        return Ok(None);
    }
    let failed = record
        .get("attempts")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|attempts| {
            attempts.iter().any(|attempt| {
                attempt.get("state").and_then(serde_json::Value::as_str) == Some("failed")
            })
        });
    let state = if failed {
        RunState::Failed
    } else {
        RunState::Interrupted
    };
    record["state"] = if failed { "failed" } else { "interrupted" }.into();
    record["finished_unix_ms"] = crate::now_unix_ms().into();
    record["detail"] = INTERRUPTED_DETAIL.into();
    seeddesk_atomic_file::write(&path, serde_json::to_vec_pretty(&record)?)
        .context("record the interrupted Release Gate run")?;
    Ok(Some(state))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct LoopWantRecord {
    schema: u32,
    check: String,
    enabled: bool,
    #[serde(default)]
    updated_unix_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct LoopStateRecord {
    schema: u32,
    check: String,
    #[serde(default)]
    supervisor_pid: Option<i32>,
    #[serde(default)]
    continuous: bool,
    state: String,
    #[serde(default)]
    consecutive_failures: u32,
    #[serde(default)]
    backoff_seconds: u64,
    #[serde(default)]
    next_run_unix_ms: Option<u64>,
    #[serde(default)]
    active_run_id: Option<String>,
    #[serde(default)]
    last_run_id: Option<String>,
    #[serde(default)]
    last_commit: Option<String>,
    #[serde(default)]
    updated_unix_ms: u64,
    #[serde(default)]
    detail: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct StatsRecord {
    schema: u32,
    check: String,
    #[serde(default)]
    pruned: BTreeMap<String, CommitCounts>,
}

fn loop_want_path(home: &Path, check: &str) -> PathBuf {
    home.join(LOOPS_DIRECTORY)
        .join(format!("{check}.want.json"))
}

fn loop_state_path(home: &Path, check: &str) -> PathBuf {
    home.join(LOOPS_DIRECTORY)
        .join(format!("{check}.state.json"))
}

fn stats_path(home: &Path, check: &str) -> PathBuf {
    home.join(STATS_DIRECTORY).join(format!("{check}.json"))
}

fn read_pruned_counts_for_commit(home: &Path, check: &str, commit: &str) -> CommitCounts {
    let path = stats_path(home, check);
    let Ok(Some(bytes)) =
        crate::flake_hunt::read_bounded(&path, MAX_AUX_BYTES, "Release Gate stats")
    else {
        return CommitCounts::default();
    };
    let Ok(record) = serde_json::from_slice::<StatsRecord>(&bytes) else {
        return CommitCounts::default();
    };
    if record.schema != STATS_SCHEMA || record.check != check {
        return CommitCounts::default();
    }
    record.pruned.get(commit).copied().unwrap_or_default()
}

fn read_loop_want_record(home: &Path, check: &str) -> Option<LoopWantRecord> {
    let path = loop_want_path(home, check);
    let bytes =
        crate::flake_hunt::read_bounded(&path, MAX_AUX_BYTES, "Release Gate loop want").ok()??;
    let record: LoopWantRecord = serde_json::from_slice(&bytes).ok()?;
    (record.schema == LOOP_SCHEMA && record.check == check).then_some(record)
}

fn write_loop_want(home: &Path, check: &str, enabled: bool) -> Result<()> {
    let loops_dir = crate::create_or_verify_real_subdirectory(
        home,
        Path::new(LOOPS_DIRECTORY),
        "Release Gate loops",
    )?;
    let path = loops_dir.join(format!("{check}.want.json"));
    let record = LoopWantRecord {
        schema: LOOP_SCHEMA,
        check: check.to_owned(),
        enabled,
        updated_unix_ms: crate::now_unix_ms(),
    };
    seeddesk_atomic_file::write(&path, serde_json::to_vec_pretty(&record)?)
        .context("write Release Gate loop preference")?;
    Ok(())
}

fn read_loop_state_record(home: &Path, check: &str) -> Option<LoopStateRecord> {
    let path = loop_state_path(home, check);
    let bytes =
        crate::flake_hunt::read_bounded(&path, MAX_AUX_BYTES, "Release Gate loop state").ok()??;
    let record: LoopStateRecord = serde_json::from_slice(&bytes).ok()?;
    (record.schema == LOOP_SCHEMA && record.check == check).then_some(record)
}

fn record_loop_stopped(home: &Path, check: &str, mut state: LoopStateRecord, detail: &str) {
    state.state = "stopped".to_owned();
    state.active_run_id = None;
    state.backoff_seconds = 0;
    state.next_run_unix_ms = None;
    state.updated_unix_ms = crate::now_unix_ms();
    if state.detail.is_none() {
        state.detail = Some(detail.to_owned());
    }
    if let Ok(bytes) = serde_json::to_vec_pretty(&state) {
        let _ = seeddesk_atomic_file::write(loop_state_path(home, check), bytes);
    }
}

fn read_and_reconcile_loop(home: &Path, check: &str, active: Option<&Run>) -> LoopStatus {
    let mut want = read_loop_want_record(home, check);
    let state = read_loop_state_record(home, check);
    let pid = state
        .as_ref()
        .and_then(|record| record.supervisor_pid)
        .or_else(|| active.and_then(|run| run.supervisor_pid));
    let alive = pid.is_some_and(|pid| live_supervisor(pid, check));
    if !alive {
        let was_live_state = state
            .as_ref()
            .is_some_and(|record| matches!(record.state.as_str(), "running" | "backoff"));
        if let Some(record) = state.clone().filter(|_| was_live_state) {
            record_loop_stopped(home, check, record, INTERRUPTED_DETAIL);
        }
        let now = crate::now_unix_ms();
        let stale_want = want.as_ref().is_some_and(|record| {
            record.enabled
                && (was_live_state
                    || now.saturating_sub(record.updated_unix_ms) >= LOOP_START_GRACE_MS)
        });
        if stale_want {
            let _ = write_loop_want(home, check, false);
            if let Some(record) = &mut want {
                record.enabled = false;
            }
        }
        let detail = state
            .as_ref()
            .filter(|record| record.state == "stopped" || was_live_state)
            .and_then(|record| record.detail.clone());
        return LoopStatus {
            enabled: false,
            phase: LoopPhase::Off,
            supervisor_pid: None,
            consecutive_failures: 0,
            backoff_seconds: 0,
            next_run_unix_ms: None,
            detail,
        };
    }

    let want_enabled = want.as_ref().is_some_and(|record| record.enabled);
    let raw_state = state.as_ref().map(|record| record.state.as_str());
    let was_continuous = state.as_ref().is_some_and(|record| record.continuous);
    let consecutive_failures = state
        .as_ref()
        .map_or(0, |record| record.consecutive_failures);
    let detail = state.as_ref().and_then(|record| record.detail.clone());

    match raw_state {
        Some("backoff") => LoopStatus {
            enabled: want_enabled,
            phase: if want_enabled {
                LoopPhase::Backoff
            } else {
                LoopPhase::StoppingAfterRun
            },
            supervisor_pid: pid,
            consecutive_failures,
            backoff_seconds: state.as_ref().map_or(0, |record| record.backoff_seconds),
            next_run_unix_ms: state.as_ref().and_then(|record| record.next_run_unix_ms),
            detail,
        },
        _ if want_enabled => LoopStatus {
            enabled: true,
            phase: LoopPhase::Running,
            supervisor_pid: pid,
            consecutive_failures,
            backoff_seconds: 0,
            next_run_unix_ms: None,
            detail,
        },
        _ if was_continuous => LoopStatus {
            enabled: false,
            phase: LoopPhase::StoppingAfterRun,
            supervisor_pid: pid,
            consecutive_failures,
            backoff_seconds: 0,
            next_run_unix_ms: None,
            detail,
        },
        _ => LoopStatus {
            enabled: false,
            phase: LoopPhase::Off,
            supervisor_pid: pid,
            consecutive_failures: 0,
            backoff_seconds: 0,
            next_run_unix_ms: None,
            detail: None,
        },
    }
}

fn live_supervisor_pid(standing: &Standing) -> Option<i32> {
    standing
        .active
        .as_ref()
        .and_then(|run| run.supervisor_pid)
        .or(standing.loop_status.supervisor_pid)
        .filter(|pid| live_supervisor(*pid, &standing.check.id))
}

fn signal_supervisor(pid: i32, signal: libc::c_int, what: &str) -> Result<()> {
    if unsafe { libc::kill(pid, signal) } != 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ESRCH) {
            return Err(error).with_context(|| what.to_owned());
        }
    }
    Ok(())
}

/// Hard-stop a running or backing-off check and disable its continuous loop.
pub fn cancel(project: &Path, shared: &Path, check: &str) -> Result<()> {
    let view = read_view(project, shared)?;
    let home = shared.join(HOME_DIRECTORY);
    if home.join(LOOPS_DIRECTORY).is_dir() {
        let _ = write_loop_want(&home, check, false);
    }
    let Some(pid) = view.standing(check).and_then(live_supervisor_pid) else {
        return Ok(());
    };
    signal_supervisor(pid, libc::SIGTERM, "ask the release check to stop")
}

/// Enable or disable continuous loop mode for `check`.
///
/// - Enabling while idle immediately starts a continuous supervisor on
///   canonical's newest commit.
/// - Enabling while a run is already under way marks it to continue looping
///   once the current run finishes.
/// - Disabling performs a soft stop: a currently running iteration finishes
///   cleanly and exits, while a check sleeping in failure backoff exits
///   immediately.
pub fn set_loop(project: &Path, shared: &Path, check: &str, enabled: bool) -> Result<()> {
    let view = read_view(project, shared)?;
    let standing = view
        .standing(check)
        .with_context(|| format!("Canonical's newest commit declares no check {check}."))?;
    let home = crate::create_or_verify_real_subdirectory(
        shared,
        Path::new(HOME_DIRECTORY),
        "Release Gate state",
    )?;
    crate::require_owned_real_directory(&home, "Release Gate state")?;
    let live_pid = live_supervisor_pid(standing);
    write_loop_want(&home, check, enabled)?;
    if enabled {
        if let Some(pid) = live_pid {
            signal_supervisor(pid, libc::SIGUSR1, "notify the release check loop")?;
            return Ok(());
        }
        if let Err(error) = start_supervisor(project, shared, check, 1, true) {
            let _ = write_loop_want(&home, check, false);
            return Err(error);
        }
        Ok(())
    } else {
        if let Some(pid) = live_pid {
            // Wakes a sleeping backoff supervisor right away without interrupting
            // an in-progress run step.
            signal_supervisor(pid, libc::SIGUSR1, "ask the release check loop to pause")?;
        }
        Ok(())
    }
}

/// Skip any remaining failure backoff wait for `check` and start the next
/// iteration right away.
pub fn run_now(project: &Path, shared: &Path, check: &str) -> Result<()> {
    let view = read_view(project, shared)?;
    let standing = view
        .standing(check)
        .with_context(|| format!("Canonical's newest commit declares no check {check}."))?;
    if let Some(pid) = live_supervisor_pid(standing) {
        if standing.loop_status.phase == LoopPhase::Backoff {
            signal_supervisor(pid, libc::SIGUSR2, "wake the release check from backoff")?;
        }
        return Ok(());
    }
    if standing.loop_status.enabled {
        return start_supervisor(project, shared, check, 1, true);
    }
    start_supervisor(project, shared, check, 1, false)
}

/// Refresh `cache/app-repositories-<check>.json` for any currently running or
/// looping check so long-running loops see updated configured asset repositories.
pub fn refresh_live_asset_repositories(shared: &Path, view: &ReleaseGateView) {
    let cache = shared.join(HOME_DIRECTORY).join(CACHE_DIRECTORY);
    if !cache.is_dir() {
        return;
    }
    for standing in &view.checks {
        let Some(pid) = live_supervisor_pid(standing) else {
            continue;
        };
        let Ok(holder_pid) = u32::try_from(pid) else {
            continue;
        };
        let host_input = cache.join(format!("app-repositories-{}.json", standing.check.id));
        if let Err(error) = crate::asset_repositories::gates::write_held_host_input(
            &host_input,
            HOLDER,
            Some(holder_pid),
        ) {
            let _ = crate::diagnostic_line(format!(
                "mutator_release_check_clones_refresh_failed check={} reason={}\n",
                serde_json::to_string(&standing.check.id).unwrap_or_default(),
                serde_json::to_string(&format!("{error:#}")).unwrap_or_default(),
            ));
        }
    }
}

/// Start `check` on canonical's newest commit, `runs` times one after the
/// other. Returns once its supervisor recorded the run.
pub fn start(project: &Path, shared: &Path, check: &str, runs: u32) -> Result<()> {
    start_supervisor(project, shared, check, runs, false)
}

fn start_supervisor(
    project: &Path,
    shared: &Path,
    check: &str,
    runs: u32,
    continuous: bool,
) -> Result<()> {
    let view = read_view(project, shared)?;
    let standing = view
        .standing(check)
        .with_context(|| format!("Canonical's newest commit declares no check {check}."))?;
    ensure!(
        standing.active.is_none() && live_supervisor_pid(standing).is_none(),
        "{} is already running.",
        standing.check.name("en")
    );
    let runs = if continuous {
        1
    } else if standing.check.repeatable {
        runs
    } else {
        1
    };
    ensure!(
        (1..=MAX_RUNS).contains(&runs),
        "A check runs between 1 and {MAX_RUNS} times."
    );
    let home = crate::create_or_verify_real_subdirectory(
        shared,
        Path::new(HOME_DIRECTORY),
        "Release Gate state",
    )?;
    crate::require_owned_real_directory(&home, "Release Gate state")?;
    for directory in [
        WORKTREES_DIRECTORY,
        RUNS_DIRECTORY,
        LOOPS_DIRECTORY,
        STATS_DIRECTORY,
        CACHE_DIRECTORY,
    ] {
        crate::create_or_verify_real_subdirectory(
            &home,
            Path::new(directory),
            "Release Gate state",
        )?;
    }
    let (canonical, head, _) = ChatWorkspace::canonical_base(project)?;
    let worktree = home.join(WORKTREES_DIRECTORY).join(check);
    let git = crate::flake_hunt::keep_detached_worktree(
        &canonical,
        &worktree,
        &head,
        "release check worktree",
    )?;
    // What an earlier run left untracked goes; ignored build output stays
    // for the next build to reuse.
    git.stdout(
        git.tree().clean(&["-f", "-d", "-q"]),
        "clear what an earlier run left in the release check worktree",
    )?;
    crate::flake_hunt::link_shared_vm_cache(&canonical, &worktree)?;
    let script = worktree.join(SCRIPT);
    ensure!(
        script.is_file(),
        "canonical's newest commit has no {SCRIPT} to run"
    );

    // The private readiness socket goes once the supervisor answered; the
    // supervisor itself stays as the namespace's main program.
    let ready = tempfile::tempdir()?;
    let socket = ready.path().join("ready");
    let listener = UnixListener::bind(&socket)?;
    let mut startup_log = tempfile::tempfile()?;
    let common = git.repository().path().to_path_buf();
    let private_git = git.tree().private_path().to_path_buf();
    let compiler_cache = seeddesk_core::sandbox::compiler_cache_directory(&common)?;
    let component_store = crate::workspace::ensure_component_store(&common)?;
    let cache = home.join(CACHE_DIRECTORY);
    let mut writable = vec![
        home.clone(),
        ready.path().to_path_buf(),
        private_git,
        crate::workspace::ensure_vm_acceptance_lock(&common)?,
        compiler_cache.clone(),
        crate::workspace::dependency_record_cache_directory()?,
        crate::workspace::shared_build_cache_directory()?,
        component_store.clone(),
    ];
    let vm_cache = canonical.join("tests/vm/cache");
    if vm_cache.is_dir() {
        writable.push(vm_cache);
    }
    crate::workspace::require_background_work_for_heavy_job("Release Gate check")?;
    if let Some(group) = crate::workspace::delegated_test_worker_group() {
        writable.push(group);
    }
    let account_home =
        seeddesk_core::authentication::identity::by_uid(unsafe { libc::geteuid() })?.home;
    // The clones the check tests, named before it starts and held for its
    // supervisor once it runs.
    let host_input = cache.join(format!("app-repositories-{check}.json"));
    for note in crate::asset_repositories::gates::write_held_host_input(&host_input, HOLDER, None)?
    {
        let _ = crate::diagnostic_line(format!(
            "mutator_release_check_asset_repository_left_out note={}\n",
            serde_json::to_string(&note).unwrap_or_default()
        ));
    }
    let mut readable = Vec::new();
    if let Some(store) = crate::asset_repository_locations()
        .map(|locations| locations.store().to_path_buf())
        .filter(|store| store.is_dir())
    {
        readable.push(store);
    }
    let provider_state_masks = crate::brokered_build_provider_state_masks()?
        .into_iter()
        .filter(|mask| !mask.path.starts_with("/run") && !mask.path.starts_with("/tmp"))
        .collect::<Vec<_>>();
    let mut command = crate::flake_hunt::supervisor_sandbox_command(
        &account_home,
        &common,
        &home,
        writable,
        readable,
        |writable, readable| {
            seeddesk_core::runtime_trust::protected_host_command(
                "python3",
                writable,
                readable,
                |command| crate::append_provider_state_masks(command, &provider_state_masks),
            )
        },
    )?;
    use seeddesk_workflow::sdscheduler_ipc as ipc;
    command
        .env("SEEDDESK_COMPILER_CACHE", compiler_cache)
        .env(
            seeddesk_core::gate_history::COMPONENT_STORE_ENV,
            component_store,
        )
        .env(
            ipc::SOCKET_ENV,
            ipc::repo_socket_path(&common.join("seeddesk")),
        )
        .env(ipc::QUEUE_ENV, ipc::MAIN_QUEUE)
        .env(
            ipc::PRIORITY_ENV,
            ipc::format_priority(&[ipc::APP_TIER_MUTATOR, ipc::TIER_RELEASE_GATE]),
        )
        .env(ipc::REQUEST_KIND_ENV, REQUEST_KIND)
        // Linked worktree builds into its own target and never takes canonical's operation lock;
        // tests every configured asset repository clone at its checked-out commit alongside
        // SeedDesk.
        .env(
            seeddesk_asset_repositories::host_input::ENVIRONMENT,
            &host_input,
        )
        .env("SEEDDESK_TREE_CHECK_CACHE", cache.join("tree-check"))
        .env("XDG_CACHE_HOME", &cache)
        .env_remove(crate::DESKTOP_STARTUP_ID_ENVIRONMENT)
        .env_remove(crate::XDG_ACTIVATION_TOKEN_ENVIRONMENT)
        .arg("-B")
        .arg(&script)
        .arg("--home")
        .arg(&home)
        .arg("supervise")
        .arg("--check")
        .arg(check)
        .arg("--runs")
        .arg(runs.to_string())
        .arg("--commit")
        .arg(&head)
        .arg("--ready-socket")
        .arg(&socket);
    if continuous {
        command.arg("--continuous");
    }
    command
        .current_dir(&worktree)
        .stderr(startup_log.try_clone()?);
    let mut child = crate::flake_hunt::spawn_supervisor(&mut command, "release check")?;
    let supervisor = match crate::flake_hunt::announce_supervisor(
        &listener,
        child.0.as_ref().expect("a started supervisor"),
        "the release check",
        || Ok(()),
    ) {
        Ok(pid) => pid,
        Err(error) => {
            use std::io::{Read, Seek, SeekFrom};
            startup_log.seek(SeekFrom::Start(0))?;
            let mut detail = String::new();
            startup_log.take(4096).read_to_string(&mut detail)?;
            bail!("{error}: {}", detail.trim());
        }
    };
    // The supervisor runs from here on, whatever this answers; a clone it
    // could not hold is still named, as the hunt's are between refreshes.
    if let Err(error) = u32::try_from(supervisor)
        .map_err(anyhow::Error::from)
        .and_then(|supervisor| {
            crate::asset_repositories::gates::write_held_host_input(
                &host_input,
                HOLDER,
                Some(supervisor),
            )
        })
    {
        let _ = crate::diagnostic_line(format!(
            "mutator_release_check_clones_unheld reason={}\n",
            serde_json::to_string(&format!("{error:#}")).unwrap_or_default()
        ));
    }
    std::thread::Builder::new()
        .name("mutator-release-check-supervisor".to_owned())
        .spawn(move || {
            if let Some(mut process) = child.0.take() {
                let _ = process.wait();
            }
        })
        .context("reap the release check's supervisor")?;
    let _ = crate::diagnostic_line(format!(
        "mutator_release_check_started check={} runs={runs} continuous={continuous} commit={head}\n",
        serde_json::to_string(check).unwrap_or_default(),
    ));
    Ok(())
}

#[cfg(test)]
mod tests;

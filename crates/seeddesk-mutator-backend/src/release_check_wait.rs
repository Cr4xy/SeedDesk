//! Parks a provider until Release Gate runs finish; each watched check ID is resolved once at park
//! time to its active `run_id` (refused if none is running) so later unrelated runs cannot satisfy
//! the wait.

use crate::events::mpsc;
use crate::landing_wait::WakeOn;
use crate::release_checks::{self, Run, RunState};
use crate::vm_bridge::{VmPortalOutcome, VmPortalReply};
use crate::AgentModel;
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

pub const TOOL_NAME: &str = "park_until_release_check";
pub const NOTICE_PREFIX: &str = "release-check-wait:";
pub const RESUME_PREFIX: &str = "release-check-wait-resume:";
pub const MAX_WAITED_RUNS: usize = 16;
pub const MAX_CHECK_NAME_BYTES: usize = 128;
pub const MAX_DETAIL_BYTES: usize = 512;
const MAX_FAILURES_PER_RUN: usize = 10;
const MAX_STEP_PATHS_PER_RUN: usize = 12;

pub const DESCRIPTION: &str = "Park until 1–16 Release Gate runs finish (runs: exact run_ids, or check IDs resolved at park time to their active run_id; wake_on: all or any). Answers immediately if already settled. End your turn after parked=true; survives restarts; wakes on completion, person input, or interrupt. Refused while a gate or background subagent runs; never hide an accepted Merge offer. Accepts nothing. No VM grant needed.";

pub fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "runs": {
                "type": "array",
                "minItems": 1,
                "maxItems": MAX_WAITED_RUNS,
                "items": {
                    "type": "string",
                    "minLength": 1,
                    "maxLength": 88
                }
            },
            "wake_on": {
                "type": "string",
                "enum": ["all", "any"],
                "default": "all"
            }
        },
        "required": ["runs"],
        "additionalProperties": false
    })
}

/// Validated arguments of a `park_until_release_check` call before host-side
/// resolution of check IDs to exact active `run_id`s.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseCheckParkArgs {
    pub runs: Vec<String>,
    pub wake_on: WakeOn,
}

pub fn parse(arguments: &Value) -> Result<ReleaseCheckParkArgs> {
    let object = arguments
        .as_object()
        .context("arguments must be an object")?;
    ensure!(
        object.contains_key("runs")
            && object
                .keys()
                .all(|key| matches!(key.as_str(), "runs" | "wake_on")),
        "{TOOL_NAME} accepts only runs and wake_on"
    );
    let wake_on = crate::landing_wait::parse_wake_on(arguments)?;
    let listed = object["runs"]
        .as_array()
        .context("runs must be a list of Release Gate run_ids or check IDs")?;
    ensure!(!listed.is_empty(), "name at least one Release Gate run");
    ensure!(
        listed.len() <= MAX_WAITED_RUNS,
        "a Release Gate wait names at most {MAX_WAITED_RUNS} runs"
    );
    let mut runs = Vec::with_capacity(listed.len());
    for entry in listed {
        let id = entry
            .as_str()
            .context("each entry in runs must be a Release Gate run_id or check ID string")?;
        ensure!(
            valid_target_id(id),
            "{id:?} is neither a valid Release Gate run_id (YYYYMMDDTHHMMSSZ-<check>-<6 hex>) nor a valid check ID"
        );
        if !runs.iter().any(|existing| existing == id) {
            runs.push(id.to_owned());
        }
    }
    validate_target_list(&runs)?;
    Ok(ReleaseCheckParkArgs { runs, wake_on })
}

pub fn valid_target_id(id: &str) -> bool {
    release_checks::valid_run_id(id) || release_checks::valid_check_id(id)
}

pub fn validate_target_list(runs: &[String]) -> Result<()> {
    ensure!(!runs.is_empty(), "name at least one Release Gate run");
    ensure!(
        runs.len() <= MAX_WAITED_RUNS,
        "a Release Gate wait names at most {MAX_WAITED_RUNS} runs"
    );
    for (index, id) in runs.iter().enumerate() {
        ensure!(
            valid_target_id(id),
            "{id:?} is neither a valid Release Gate run_id nor a valid check ID"
        );
        ensure!(
            !runs[..index].contains(id),
            "a Release Gate wait names each run or check once"
        );
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservedRunState {
    Running,
    Passed,
    Failed,
    Cancelled,
    Interrupted,
    /// A previously pinned run's `run.json` disappeared while parked.
    Missing,
}

impl ObservedRunState {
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
            Self::Missing => "missing",
        }
    }
}

impl From<RunState> for ObservedRunState {
    fn from(state: RunState) -> Self {
        match state {
            RunState::Running => Self::Running,
            RunState::Passed => Self::Passed,
            RunState::Failed => Self::Failed,
            RunState::Cancelled => Self::Cancelled,
            RunState::Interrupted => Self::Interrupted,
        }
    }
}

/// One exact pinned Release Gate run persisted inside a wait sidecar.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatchedReleaseCheck {
    pub run_id: String,
    pub check: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_name: Option<String>,
    pub commit: String,
    pub state: ObservedRunState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl WatchedReleaseCheck {
    pub fn from_run(run: &Run, check_name: Option<String>) -> Self {
        let name = check_name
            .or_else(|| run.name.clone())
            .and_then(|raw| normalize_line(&raw, MAX_CHECK_NAME_BYTES));
        let detail = run
            .detail
            .as_deref()
            .and_then(|raw| normalize_line(raw, MAX_DETAIL_BYTES));
        Self {
            run_id: run.run_id.clone(),
            check: run.check.clone(),
            check_name: name,
            commit: run.commit.clone(),
            state: ObservedRunState::from(run.state),
            detail,
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            release_checks::valid_run_id(&self.run_id),
            "invalid watched Release Gate run_id"
        );
        ensure!(
            release_checks::valid_check_id(&self.check),
            "invalid watched Release Gate check ID"
        );
        ensure!(
            exact_commit(&self.commit),
            "invalid watched Release Gate commit"
        );
        if let Some(name) = &self.check_name {
            ensure!(
                !name.is_empty()
                    && name.len() <= MAX_CHECK_NAME_BYTES
                    && !name.chars().any(char::is_control),
                "invalid watched Release Gate check name"
            );
        }
        if let Some(detail) = &self.detail {
            ensure!(
                !detail.is_empty()
                    && detail.len() <= MAX_DETAIL_BYTES
                    && !detail.chars().any(char::is_control),
                "invalid watched Release Gate detail"
            );
        }
        Ok(())
    }

    pub fn label(&self) -> &str {
        self.check_name.as_deref().unwrap_or(&self.check)
    }

    pub fn wire(&self) -> ReleaseCheckRunWire {
        ReleaseCheckRunWire {
            run_id: self.run_id.clone(),
            check: self.check.clone(),
            check_name: self.check_name.clone(),
            settled: self.state.settled(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseCheckWake {
    Settled,
    Person,
    Mutator,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DurableReleaseCheckWait {
    pub id: String,
    pub model: AgentModel,
    #[serde(default, skip_serializing_if = "WakeOn::is_all")]
    pub wake_on: WakeOn,
    pub runs: Vec<WatchedReleaseCheck>,
    pub started_unix_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_unix_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub woke: Option<ReleaseCheckWake>,
}

impl DurableReleaseCheckWait {
    pub fn validate(&self) -> Result<()> {
        crate::validate_chat_identity(&self.id)?;
        ensure!(!self.runs.is_empty(), "Release Gate wait has no runs");
        ensure!(
            self.runs.len() <= MAX_WAITED_RUNS,
            "Release Gate wait exceeds {MAX_WAITED_RUNS} runs"
        );
        for (index, run) in self.runs.iter().enumerate() {
            run.validate()?;
            ensure!(
                !self.runs[..index]
                    .iter()
                    .any(|earlier| earlier.run_id == run.run_id),
                "Release Gate wait names duplicate run_id {}",
                run.run_id
            );
        }
        if let Some(trigger) = &self.trigger_run_id {
            ensure!(
                self.runs.iter().any(|run| &run.run_id == trigger),
                "Release Gate wait trigger_run_id is not one of its watched runs"
            );
        }
        Ok(())
    }

    pub fn satisfied(&self) -> bool {
        match self.wake_on {
            WakeOn::All => self.runs.iter().all(|run| run.state.settled()),
            WakeOn::Any => self.runs.iter().any(|run| run.state.settled()),
        }
    }

    pub fn settled_count(&self) -> usize {
        self.runs.iter().filter(|run| run.state.settled()).count()
    }

    pub fn wire(&self) -> ReleaseCheckWaitWire {
        ReleaseCheckWaitWire {
            wake_on: self.wake_on,
            runs: self.runs.iter().map(WatchedReleaseCheck::wire).collect(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseCheckRunWire {
    pub run_id: String,
    pub check: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_name: Option<String>,
    pub settled: bool,
}

impl ReleaseCheckRunWire {
    pub fn label(&self) -> &str {
        self.check_name.as_deref().unwrap_or(&self.check)
    }

    fn bounded(&self) -> bool {
        release_checks::valid_run_id(&self.run_id)
            && release_checks::valid_check_id(&self.check)
            && self.check_name.as_deref().is_none_or(|name| {
                !name.is_empty()
                    && name.len() <= MAX_CHECK_NAME_BYTES
                    && !name.chars().any(char::is_control)
            })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseCheckWaitWire {
    #[serde(default, skip_serializing_if = "WakeOn::is_all")]
    pub wake_on: WakeOn,
    pub runs: Vec<ReleaseCheckRunWire>,
}

impl ReleaseCheckWaitWire {
    pub fn bounded(self) -> Option<Self> {
        if self.runs.is_empty() || self.runs.len() > MAX_WAITED_RUNS {
            return None;
        }
        for (index, run) in self.runs.iter().enumerate() {
            if !run.bounded()
                || self.runs[..index]
                    .iter()
                    .any(|earlier| earlier.run_id == run.run_id)
            {
                return None;
            }
        }
        Some(self)
    }

    pub fn settled_count(&self) -> usize {
        self.runs.iter().filter(|run| run.settled).count()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunOutcomeDetail {
    pub run_id: String,
    pub check: String,
    pub check_name: Option<String>,
    pub commit: String,
    pub state: ObservedRunState,
    pub runs: u32,
    pub attempts: usize,
    pub detail: Option<String>,
    pub failures: Vec<String>,
    pub omitted_failures: usize,
    pub run_dir: PathBuf,
    pub record_path: PathBuf,
    pub supervisor_log: Option<PathBuf>,
    pub logs: Vec<PathBuf>,
    pub omitted_logs: usize,
    pub artifacts: Vec<PathBuf>,
    pub omitted_artifacts: usize,
}

impl RunOutcomeDetail {
    pub fn build(watched: &WatchedReleaseCheck, live: Option<&Run>, home: &Path) -> Self {
        let run_dir = release_checks::run_directory(home, &watched.run_id);
        let record_path = release_checks::run_record_path(home, &watched.run_id);
        let supervisor_candidate = run_dir.join(release_checks::SUPERVISOR_LOG);
        let supervisor_log = supervisor_candidate
            .is_file()
            .then_some(supervisor_candidate);

        let mut failures = Vec::new();
        let mut omitted_failures = 0usize;
        let mut failing_logs = Vec::new();
        let mut other_logs = Vec::new();
        let mut failing_artifacts = Vec::new();
        let mut other_artifacts = Vec::new();

        if let Some(run) = live {
            for attempt in &run.attempts {
                for step in &attempt.steps {
                    let failed =
                        step.exit_code.is_some_and(|code| code != 0) || !step.failures.is_empty();
                    for line in &step.failures {
                        if let Some(clean) = normalize_line(line, 600) {
                            if failures.len() < MAX_FAILURES_PER_RUN {
                                failures.push(clean);
                            } else {
                                omitted_failures += 1;
                            }
                        }
                    }
                    if let Some(path) = step
                        .log
                        .as_deref()
                        .and_then(|relative| safe_relative_path(&run_dir, relative))
                    {
                        if failed {
                            failing_logs.push(path);
                        } else {
                            other_logs.push(path);
                        }
                    }
                    if let Some(path) = step
                        .artifacts
                        .as_deref()
                        .and_then(|relative| safe_relative_path(&run_dir, relative))
                    {
                        if failed {
                            failing_artifacts.push(path);
                        } else {
                            other_artifacts.push(path);
                        }
                    }
                }
            }
        }

        let (logs, omitted_logs) =
            collect_bounded_paths(failing_logs, other_logs, MAX_STEP_PATHS_PER_RUN);
        let (artifacts, omitted_artifacts) =
            collect_bounded_paths(failing_artifacts, other_artifacts, MAX_STEP_PATHS_PER_RUN);

        let detail = live
            .and_then(|run| run.detail.as_deref())
            .and_then(|raw| normalize_line(raw, MAX_DETAIL_BYTES))
            .or_else(|| watched.detail.clone());

        Self {
            run_id: watched.run_id.clone(),
            check: watched.check.clone(),
            check_name: watched.check_name.clone(),
            commit: watched.commit.clone(),
            state: watched.state,
            runs: live.map_or(1, |run| run.runs),
            attempts: live.map_or(0, |run| run.attempts.len()),
            detail,
            failures,
            omitted_failures,
            run_dir,
            record_path,
            supervisor_log,
            logs,
            omitted_logs,
            artifacts,
            omitted_artifacts,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "run_id": self.run_id,
            "check": self.check,
            "check_name": self.check_name,
            "commit": self.commit,
            "state": self.state,
            "runs": self.runs,
            "attempts": self.attempts,
            "detail": self.detail,
            "failures": self.failures,
            "omitted_failures": self.omitted_failures,
            "run_dir": self.run_dir.display().to_string(),
            "record_path": self.record_path.display().to_string(),
            "supervisor_log": self.supervisor_log.as_ref().map(|path| path.display().to_string()),
            "logs": self.logs.iter().map(|path| path.display().to_string()).collect::<Vec<_>>(),
            "omitted_logs": self.omitted_logs,
            "artifacts": self.artifacts.iter().map(|path| path.display().to_string()).collect::<Vec<_>>(),
            "omitted_artifacts": self.omitted_artifacts,
        })
    }

    pub fn format_block(&self) -> String {
        let check_header = match &self.check_name {
            Some(name) if name != &self.check => format!("{name} ({})", self.check),
            _ => self.check.clone(),
        };
        let mut lines = vec![format!(
            "- {} | check: {} | commit: {} | state: {}",
            self.run_id,
            check_header,
            self.commit,
            self.state.as_str()
        )];
        if self.runs > 1 {
            lines.push(format!("  runs: {} of {}", self.attempts, self.runs));
        }
        if let Some(detail) = &self.detail {
            lines.push(format!("  detail: {detail}"));
        }
        lines.push(format!("  directory: {}", self.run_dir.display()));
        lines.push(format!("  record: {}", self.record_path.display()));
        if let Some(supervisor) = &self.supervisor_log {
            lines.push(format!("  supervisor_log: {}", supervisor.display()));
        }
        if !self.logs.is_empty() {
            let joined = self
                .logs
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            let extra = if self.omitted_logs > 0 {
                format!(" (+{} more)", self.omitted_logs)
            } else {
                String::new()
            };
            lines.push(format!("  logs: {joined}{extra}"));
        }
        if !self.artifacts.is_empty() {
            let joined = self
                .artifacts
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            let extra = if self.omitted_artifacts > 0 {
                format!(" (+{} more)", self.omitted_artifacts)
            } else {
                String::new()
            };
            lines.push(format!("  artifacts: {joined}{extra}"));
        }
        if !self.failures.is_empty() {
            lines.push("  failures:".to_owned());
            for failure in &self.failures {
                lines.push(format!("    - {failure}"));
            }
            if self.omitted_failures > 0 {
                lines.push(format!(
                    "    - ({} more failure lines in run.json / step logs)",
                    self.omitted_failures
                ));
            }
        }
        lines.join("\n")
    }
}

fn collect_bounded_paths(
    primary: Vec<PathBuf>,
    secondary: Vec<PathBuf>,
    limit: usize,
) -> (Vec<PathBuf>, usize) {
    let mut seen = BTreeSet::new();
    let mut kept = Vec::new();
    let mut omitted = 0usize;
    for path in primary.into_iter().chain(secondary) {
        if !seen.insert(path.clone()) {
            continue;
        }
        if kept.len() < limit {
            kept.push(path);
        } else {
            omitted += 1;
        }
    }
    (kept, omitted)
}

fn safe_relative_path(base: &Path, relative: &str) -> Option<PathBuf> {
    if relative.is_empty() {
        return None;
    }
    let path = Path::new(relative);
    let mut out = base.to_path_buf();
    let mut pushed = false;
    for component in path.components() {
        match component {
            Component::Normal(part) => {
                out.push(part);
                pushed = true;
            }
            _ => return None,
        }
    }
    pushed.then_some(out)
}

pub fn normalize_line(raw: &str, max_bytes: usize) -> Option<String> {
    let cleaned = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>();
    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    if collapsed.len() <= max_bytes {
        return Some(collapsed);
    }
    let ellipsis = "…";
    let budget = max_bytes.saturating_sub(ellipsis.len());
    let mut end = 0;
    for (index, ch) in collapsed.char_indices() {
        let next = index + ch.len_utf8();
        if next > budget {
            break;
        }
        end = next;
    }
    if end == 0 {
        return None;
    }
    Some(format!("{}{ellipsis}", collapsed[..end].trim_end()))
}

fn exact_commit(commit: &str) -> bool {
    commit.len() == 40 && crate::gate::git_object_id(commit).is_some()
}

fn shell_quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

pub fn notice(wait: &DurableReleaseCheckWait) -> String {
    if wait.runs.len() == 1 {
        let run = &wait.runs[0];
        return format!(
            "Agent parked until Release Gate check {} ({}) finishes. Mutator is watching its progress. Write to this chat to end the wait early.",
            run.label(),
            run.run_id
        );
    }
    let listed = wait
        .runs
        .iter()
        .map(|run| format!("{}: {}", run.label(), run.run_id))
        .collect::<Vec<_>>()
        .join(", ");
    match wait.wake_on {
        WakeOn::All => format!(
            "Agent parked until {} Release Gate runs finish ({listed}): {} of {} finished so far. Mutator is watching their progress. Write to this chat to end the wait early.",
            wait.runs.len(),
            wait.settled_count(),
            wait.runs.len()
        ),
        WakeOn::Any => format!(
            "Agent parked until the first of {} Release Gate runs finishes ({listed}). Mutator is watching their progress. Write to this chat to end the wait early.",
            wait.runs.len()
        ),
    }
}

fn inspect_command_hint(home: &Path, details: &[RunOutcomeDetail]) -> String {
    let quoted_home = shell_quoted(&home.display().to_string());
    let example = details
        .first()
        .map_or("<run_id>", |detail| detail.run_id.as_str());
    format!(
        "Inspect any run with `python3 \"$SEEDDESK_MUTATOR_CANONICAL_SOURCE/scripts/release_checks.py\" --home {quoted_home} show {example}`."
    )
}

pub fn continuation(
    wait: &DurableReleaseCheckWait,
    home: &Path,
    details: &[RunOutcomeDetail],
) -> String {
    let cause = match wait.woke {
        Some(ReleaseCheckWake::Settled) => match wait.wake_on {
            WakeOn::All if wait.runs.len() == 1 => {
                "The watched Release Gate run has finished.".to_owned()
            }
            WakeOn::All => "All watched Release Gate runs have finished.".to_owned(),
            WakeOn::Any => match &wait.trigger_run_id {
                Some(run_id) => format!("A watched Release Gate run finished ({run_id})."),
                None => "A watched Release Gate run has finished.".to_owned(),
            },
        },
        Some(ReleaseCheckWake::Mutator) => {
            "The Mutator wrote to you, which ended the wait early.".to_owned()
        }
        Some(ReleaseCheckWake::Person) | None => {
            "The person sent new input, which ended the wait early.".to_owned()
        }
    };
    let mode = match wait.wake_on {
        WakeOn::All => "all",
        WakeOn::Any => "any",
    };
    let ended = crate::manager::send_time_label(
        wait.ended_unix_ms
            .unwrap_or_else(seeddesk_core::clock::wall_unix_millis),
    );
    let summary = details
        .iter()
        .map(RunOutcomeDetail::format_block)
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "Mutator resumed this conversation from its Release Gate wait.\n\
         {cause}\n\
         Wake condition: {mode} ({} of {} settled). Started at {}, ended at {ended}.\n\
         Watched runs:\n\
         {summary}\n\
         {}\n\
         The wait has ended; call {TOOL_NAME} again to keep waiting. Waiting accepted nothing; Release Gate runs never replace make check.",
        wait.settled_count(),
        wait.runs.len(),
        crate::manager::send_time_label(wait.started_unix_ms),
        inspect_command_hint(home, details),
    )
}

pub fn settled_reply(wake_on: WakeOn, home: &Path, details: &[RunOutcomeDetail]) -> VmPortalReply {
    let mode = match wake_on {
        WakeOn::All => "all",
        WakeOn::Any => "any",
    };
    let summary = details
        .iter()
        .map(RunOutcomeDetail::format_block)
        .collect::<Vec<_>>()
        .join("\n");
    let text = format!(
        "Nothing was parked: the requested Release Gate wait ({mode}) is already satisfied.\n\
         Watched runs:\n\
         {summary}\n\
         {}",
        inspect_command_hint(home, details),
    );
    VmPortalReply::new(
        VmPortalOutcome::Ok,
        text,
        json!({
            "tool": TOOL_NAME,
            "parked": false,
            "already_settled": true,
            "wake_on": wake_on,
            "home": home.display().to_string(),
            "runs": details.iter().map(RunOutcomeDetail::to_json).collect::<Vec<_>>(),
        }),
    )
}

pub fn refused(reason: impl std::fmt::Display) -> VmPortalReply {
    VmPortalReply::new(
        VmPortalOutcome::Refused,
        format!("Nothing was parked: {reason}"),
        json!({"tool": TOOL_NAME, "parked": false}),
    )
}

#[derive(Debug)]
pub struct ReleaseCheckParkRequest {
    pub runs: Vec<String>,
    pub wake_on: WakeOn,
    pub reply: mpsc::SyncSender<VmPortalReply>,
}

#[derive(Debug)]
pub struct ReleaseCheckParks {
    sender: mpsc::SyncSender<ReleaseCheckParkRequest>,
    pending: Mutex<mpsc::Receiver<ReleaseCheckParkRequest>>,
}

impl Default for ReleaseCheckParks {
    fn default() -> Self {
        let (sender, pending) = mpsc::sync_channel(2);
        Self {
            sender,
            pending: Mutex::new(pending),
        }
    }
}

impl ReleaseCheckParks {
    pub fn park(&self, runs: &[String], wake_on: WakeOn) -> VmPortalReply {
        let (reply, answer) = mpsc::sync_channel(1);
        let request = ReleaseCheckParkRequest {
            runs: runs.to_vec(),
            wake_on,
            reply,
        };
        if self.sender.try_send(request).is_err() {
            return refused("This chat is already handing a Release Gate wait to Mutator.");
        }
        let watchdog = seeddesk_core::clock::Watchdog::named("mutator.release_check_park_answer");
        let deadline = watchdog.deadline(crate::host_pressure::dilated(
            std::time::Duration::from_secs(120),
        ));
        loop {
            match answer.recv_timeout(watchdog.remaining(deadline)) {
                Ok(reply) => return reply,
                Err(mpsc::RecvTimeoutError::Timeout) if !watchdog.expired(deadline) => {}
                _ => {
                    return VmPortalReply::new(
                        VmPortalOutcome::Unavailable,
                        "Mutator has not confirmed the Release Gate wait. Whether this chat is parked is not known.",
                        json!({"tool": TOOL_NAME, "parked": Value::Null}),
                    )
                }
            }
        }
    }

    pub fn take(&self) -> Option<ReleaseCheckParkRequest> {
        self.pending.lock().ok()?.try_recv().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUN_A: &str = "20261216T210000Z-all-tests-a1b2c3";
    const RUN_B: &str = "20261216T210500Z-fresh-install-mint-d4e5f6";
    const COMMIT: &str = "1111111111111111111111111111111111111111";

    #[test]
    fn parse_accepts_bounded_run_ids_and_check_ids_and_rejects_malformed_inputs() {
        let parsed = parse(&json!({"runs": [RUN_A, "fresh-install-mint", RUN_A]})).unwrap();
        assert_eq!(parsed.runs, vec![RUN_A, "fresh-install-mint"]);
        assert_eq!(parsed.wake_on, WakeOn::All);

        let any = parse(&json!({"runs": [RUN_B], "wake_on": "any"})).unwrap();
        assert_eq!(any.runs, vec![RUN_B]);
        assert_eq!(any.wake_on, WakeOn::Any);

        let sixteen: Vec<String> = (0..MAX_WAITED_RUNS)
            .map(|i| format!("20261216T210000Z-check-{i:02x}-{i:06x}"))
            .collect();
        assert_eq!(
            parse(&json!({"runs": sixteen})).unwrap().runs.len(),
            MAX_WAITED_RUNS
        );
        let seventeen: Vec<String> = (0..=MAX_WAITED_RUNS)
            .map(|i| format!("20261216T210000Z-check-{i:02x}-{i:06x}"))
            .collect();
        assert!(parse(&json!({"runs": seventeen})).is_err());

        for bad in [
            json!({}),
            json!({"runs": []}),
            json!({"runs": [""]}),
            json!({"runs": ["../escape"]}),
            json!({"runs": ["Bad_Id"]}),
            json!({"runs": ["-leading-dash"]}),
            json!({"runs": ["20261216T210000Z-all-tests-ZZZZZZ"]}),
            json!({"runs": [RUN_A], "wake_on": null}),
            json!({"runs": [RUN_A], "wake_on": "first"}),
            json!({"runs": [RUN_A], "extra": true}),
            json!("not-an-object"),
        ] {
            assert!(parse(&bad).is_err(), "{bad}");
        }
        assert_eq!(schema()["properties"]["runs"]["maxItems"], MAX_WAITED_RUNS);
    }

    #[test]
    fn wake_conditions_and_summary_formatting_cover_all_required_fields() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let run_dir = release_checks::run_directory(home, RUN_A);
        std::fs::create_dir_all(&run_dir).unwrap();
        seeddesk_atomic_file::write(run_dir.join(release_checks::SUPERVISOR_LOG), "sup").unwrap();
        let raw_run: Run = serde_json::from_value(json!({
            "schema": 1,
            "run_id": RUN_A,
            "check": "all-tests",
            "name": "All tests",
            "commit": COMMIT,
            "runs": 2,
            "state": "failed",
            "requested_unix_ms": 1_000,
            "started_unix_ms": 1_000,
            "finished_unix_ms": 2_000,
            "supervisor_pid": 42,
            "detail": "stopped after one of its runs had failed",
            "attempts": [{
                "number": 1,
                "state": "failed",
                "steps": [{
                    "command": ["make", "test-all-profile"],
                    "exit_code": 1,
                    "log": "run-1-step-1.log",
                    "artifacts": "run-1-step-1-artifacts",
                    "failures": ["tests-mutator-host: FAILED: assertion failed"]
                }, {
                    "command": ["evil"],
                    "exit_code": 0,
                    "log": "../escaped.log",
                    "artifacts": "/etc/passwd",
                    "failures": []
                }]
            }]
        }))
        .unwrap();

        let watched_a = WatchedReleaseCheck::from_run(&raw_run, Some("All tests".to_owned()));
        let watched_b = WatchedReleaseCheck {
            run_id: RUN_B.to_owned(),
            check: "fresh-install-mint".to_owned(),
            check_name: Some("Fresh install: Linux Mint".to_owned()),
            commit: COMMIT.to_owned(),
            state: ObservedRunState::Running,
            detail: None,
        };
        let mut wait = DurableReleaseCheckWait {
            id: "a".repeat(32),
            model: AgentModel::CodexSol,
            wake_on: WakeOn::All,
            runs: vec![watched_a.clone(), watched_b.clone()],
            started_unix_ms: 1_000,
            ended_unix_ms: Some(2_000),
            trigger_run_id: Some(RUN_A.to_owned()),
            woke: Some(ReleaseCheckWake::Settled),
        };
        wait.validate().unwrap();
        assert!(!wait.satisfied());
        wait.wake_on = WakeOn::Any;
        assert!(wait.satisfied());

        let detail_a = RunOutcomeDetail::build(&watched_a, Some(&raw_run), home);
        let detail_b = RunOutcomeDetail::build(&watched_b, None, home);
        // Path traversal entries in run.json are ignored.
        assert_eq!(detail_a.logs, vec![run_dir.join("run-1-step-1.log")]);
        assert_eq!(
            detail_a.artifacts,
            vec![run_dir.join("run-1-step-1-artifacts")]
        );

        let text = continuation(&wait, home, &[detail_a, detail_b]);
        for expected in [
            RUN_A,
            RUN_B,
            "All tests (all-tests)",
            COMMIT,
            "state: failed",
            "state: running",
            "stopped after one of its runs had failed",
            "tests-mutator-host: FAILED: assertion failed",
            &run_dir.display().to_string(),
            &run_dir.join("run.json").display().to_string(),
            &run_dir.join("supervisor.log").display().to_string(),
            &run_dir.join("run-1-step-1.log").display().to_string(),
            &run_dir.join("run-1-step-1-artifacts").display().to_string(),
        ] {
            assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
        }
    }
}
